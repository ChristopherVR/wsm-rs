//! Lightweight TCP JSON-line client for talking to `orchard-agent` inside macOS
//! over QEMU user-mode port forwarding (`127.0.0.1:47901` -> guest `47901`).
//!
//! Shared by the `wsm` CLI and the `wsmd` daemon. Every request carries the per-install agent
//! token (see [`agent_token_path`]) so other local users on a shared host cannot drive the guest.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// Default limit for commands run through [`AgentClient::exec_command`].
pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(30);
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wsm_core::config::write_file_atomically;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuestWindowInfo {
    pub id: u32,
    pub owner: String,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    #[serde(default)]
    pub layer: i32,
}

/// One front-to-back window poll including the owner of the guest's global menu bar.
#[derive(Debug, Deserialize)]
pub struct GuestWindowStack {
    pub windows: Vec<GuestWindowInfo>,
    frontmost_windows: Option<Vec<u32>>,
}

impl GuestWindowStack {
    pub fn owns_menu(&self, window: &GuestWindowInfo) -> bool {
        if let Some(ids) = &self.frontmost_windows {
            return ids.contains(&window.id);
        }
        // Older agents report z-order only. Ignore floating panels and menus.
        self.windows.iter().find(|w| w.layer == 0)
            .is_some_and(|w| w.owner.eq_ignore_ascii_case(&window.owner))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct HidTileMove {
    pub id: u32,
    pub fx: i32,
    pub fy: i32,
    pub fw: i32,
    pub fh: i32,
    pub tx: i32,
    pub ty: i32,
    pub tw: i32,
    pub th: i32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InstalledGuestApp {
    pub name: String,
    pub display_name: String,
    pub bundle_id: String,
    pub version: String,
    pub path: String,
}

/// Result of running a command inside macOS through the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    /// The agent killed the command because it exceeded its timeout.
    pub timed_out: bool,
}

/// What is currently keeping macOS busy, as reported by the agent (see [`GuestActivity::is_idle`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct GuestActivity {
    /// On-screen windows of regular apps (Finder's desktop is not counted).
    #[serde(default)]
    pub app_windows: u32,
    /// Interactive shells attached through `wsm shell`.
    #[serde(default)]
    pub shell_sessions: u32,
    /// Commands still running through `exec`.
    #[serde(default)]
    pub running_execs: u32,
    /// Active `safaridriver` WebDriver sessions.
    #[serde(default)]
    pub webdriver_sessions: u32,
}

impl GuestActivity {
    /// Whether nothing in macOS needs the VM to keep running. Open app windows do not count:
    /// a window the user can see is kept awake by its viewer's heartbeats, and windows left
    /// open with no viewer attached would otherwise keep the VM running forever.
    pub fn is_idle(&self) -> bool {
        self.shell_sessions == 0
            && self.running_execs == 0
            && self.webdriver_sessions == 0
    }
}

/// Location of the shared secret that authenticates host requests to `orchard-agent`.
/// `wsm agent install` copies it into the guest.
pub fn agent_token_path() -> std::path::PathBuf {
    wsm_core::default_data_dir().join("agent-token")
}

/// Read the agent token, creating a new random one (readable only by the current user) if
/// none exists yet.
pub fn load_or_create_agent_token() -> Result<String> {
    let path = agent_token_path();
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let t = existing.trim().to_string();
        if !t.is_empty() {
            return Ok(t);
        }
    }
    let token = crate::random_token_hex(32)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::write_private_file(&path, token.as_bytes())?;
    Ok(token)
}

#[derive(Debug, Clone)]
pub struct AgentClient {
    addr: String,
    token: Option<String>,
}

/// Path secret of the host bridge's WebDAV share, derived from the bridge token.
///
/// macOS shows every mount's source URL to all local users, so the share must not carry the
/// bridge token itself (which also authorizes running host programs through interop). The
/// share uses this one-way derivation instead; orchard-agent computes the same value.
pub fn webdav_secret(token: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("orchard-webdav:{token}").as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl AgentClient {
    /// Client for the agent at `addr`, authenticating with the local agent token if one exists.
    pub fn new(addr: impl Into<String>) -> Self {
        let token = std::fs::read_to_string(agent_token_path())
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        Self {
            addr: addr.into(),
            token,
        }
    }

    /// Client with an explicit token (or none), ignoring the token file.
    pub fn with_token(addr: impl Into<String>, token: Option<String>) -> Self {
        Self {
            addr: addr.into(),
            token,
        }
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// Whether requests include the host's agent token.
    pub fn has_token(&self) -> bool {
        self.token.as_ref().is_some_and(|token| !token.is_empty())
    }

    /// Whether this is the host's own agent, which may get the saved macOS password.
    pub fn is_private(&self) -> bool {
        self.has_token() && self.addr.parse::<std::net::SocketAddr>().is_ok_and(|a| a.ip().is_loopback())
    }

    pub fn request(&self, payload: Value) -> Result<Value> {
        self.request_with_timeout(payload, Duration::from_secs(5))
    }

    pub fn request_with_timeout(&self, payload: Value, read_timeout: Duration) -> Result<Value> {
        let sock: SocketAddr = self
            .addr
            .parse()
            .with_context(|| format!("invalid guest agent address '{}'", self.addr))?;
        let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(2))
            .with_context(|| format!("could not connect to orchard-agent at {}", self.addr))?;
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(read_timeout));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

        let mut payload = payload;
        if let (Some(token), Some(obj)) = (&self.token, payload.as_object_mut()) {
            obj.insert("token".into(), Value::String(token.clone()));
        }
        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut resp = String::new();
        reader.read_line(&mut resp)?;
        if resp.trim().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof, "empty response from orchard-agent",
            ).into());
        }
        let val: Value = serde_json::from_str(resp.trim())?;
        if val.get("error").and_then(Value::as_str) == Some("unauthorized") {
            bail!(
                "orchard-agent rejected this request: agent token mismatch. Run `wsm agent install` to re-sync it."
            );
        }
        Ok(val)
    }

    pub fn ping(&self) -> bool {
        self.request(json!({ "cmd": "ping" }))
            .map(|v| v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false))
            .unwrap_or(false)
    }

    pub fn list_windows(&self) -> Result<Vec<GuestWindowInfo>> {
        let v = self.request(json!({ "cmd": "list_windows" }))?;
        let list = v
            .get("windows")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        Ok(serde_json::from_value(list)?)
    }

    pub fn list_all_windows(&self) -> Result<Vec<GuestWindowInfo>> {
        Ok(self.window_stack()?.windows)
    }

    pub fn window_stack(&self) -> Result<GuestWindowStack> {
        let v = self.request(json!({ "cmd": "list_all_windows" }))?;
        if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
            return Ok(GuestWindowStack { windows: self.list_windows()?, frontmost_windows: None });
        }
        Ok(serde_json::from_value(v)?)
    }

    pub fn launch_app(&self, app: &str, url: Option<&str>) -> Result<Option<GuestWindowInfo>> {
        // Give macOS apps up to 20s to cold-start or reopen after a recent close, with 1 retry on transient timeout.
        let payload = json!({
            "cmd": "launch",
            "app": app,
            "url": url,
        });
        let v = match self.request_with_timeout(payload.clone(), Duration::from_secs(20)) {
            Ok(v) => v,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(300));
                self.request_with_timeout(payload, Duration::from_secs(20))?
            }
        };
        if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
            let msg = v
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("application could not be launched");
            bail!("{msg}");
        }
        if let Some(w) = v.get("window")
            && !w.is_null()
        {
            return Ok(Some(serde_json::from_value(w.clone())?));
        }
        Ok(None)
    }

    pub fn get_window(&self, app: &str) -> Result<Option<GuestWindowInfo>> {
        let v = self.request(json!({
            "cmd": "get_window",
            "app": app,
        }))?;
        if let Some(w) = v.get("window")
            && !w.is_null()
        {
            return Ok(Some(serde_json::from_value(w.clone())?));
        }
        Ok(None)
    }

    pub fn get_window_by_id(&self, id: u32) -> Result<Option<GuestWindowInfo>> {
        let v = self.request(json!({
            "cmd": "get_window_by_id",
            "id": id,
        }))?;
        if let Some(w) = v.get("window")
            && !w.is_null()
        {
            return Ok(Some(serde_json::from_value(w.clone())?));
        }
        Ok(None)
    }

    pub fn list_installed_apps(&self) -> Result<Vec<InstalledGuestApp>> {
        let v = self.request_with_timeout(
            json!({ "cmd": "list_installed_apps" }),
            Duration::from_secs(6),
        )?;
        let list = v
            .get("apps")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        Ok(serde_json::from_value(list)?)
    }

    #[allow(dead_code)]
    pub fn list_app_windows(&self, app: &str) -> Result<Vec<GuestWindowInfo>> {
        let v = self.request(json!({
            "cmd": "list_app_windows",
            "app": app,
        }))?;
        let list = v
            .get("windows")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        Ok(serde_json::from_value(list)?)
    }

    pub fn resize_window(&self, app: &str, w: u32, h: u32) -> Result<Option<GuestWindowInfo>> {
        let v = self.request(json!({
            "cmd": "resize",
            "app": app,
            "w": w,
            "h": h,
        }))?;
        if let Some(win) = v.get("window")
            && !win.is_null()
        {
            return Ok(Some(serde_json::from_value(win.clone())?));
        }
        Ok(None)
    }

    pub fn close_app(&self, app: &str) -> Result<()> {
        let _ = self.request_with_timeout(
            json!({
                "cmd": "close",
                "app": app,
            }),
            Duration::from_secs(8),
        )?;
        Ok(())
    }

    pub fn tile_app_windows(&self, app: &str) -> Result<Vec<HidTileMove>> {
        let v = self.request_with_timeout(
            json!({
                "cmd": "tile_app",
                "app": app,
            }),
            Duration::from_secs(6),
        )?;
        let list = v
            .get("hid_moves")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        Ok(serde_json::from_value(list).unwrap_or_default())
    }

    pub fn clamp_window(&self, app: &str) -> Result<Option<GuestWindowInfo>> {
        let v = self.request_with_timeout(
            json!({
                "cmd": "clamp_window",
                "app": app,
            }),
            Duration::from_secs(6),
        )?;
        if let Some(w) = v.get("window")
            && !w.is_null()
        {
            return Ok(Some(serde_json::from_value(w.clone())?));
        }
        Ok(None)
    }

    pub fn export_drag_files(&self) -> Result<Vec<String>> {
        let v = self.request_with_timeout(
            json!({ "cmd": "export_drag_files" }),
            Duration::from_secs(10),
        )?;
        let list = v
            .get("files")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        Ok(serde_json::from_value(list)?)
    }

    pub fn focus_app(&self, app: &str) -> Result<()> {
        let _ = self.request(json!({
            "cmd": "focus",
            "app": app,
        }))?;
        Ok(())
    }

    pub fn drop_files(&self, app: Option<&str>, guest_paths: &[String]) -> Result<()> {
        let _ = self.request(json!({
            "cmd": "drop_files",
            "app": app,
            "paths": guest_paths,
        }))?;
        Ok(())
    }

    pub fn get_clipboard_files(&self) -> Result<Vec<String>> {
        let v = self.request(json!({ "cmd": "clipboard_files" }))?;
        let list = v
            .get("files")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        Ok(serde_json::from_value(list)?)
    }

    pub fn get_clipboard_text(&self) -> Result<(i64, String)> {
        let v = self.request_with_timeout(
            json!({ "cmd": "clipboard_get" }),
            Duration::from_secs(3),
        )?;
        let count = v.get("change_count").and_then(|c| c.as_i64()).unwrap_or(0);
        let text = v
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();
        Ok((count, text))
    }

    pub fn set_clipboard_text(&self, text: &str) -> Result<i64> {
        let v = self.request_with_timeout(
            json!({
                "cmd": "clipboard_set",
                "text": text,
            }),
            Duration::from_secs(3),
        )?;
        Ok(v.get("change_count").and_then(|c| c.as_i64()).unwrap_or(0))
    }

    /// Mount the host bridge's WebDAV share at `/Volumes/Host` inside macOS. `webdav_port` is
    /// the host bridge port (reached from macOS at 10.0.2.2). NetFS mounts can take several
    /// seconds, so this waits up to a minute.
    pub fn setup_host_integration(&self, webdav_port: u16) -> Result<Value> {
        let mut payload = json!({ "cmd": "setup_host" });
        if let Some(token) = &self.token {
            let secret = webdav_secret(token);
            payload["bridge_url"] =
                Value::String(format!("http://10.0.2.2:{webdav_port}/{secret}/Host"));
        }
        self.request_with_timeout(payload, Duration::from_secs(60))
    }

    /// Make macOS drop its WebDAV caches for /Volumes/Host, so files edited on the host are
    /// read fresh (macOS otherwise trusts cached copies for about a minute).
    pub fn invalidate_host_cache(&self) -> Result<()> {
        self.request_with_timeout(json!({ "cmd": "invalidate_host_cache" }), Duration::from_secs(5))
            .map(|_| ())
    }

    pub fn forward_localhost_port(&self, port: u16) -> Result<bool> {
        let v = self.request_with_timeout(
            json!({
                "cmd": "forward_port",
                "port": port,
            }),
            Duration::from_secs(4),
        )?;
        Ok(v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false))
    }

    /// Run a command inside macOS. With arguments, `command` is executed directly with `args`
    /// as its argv (no shell, so spaces and quotes in arguments are preserved). With no
    /// arguments, `command` is treated as a `zsh` script, like [`AgentClient::exec_shell`].
    pub fn exec_command(&self, command: &str, args: &[String]) -> Result<(i32, String, String)> {
        let r = if args.is_empty() {
            self.exec_shell(command, DEFAULT_EXEC_TIMEOUT)?
        } else {
            self.exec_argv(command, args, DEFAULT_EXEC_TIMEOUT)?
        };
        Ok((r.exit_code, r.stdout, r.stderr))
    }

    /// Execute `program` with `args` as its exact argv (resolved through `PATH`, no shell).
    pub fn exec_argv(&self, program: &str, args: &[String], timeout: Duration) -> Result<ExecResult> {
        self.exec_raw(json!({
            "cmd": "exec",
            "command": program,
            "args": args,
            "shell": false,
            "timeout_secs": timeout.as_secs().max(1),
        }), timeout)
    }

    /// Run `script` through the guest user's login `zsh` (`zsh -lc script`).
    pub fn exec_shell(&self, script: &str, timeout: Duration) -> Result<ExecResult> {
        self.exec_raw(json!({
            "cmd": "exec",
            "command": script,
            "args": [],
            "shell": true,
            "timeout_secs": timeout.as_secs().max(1),
        }), timeout)
    }

    /// Like [`AgentClient::exec_shell`], with extra environment variables for the script.
    /// Use this to hand secrets to a script: the environment of a process is not visible to
    /// other macOS users, unlike its arguments.
    pub fn exec_shell_env(
        &self,
        script: &str,
        env: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<ExecResult> {
        let env: serde_json::Map<String, Value> = env
            .iter()
            .map(|(k, v)| ((*k).to_string(), Value::String((*v).to_string())))
            .collect();
        self.exec_raw(json!({
            "cmd": "exec",
            "command": script,
            "args": [],
            "shell": true,
            "env": env,
            "timeout_secs": timeout.as_secs().max(1),
        }), timeout)
    }

    /// Fully specified exec: `shell` selects `zsh -lc command` vs. an exact argv, `cwd` is a
    /// macOS directory to start in, and `env` adds environment variables.
    pub fn exec_with(
        &self,
        command: &str,
        args: &[String],
        shell: bool,
        cwd: Option<&str>,
        env: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<ExecResult> {
        let mut payload = json!({
            "cmd": "exec",
            "command": command,
            "args": args,
            "shell": shell,
            "timeout_secs": timeout.as_secs().max(1),
        });
        if let Some(cwd) = cwd {
            payload["cwd"] = Value::String(cwd.to_string());
        }
        if !env.is_empty() {
            payload["env"] = Value::Object(
                env.iter()
                    .map(|(k, v)| ((*k).to_string(), Value::String((*v).to_string())))
                    .collect(),
            );
        }
        self.exec_raw(payload, timeout)
    }

    fn exec_raw(&self, payload: Value, timeout: Duration) -> Result<ExecResult> {
        // Leave the agent time to kill the command and report back before we give up reading.
        let v = self.request_with_timeout(payload, timeout + Duration::from_secs(10))?;
        if let Some(err) = v.get("error").and_then(Value::as_str) {
            bail!("orchard-agent exec failed: {err}");
        }
        Ok(ExecResult {
            exit_code: v.get("exit_code").and_then(Value::as_i64).unwrap_or(1) as i32,
            stdout: v.get("stdout").and_then(Value::as_str).unwrap_or("").to_string(),
            stderr: v.get("stderr").and_then(Value::as_str).unwrap_or("").to_string(),
            timed_out: v.get("timed_out").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// What is keeping macOS busy right now (windows, shells, running commands, WebDriver).
    pub fn activity(&self) -> Result<GuestActivity> {
        let v = self.request(json!({ "cmd": "activity" }))?;
        if v.get("ok").and_then(Value::as_bool) == Some(false) {
            bail!("orchard-agent does not support activity reporting (update it with `wsm agent install`)");
        }
        Ok(serde_json::from_value(v)?)
    }

    /// TCP ports listening inside macOS (agent protocol v2), excluding the agent's own port.
    pub fn listening_ports(&self) -> Result<Vec<u16>> {
        let v = self.request(json!({ "cmd": "listening_ports" }))?;
        if v.get("ok").and_then(Value::as_bool) != Some(true) {
            bail!("orchard-agent does not support listening_ports (update it with `wsm agent install`)");
        }
        Ok(v.get("ports")
            .and_then(Value::as_array)
            .map(|ports| {
                ports
                    .iter()
                    .filter_map(|p| p.get("port").and_then(Value::as_u64))
                    .filter_map(|p| u16::try_from(p).ok())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Agent build/version info (`{"version": "...", "protocol": n}`).
    pub fn version(&self) -> Result<Value> {
        self.request(json!({ "cmd": "version" }))
    }

    /// Fetch an app icon in 32-bit BGRA. The agent endpoint identifies the instance.
    pub fn get_app_icon_bgra(&self, app: &str, size: u32) -> Option<(u32, Vec<u8>)> {
        if !(8..=1024).contains(&size) {
            return None;
        }
        let file = wsm_core::default_data_dir()
            .join("icons")
            .join(icon_cache_name(&self.addr, app, size));
        cached_icon(&file, size, || {
            let response = self
                .request(json!({ "cmd": "app_icon", "app": app, "size": size }))
                .ok()?;
            decode_base64(response.get("bgra_b64")?.as_str()?)
        })
        .map(|pixels| (size, pixels))
    }
}

fn icon_cache_name(addr: &str, app: &str, size: u32) -> String {
    use sha2::{Digest, Sha256};
    // Preserve the entire target (name, bundle id or path), including Unicode and punctuation.
    let key = Sha256::new().chain_update(addr).chain_update([0]).chain_update(app).finalize();
    format!("app-{key:x}-{size}.bgra")
}

/// LaunchServices can supply a correctly sized image whose pixels are all transparent.
pub(crate) fn visible_icon(size: u32, bgra: &[u8]) -> bool {
    (1..=1024).contains(&size)
        && bgra.len() == (size * size * 4) as usize
        && bgra.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0)
}

fn cached_icon(file: &Path, size: u32, fetch: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    const REFRESH_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
    let meta = std::fs::metadata(file).ok();
    let saved = meta.as_ref()
        .filter(|m| m.len() == u64::from(size) * u64::from(size) * 4)
        .and_then(|_| std::fs::read(file).ok())
        .filter(|bytes| visible_icon(size, bytes));
    if saved.is_some() && meta.and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < REFRESH_AFTER)
    {
        return saved;
    }
    // An app update can change its icon. Keep a usable copy during transient guest failures.
    let Some(bytes) = fetch().filter(|bytes| visible_icon(size, bytes)) else {
        return saved;
    };
    let _ = write_file_atomically(file, &bytes);
    Some(bytes)
}

/// Write a top-down 32-bit BGRA icon buffer as a standard Windows `.ico` file.
pub fn write_bgra_as_ico(size: u32, bgra: &[u8], out_path: &std::path::Path) -> Result<()> {
    let w = size as usize;
    let h = size as usize;
    if size > 256 || !visible_icon(size, bgra) {
        bail!("invalid or empty BGRA buffer for {size}x{size} icon");
    }
    let and_row_bytes = w.div_ceil(32) * 4;
    let and_mask_len = and_row_bytes * h;
    let dib_size = 40 + bgra.len() + and_mask_len;

    let mut ico = Vec::with_capacity(22 + dib_size);
    // ICONDIR (6 bytes)
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    ico.extend_from_slice(&1u16.to_le_bytes()); // count = 1
    // ICONDIRENTRY (16 bytes)
    let dim_byte = if size >= 256 { 0u8 } else { size as u8 };
    ico.push(dim_byte); // width
    ico.push(dim_byte); // height
    ico.push(0); // color count
    ico.push(0); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bit count
    ico.extend_from_slice(&(dib_size as u32).to_le_bytes()); // bytes in res
    ico.extend_from_slice(&22u32.to_le_bytes()); // image offset

    // BITMAPINFOHEADER (40 bytes)
    ico.extend_from_slice(&40u32.to_le_bytes()); // biSize
    ico.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    ico.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    ico.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    ico.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    ico.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
    ico.extend_from_slice(&(bgra.len() as u32).to_le_bytes()); // biSizeImage
    ico.extend_from_slice(&0i32.to_le_bytes()); // XPelsPerMeter
    ico.extend_from_slice(&0i32.to_le_bytes()); // YPelsPerMeter
    ico.extend_from_slice(&0u32.to_le_bytes()); // ClrUsed
    ico.extend_from_slice(&0u32.to_le_bytes()); // ClrImportant

    // Bottom-up 32bpp BGRA pixels
    for row in (0..h).rev() {
        let off = row * w * 4;
        ico.extend_from_slice(&bgra[off..off + w * 4]);
    }
    // AND mask (all 0s; alpha channel controls transparency)
    ico.resize(ico.len() + and_mask_len, 0u8);

    if std::fs::metadata(out_path).is_ok_and(|m| m.len() == ico.len() as u64)
        && std::fs::read(out_path).is_ok_and(|old| old == ico)
    {
        return Ok(());
    }
    write_file_atomically(out_path, &ico)
}

pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut val: u32 = 0;
    let mut bits: i32 = -8;
    for b in input.bytes() {
        let d = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => return None,
        };
        val = (val << 6) | d;
        bits += 6;
        if bits >= 0 {
            out.push(((val >> bits) & 0xFF) as u8);
            bits -= 8;
        }
    }
    Some(out)
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn icon_keys_preserve_instance_target_and_size() {
        let key = icon_cache_name("127.0.0.1:47901", "時計", 64);
        assert_ne!(key, icon_cache_name("127.0.0.1:47901", "メモ", 64));
        assert_ne!(key, icon_cache_name("127.0.0.1:47902", "時計", 64));
        assert_ne!(key, icon_cache_name("127.0.0.1:47901", "時計", 128));
        assert_ne!(icon_cache_name("a", "A B", 64), icon_cache_name("a", "AB", 64));
        assert_eq!(Path::new(&icon_cache_name("a", "/Applications/時計.app", 64)).components().count(), 1);
    }

    #[test]
    fn repair_transparent_and_truncated_cache_and_keep_last_good_icon() {
        let path = std::env::temp_dir().join(format!("orchard-{}.bgra", crate::random_token_hex(8).unwrap()));
        let good = vec![10, 20, 30, 255];
        let blank = vec![10, 20, 30, 0];
        for bad in [blank.clone(), vec![0]] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(cached_icon(&path, 1, || Some(good.clone())).unwrap(), good);
            assert_eq!(std::fs::read(&path).unwrap(), good);
        }
        assert_eq!(cached_icon(&path, 1, || panic!("fresh entry fetched twice")).unwrap(), good);
        std::fs::File::options().write(true).open(&path).unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(90_000)).unwrap();
        assert_eq!(cached_icon(&path, 1, || Some(blank)).unwrap(), good);
        assert_eq!(cached_icon(&path, 1, || None).unwrap(), good);
        let changed = vec![1, 2, 3, 255];
        assert_eq!(cached_icon(&path, 1, || Some(changed.clone())).unwrap(), changed);
        assert_eq!(std::fs::read(&path).unwrap(), changed);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn repair_damaged_ico_without_replacing_it_with_empty_pixels() {
        let path = std::env::temp_dir().join(format!("orchard-{}.ico", crate::random_token_hex(8).unwrap()));
        let pixels = [10, 20, 30, 255];
        write_bgra_as_ico(1, &pixels, &path).unwrap();
        let icon = std::fs::read(&path).unwrap();
        std::fs::write(&path, vec![0; icon.len()]).unwrap();
        write_bgra_as_ico(1, &pixels, &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), icon);
        assert!(write_bgra_as_ico(1, &[0; 4], &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), icon);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod webdav_secret_tests {
    #[test]
    fn matches_the_documented_derivation() {
        // sha256("orchard-webdav:abc"); orchard-agent derives the same value in Swift.
        assert_eq!(
            super::webdav_secret("abc"),
            "831f90e9e994c8c3dbd99b61418e6996266e4fd95856640abaf23bd7ec1e2609"
        );
        assert_ne!(super::webdav_secret("abc"), super::webdav_secret("abd"));
    }
}

#[cfg(test)]
mod window_stack_tests {
    use super::GuestWindowStack;
    use serde_json::json;

    #[test]
    fn menu_owner_follows_guest_process_not_the_first_visible_window() {
        let mut reply = json!({
            "ok": true,
            "windows": [
                {"id":1,"owner":"Notes","title":"Panel","x":0,"y":40,"w":160,"h":90,"layer":3},
                {"id":2,"owner":"Safari","title":"Inspector","x":150,"y":70,"w":450,"h":300},
                {"id":3,"owner":"Safari","title":"Page","x":20,"y":90,"w":800,"h":700},
                {"id":4,"owner":"Notes","title":"Note","x":400,"y":90,"w":600,"h":500}
            ]
        });
        // Legacy agents only provide z-order. The first normal window identifies the owner.
        let legacy: GuestWindowStack = serde_json::from_value(reply.clone()).unwrap();
        assert!(legacy.owns_menu(&legacy.windows[1]));
        assert!(legacy.owns_menu(&legacy.windows[2]));
        assert!(!legacy.owns_menu(&legacy.windows[3]));

        reply["frontmost_windows"] = json!([1, 4]);
        let notes: GuestWindowStack = serde_json::from_value(reply.clone()).unwrap();
        assert!(!notes.owns_menu(&notes.windows[1]));
        assert!(!notes.owns_menu(&notes.windows[2]));
        assert!(notes.owns_menu(&notes.windows[3]));

        reply["frontmost_windows"] = json!([]);
        let finder: GuestWindowStack = serde_json::from_value(reply).unwrap();
        assert!(finder.windows.iter().all(|w| !finder.owns_menu(w)));
    }
}

#[cfg(test)]
mod activity_tests {
    use super::GuestActivity;

    #[test]
    fn hidden_windows_do_not_block_idle_but_work_does() {
        let mut a = GuestActivity { app_windows: 3, ..Default::default() };
        assert!(a.is_idle());
        a.running_execs = 1;
        assert!(!a.is_idle());
        a.running_execs = 0;
        a.shell_sessions = 1;
        assert!(!a.is_idle());
        a.shell_sessions = 0;
        a.webdriver_sessions = 1;
        assert!(!a.is_idle());
    }
}
