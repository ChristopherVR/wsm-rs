//! Native stdio MCP (Model Context Protocol) server (`wsm mcp`) with full `@playwright/mcp`
//! tool parity, driving real Apple Safari (`Safari.app`) inside macOS via `safaridriver`.
//!
//! Configure in any MCP client (Antigravity, Claude Code, Cursor, VS Code):
//! ```json
//! {
//!   "mcpServers": {
//!     "orchard-safari": {
//!       "command": "wsm",
//!       "args": ["mcp"]
//!     }
//!   }
//! }
//! ```

use std::io::{self, BufRead, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use wsm_core::{WsmConfig, default_data_dir};

use crate::agent_client::AgentClient;
use crate::webdriver::SafariWebDriverClient;

const SERVER_NAME: &str = "orchard-safari-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// MCP protocol revisions this server speaks, newest first. It only uses the tools capability,
/// which is unchanged across these revisions.
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Default directory for files the MCP client asks to save (screenshots, PDFs, snapshots).
pub fn default_mcp_output_dir() -> PathBuf {
    std::env::temp_dir().join("wsm-mcp-output")
}

/// Run the stdio JSON-RPC 2.0 MCP server. All protocol traffic uses stdin/stdout;
/// diagnostic output goes strictly to stderr.
pub async fn run_mcp_server(config: WsmConfig, webdriver_url: String, output_dir: PathBuf) -> Result<()> {
    // Keep `wsmd` alive while any MCP client is connected so idle auto-pause never freezes Safari.
    let stop_hb = Arc::new(AtomicBool::new(false));
    let stop_hb_bg = Arc::clone(&stop_hb);
    let control_addr = config.daemon.control_addr.clone();
    std::thread::spawn(move || {
        let send_hb = || {
            if let Ok(addr) = control_addr.parse()
                && let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(400))
            {
                let _ = s.set_write_timeout(Some(Duration::from_millis(400)));
                if let Ok(line) =
                    wsm_daemon::request_line(&wsm_daemon::DaemonRequest::Heartbeat)
                {
                    let _ = s.write_all(line.as_bytes());
                }
            }
        };
        send_hb();
        let mut ticks = 0u32;
        while !stop_hb_bg.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(1));
            ticks += 1;
            if ticks >= 15 {
                ticks = 0;
                send_hb();
            }
        }
    });

    let mut state = McpServerState::new(config, webdriver_url, output_dir);
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line_res in stdin.lock().lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(stdout, "{err_resp}")?;
                stdout.flush()?;
                continue;
            }
        };

        if let Some(resp) = state.handle_jsonrpc(req).await {
            writeln!(stdout, "{resp}")?;
            stdout.flush()?;
        }
    }

    stop_hb.store(true, Ordering::Relaxed);
    let _ = state.wd.close_session().await;
    Ok(())
}

struct McpServerState {
    config: WsmConfig,
    agent: AgentClient,
    wd: SafariWebDriverClient,
    wd_bootstrapped: bool,
    output_dir: PathBuf,
    /// The current document was tagged by `mark_document` before the running action.
    document_marked: bool,
}

impl McpServerState {
    fn new(config: WsmConfig, webdriver_url: String, output_dir: PathBuf) -> Self {
        let agent = AgentClient::new(&config.daemon.guest_agent_addr);
        Self {
            config,
            agent,
            wd: SafariWebDriverClient::new(webdriver_url),
            wd_bootstrapped: false,
            output_dir,
            document_marked: false,
        }
    }

    /// Resolve a client-supplied `filename` inside the output directory, creating parent folders.
    fn output_path(&self, filename: &str) -> Result<PathBuf> {
        let path = resolve_output_path(&self.output_dir, filename)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        Ok(path)
    }

    /// Copy a host file into the macOS guest so `safaridriver` (which runs inside macOS) can read
    /// it. Paths that are not host files but are absolute POSIX paths are passed through as
    /// paths that already exist in the guest.
    fn stage_upload_in_guest(&self, path: &str) -> Result<String> {
        let src = Path::new(path);
        if !src.is_file() {
            if path.starts_with('/') {
                return Ok(path.to_string());
            }
            bail!("upload file not found on host: {path}");
        }
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .context("upload path has no file name")?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let stage_id = format!("mcp-upload-{}-{nanos}", std::process::id());
        let bridge_token = wsm_integration::agent::load_or_create_agent_token()?;
        let drops_port = self.config.daemon.bridge_drops_port;

        let drops = default_data_dir().join("drops").join("to-macos");
        std::fs::create_dir_all(&drops)?;
        let staged = drops.join(&stage_id);
        std::fs::copy(src, &staged)
            .with_context(|| format!("failed to stage {} for upload", src.display()))?;

        let guest_dir = format!("/tmp/orchard-uploads/{stage_id}");
        let guest_path = format!("{guest_dir}/{name}");
        // The URL carries the bridge token: hand it to curl on stdin (printf is a shell
        // builtin), never as an argument, which `ps` shows to every macOS user.
        let url = format!("http://10.0.2.2:{drops_port}/{bridge_token}/to-macos/{stage_id}");
        let script = format!(
            "mkdir -p {} && printf 'url = \"%s\"\\n' \"$ORCHARD_STAGE_URL\" | curl -fsS -K - -o {}",
            sh_quote(&guest_dir),
            sh_quote(&guest_path)
        );
        let result = self
            .agent
            .exec_shell_env(&script, &[("ORCHARD_STAGE_URL", url.as_str())], Duration::from_secs(120))
            .and_then(|r| {
                if r.timed_out {
                    anyhow::bail!("copying {path} into macOS timed out");
                }
                Ok((r.exit_code, r.stdout, r.stderr))
            });
        let _ = std::fs::remove_file(&staged);
        let (code, _, stderr) = result?;
        if code != 0 {
            bail!("failed to copy {path} into macOS (exit {code}): {}", stderr.trim());
        }
        Ok(guest_path)
    }

    async fn ensure_safari_ready(&mut self) -> Result<()> {
        if self.wd_bootstrapped && self.wd.status_ready().await {
            return Ok(());
        }
        if !crate::ensure_guest_ready(&self.config).await {
            bail!("macOS guest did not become ready. Run `wsm start` and verify `wsm doctor`.");
        }
        self.wd.ensure_guest_safaridriver(&self.agent).await?;
        self.wd_bootstrapped = true;
        Ok(())
    }

    async fn handle_jsonrpc(&mut self, req: Value) -> Option<Value> {
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // JSON-RPC notifications (no `id`) never receive a response
        id.as_ref()?;

        let result = match method {
            "initialize" => {
                let requested = params.get("protocolVersion").and_then(Value::as_str);
                let proto = negotiate_protocol_version(requested);
                Ok(json!({
                    "protocolVersion": proto,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION
                    }
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": build_tool_definitions() })),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                match self.dispatch_tool(name, &args).await {
                    Ok(content) => Ok(json!({
                        "content": content,
                        "isError": false
                    })),
                    Err(e) => Ok(json!({
                        "content": [{
                            "type": "text",
                            "text": format!("Error executing {name}: {e}")
                        }],
                        "isError": true
                    })),
                }
            }
            other => Err((-32601, format!("Method not found: {other}"))),
        };

        let resp_id = id.unwrap_or(Value::Null);
        match result {
            Ok(res) => Some(json!({
                "jsonrpc": "2.0",
                "id": resp_id,
                "result": res
            })),
            Err((code, msg)) => Some(json!({
                "jsonrpc": "2.0",
                "id": resp_id,
                "error": { "code": code, "message": msg }
            })),
        }
    }

    /// Tag the current document before an action that may navigate (a click on a link, Enter
    /// in a form), so [`Self::settle_navigation`] can tell whether a new page is loading.
    async fn mark_document(&mut self) {
        self.document_marked = self
            .wd
            .execute_script(
                "window.__orchardMark = 1; window.__orchardLeaving = false; \
                 window.addEventListener('beforeunload', () => { window.__orchardLeaving = true; }, { once: true }); \
                 return true;",
                vec![],
            )
            .await
            .is_ok();
    }

    /// Like Playwright, report the page an action led to rather than the one it left: if the
    /// action started a navigation, wait (bounded) until the new document has loaded.
    async fn settle_navigation(&mut self) {
        if !std::mem::take(&mut self.document_marked) {
            return;
        }
        const PROBE: &str = "return { marked: window.__orchardMark === 1, leaving: !!window.__orchardLeaving, ready: document.readyState };";
        let start = std::time::Instant::now();
        let mut navigating = false;
        loop {
            let state = self.wd.execute_script(PROBE, vec![]).await.ok();
            let marked = state.as_ref().and_then(|v| v.get("marked")).and_then(Value::as_bool);
            let leaving = state.as_ref().and_then(|v| v.get("leaving")).and_then(Value::as_bool);
            let ready = state.as_ref().and_then(|v| v.get("ready")).and_then(Value::as_str);
            match (marked, leaving) {
                // Old document, no navigation started: give it a short window to start one.
                (Some(true), Some(false)) if !navigating => {
                    if start.elapsed() > std::time::Duration::from_millis(400) {
                        return;
                    }
                }
                // A new document: done once it has loaded.
                (Some(false), _) if ready == Some("complete") => {
                    let _ = self.wd.ensure_shim().await;
                    return;
                }
                // Unloading, or between documents (scripts can fail meanwhile).
                _ => navigating = true,
            }
            if start.elapsed() > std::time::Duration::from_secs(15) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    async fn page_state_markdown(&mut self, include_snapshot: bool) -> Result<String> {
        self.settle_navigation().await;
        let url = self.wd.current_url().await.unwrap_or_default();
        let title = self.wd.title().await.unwrap_or_default();
        let mut out = format!("### Page\n- Page URL: {url}\n- Page Title: {title}\n");
        if include_snapshot {
            let snap = self.wd.snapshot(None, None, false).await.unwrap_or_default();
            out.push_str("\n### Snapshot\n```yaml\n");
            out.push_str(&snap);
            out.push_str("\n```\n");
        }
        Ok(out)
    }

    async fn dispatch_tool(&mut self, name: &str, args: &Value) -> Result<Vec<Value>> {
        if name == "browser_close" {
            self.wd.close_session().await?;
            return Ok(text_content("Safari session closed."));
        }

        self.ensure_safari_ready().await?;

        if matches!(
            name,
            "browser_click"
                | "browser_type"
                | "browser_press_key"
                | "browser_fill_form"
                | "browser_select_option"
                | "browser_drag"
                | "browser_mouse_click_xy"
        ) {
            self.mark_document().await;
        }

        match name {
            // --- Navigation & Lifecycle ---
            "browser_navigate" => {
                let raw_url = req_str(args, "url")?;
                let url = if raw_url.contains("://") {
                    raw_url.to_string()
                } else {
                    format!("https://{raw_url}")
                };
                if let Some(port) = crate::extract_localhost_port(&url) {
                    let _ = self.agent.forward_localhost_port(port);
                }
                self.wd.navigate(&url).await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_navigate_back" => {
                self.wd.back().await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_tabs" => {
                let action = args.get("action").and_then(Value::as_str).unwrap_or("list");
                let index = args.get("index").and_then(Value::as_u64).map(|i| i as usize);
                match action {
                    "new" => {
                        let h = self.wd.new_tab().await?;
                        self.wd.switch_to_window(&h).await?;
                    }
                    "select" => {
                        let handles = self.wd.window_handles().await?;
                        let idx = index.unwrap_or(0);
                        let h = handles
                            .get(idx)
                            .ok_or_else(|| anyhow::anyhow!("Tab index {idx} out of range"))?;
                        self.wd.switch_to_window(h).await?;
                    }
                    "close" => {
                        if let Some(idx) = index {
                            let handles = self.wd.window_handles().await?;
                            if let Some(h) = handles.get(idx) {
                                self.wd.switch_to_window(h).await?;
                            }
                        }
                        self.wd.close_window().await?;
                        let rem = self.wd.window_handles().await?;
                        if let Some(first) = rem.first() {
                            let _ = self.wd.switch_to_window(first).await;
                        }
                    }
                    _ => {}
                }
                let handles = self.wd.window_handles().await?;
                let current = self.wd.current_window_handle().await.unwrap_or_default();
                let mut lines = vec!["### Open Tabs".to_string()];
                for (i, h) in handles.iter().enumerate() {
                    let cur = if h == &current { " (current)" } else { "" };
                    lines.push(format!("- {i}: {h}{cur}"));
                }
                Ok(text_content(lines.join("\n")))
            }
            "browser_resize" => {
                let w = args.get("width").and_then(Value::as_i64).unwrap_or(1280);
                let h = args.get("height").and_then(Value::as_i64).unwrap_or(800);
                self.wd.set_window_rect(w, h).await?;
                Ok(text_content(format!("Resized Safari window to {w}x{h}.")))
            }
            "browser_wait_for" => {
                if let Some(secs) = args.get("time").and_then(Value::as_f64) {
                    tokio::time::sleep(Duration::from_secs_f64(secs.clamp(0.0, 60.0))).await;
                }
                let text = args.get("text").and_then(Value::as_str);
                let text_gone = args.get("textGone").and_then(Value::as_str);
                if text.is_some() || text_gone.is_some() {
                    let deadline = std::time::Instant::now() + Duration::from_secs(15);
                    loop {
                        let body = self
                            .wd
                            .execute_script("return (document.body && document.body.innerText) || '';", vec![])
                            .await?
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        let ok_present = text.map(|t| body.contains(t)).unwrap_or(true);
                        let ok_gone = text_gone.map(|t| !body.contains(t)).unwrap_or(true);
                        if ok_present && ok_gone {
                            break;
                        }
                        if std::time::Instant::now() >= deadline {
                            bail!("Timed out waiting for condition (text={text:?}, textGone={text_gone:?})");
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
                Ok(text_content(self.page_state_markdown(true).await?))
            }

            // --- Snapshot, Screenshot, Console, Network, Evaluate ---
            "browser_snapshot" => {
                let target = get_target(args);
                let depth = args.get("depth").and_then(Value::as_u64);
                let boxes = args.get("boxes").and_then(Value::as_bool).unwrap_or(false);
                let snap = self.wd.snapshot(target, depth, boxes).await?;
                if let Some(filename) = args.get("filename").and_then(Value::as_str) {
                    let path = self.output_path(filename)?;
                    std::fs::write(&path, &snap)?;
                    return Ok(text_content(format!("Saved snapshot to {}", path.display())));
                }
                let url = self.wd.current_url().await.unwrap_or_default();
                let title = self.wd.title().await.unwrap_or_default();
                Ok(text_content(format!(
                    "### Page\n- Page URL: {url}\n- Page Title: {title}\n\n### Snapshot\n```yaml\n{snap}\n```"
                )))
            }
            "browser_take_screenshot" => {
                let b64 = if let Some(target) = get_target(args) {
                    self.wd.element_screenshot_base64(target).await?
                } else {
                    self.wd.screenshot_base64().await?
                };
                if let Some(filename) = args.get("filename").and_then(Value::as_str) {
                    let raw = decode_base64(&b64)?;
                    let path = self.output_path(filename)?;
                    std::fs::write(&path, raw)?;
                    return Ok(vec![
                        json!({ "type": "text", "text": format!("Saved Safari screenshot to {}", path.display()) }),
                        json!({ "type": "image", "data": b64, "mimeType": "image/png" }),
                    ]);
                }
                Ok(vec![
                    json!({ "type": "text", "text": "Captured Safari screenshot." }),
                    json!({ "type": "image", "data": b64, "mimeType": "image/png" }),
                ])
            }
            "browser_pdf_save" => {
                let filename = args
                    .get("filename")
                    .and_then(Value::as_str)
                    .unwrap_or("safari-page.pdf");
                let b64 = self.wd.print_pdf_base64().await?;
                let raw = decode_base64(&b64)?;
                let path = self.output_path(filename)?;
                std::fs::write(&path, raw)?;
                Ok(text_content(format!("Saved PDF to {}", path.display())))
            }
            "browser_console_messages" => {
                self.wd.ensure_shim().await?;
                let level = args.get("level").and_then(Value::as_str).unwrap_or("info");
                let rank = |l: &str| match l {
                    "error" => 3,
                    "warning" => 2,
                    "info" => 1,
                    _ => 0,
                };
                let min_rank = rank(level);
                let msgs = self
                    .wd
                    .execute_script("return window.__orchardMcp.state.console;", vec![])
                    .await?;
                let mut lines = Vec::new();
                if let Some(arr) = msgs.as_array() {
                    for m in arr {
                        let lvl = m.get("level").and_then(Value::as_str).unwrap_or("info");
                        if rank(lvl) >= min_rank {
                            let txt = m.get("text").and_then(Value::as_str).unwrap_or("");
                            lines.push(format!("[{}] {}", lvl.to_uppercase(), txt));
                        }
                    }
                }
                let out = if lines.is_empty() {
                    "(no console messages)".to_string()
                } else {
                    lines.join("\n")
                };
                if let Some(filename) = args.get("filename").and_then(Value::as_str) {
                    let path = self.output_path(filename)?;
                    std::fs::write(&path, &out)?;
                    return Ok(text_content(format!("Saved console messages to {}", path.display())));
                }
                Ok(text_content(out))
            }
            "browser_network_requests" => {
                self.wd.ensure_shim().await?;
                let include_static = args
                    .get("includeStatic")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let reqs = self
                    .wd
                    .execute_script(
                        "return window.__orchardMcp.getNetwork(arguments[0]);",
                        vec![json!(include_static)],
                    )
                    .await?;
                let mut lines = Vec::new();
                if let Some(arr) = reqs.as_array() {
                    for r in arr {
                        let m = r.get("method").and_then(Value::as_str).unwrap_or("GET");
                        let u = r.get("url").and_then(Value::as_str).unwrap_or("");
                        let s = r.get("status").and_then(Value::as_i64).unwrap_or(0);
                        let t = r.get("type").and_then(Value::as_str).unwrap_or("resource");
                        lines.push(format!("[{m}] {u} => {s} ({t})"));
                    }
                }
                let out = if lines.is_empty() {
                    "(no network requests recorded)".to_string()
                } else {
                    lines.join("\n")
                };
                if let Some(filename) = args.get("filename").and_then(Value::as_str) {
                    let path = self.output_path(filename)?;
                    std::fs::write(&path, &out)?;
                    return Ok(text_content(format!("Saved network requests to {}", path.display())));
                }
                Ok(text_content(out))
            }
            "browser_evaluate" => {
                self.wd.ensure_shim().await?;
                let func = req_str(args, "function")?;
                let target = get_target(args);
                let script = r#"
                    const fnSrc = arguments[0];
                    const tgt = arguments[1];
                    const fn = (0, eval)('(' + fnSrc + ')');
                    const el = tgt ? window.__orchardMcp.resolveTarget(tgt) : undefined;
                    const res = typeof fn === 'function' ? fn(el) : fn;
                    return res === undefined ? null : res;
                "#;
                let res = self
                    .wd
                    .execute_script(script, vec![json!(func), json!(target)])
                    .await?;
                let formatted = serde_json::to_string_pretty(&res)?;
                if let Some(filename) = args.get("filename").and_then(Value::as_str) {
                    let path = self.output_path(filename)?;
                    std::fs::write(&path, &formatted)?;
                    return Ok(text_content(format!("Saved evaluation result to {}", path.display())));
                }
                Ok(text_content(format!("### Result\n```json\n{formatted}\n```")))
            }

            // --- Element Interaction ---
            "browser_click" => {
                self.wd.ensure_shim().await?;
                let target = req_target(args)?;
                let dbl = args.get("doubleClick").and_then(Value::as_bool).unwrap_or(false);
                let button = parse_button(args.get("button").and_then(Value::as_str));
                let center = self
                    .wd
                    .execute_script(
                        r#"
                        const el = window.__orchardMcp.resolveTarget(arguments[0]);
                        if (!el) return null;
                        el.scrollIntoView({ block: 'center', inline: 'center' });
                        const r = el.getBoundingClientRect();
                        return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
                        "#,
                        vec![json!(target)],
                    )
                    .await?;
                let (x, y) = parse_xy(&center).with_context(|| format!("Element '{target}' not found"))?;
                self.wd.mouse_click_xy(x, y, button, if dbl { 2 } else { 1 }).await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_hover" => {
                self.wd.ensure_shim().await?;
                let target = req_target(args)?;
                let center = self
                    .wd
                    .execute_script(
                        r#"
                        const el = window.__orchardMcp.resolveTarget(arguments[0]);
                        if (!el) return null;
                        el.scrollIntoView({ block: 'center', inline: 'center' });
                        const r = el.getBoundingClientRect();
                        return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
                        "#,
                        vec![json!(target)],
                    )
                    .await?;
                let (x, y) = parse_xy(&center).with_context(|| format!("Element '{target}' not found"))?;
                self.wd.mouse_move_xy(x, y).await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_type" => {
                self.wd.ensure_shim().await?;
                let target = req_target(args)?;
                let text = req_str(args, "text")?;
                let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(false);
                let elem = self.wd.find_element_by_target(target).await?;
                self.wd.element_send_keys(&elem, text).await?;
                if submit {
                    self.wd.press_key("Enter").await?;
                }
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_fill_form" => {
                self.wd.ensure_shim().await?;
                let fields = args
                    .get("fields")
                    .and_then(Value::as_array)
                    .ok_or_else(|| anyhow::anyhow!("Missing 'fields' array"))?;
                for field in fields {
                    let target = get_target(field)
                        .ok_or_else(|| anyhow::anyhow!("Field missing 'ref' or 'target'"))?;
                    let ftype = field.get("type").and_then(Value::as_str).unwrap_or("textbox");
                    let value = field.get("value").cloned().unwrap_or(Value::Null);
                    self.wd
                        .execute_script(
                            r#"
                            const el = window.__orchardMcp.resolveTarget(arguments[0]);
                            if (!el) throw new Error('Element not found: ' + arguments[0]);
                            const ftype = arguments[1];
                            const val = arguments[2];
                            el.focus();
                            if (ftype === 'checkbox' || ftype === 'radio' || el.type === 'checkbox' || el.type === 'radio') {
                              el.checked = Boolean(val === true || val === 'true');
                              el.dispatchEvent(new Event('change', { bubbles: true }));
                            } else if (ftype === 'combobox' || el.tagName === 'SELECT') {
                              el.value = String(val ?? '');
                              el.dispatchEvent(new Event('change', { bubbles: true }));
                            } else {
                              const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
                              const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
                              if (setter) setter.call(el, String(val ?? '')); else el.value = String(val ?? '');
                              el.dispatchEvent(new Event('input', { bubbles: true }));
                              el.dispatchEvent(new Event('change', { bubbles: true }));
                            }
                            return true;
                            "#,
                            vec![json!(target), json!(ftype), value],
                        )
                        .await?;
                }
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_select_option" => {
                self.wd.ensure_shim().await?;
                let target = req_target(args)?;
                let values = args
                    .get("values")
                    .and_then(Value::as_array)
                    .ok_or_else(|| anyhow::anyhow!("Missing 'values' array"))?;
                self.wd
                    .execute_script(
                        r#"
                        const el = window.__orchardMcp.resolveTarget(arguments[0]);
                        if (!el) throw new Error('Select element not found');
                        const wanted = new Set(arguments[1].map(String));
                        for (const opt of el.options || []) {
                          opt.selected = wanted.has(opt.value) || wanted.has(opt.text.trim());
                        }
                        el.dispatchEvent(new Event('input', { bubbles: true }));
                        el.dispatchEvent(new Event('change', { bubbles: true }));
                        return true;
                        "#,
                        vec![json!(target), json!(values)],
                    )
                    .await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_drag" => {
                self.wd.ensure_shim().await?;
                let start_t = args
                    .get("startTarget")
                    .or_else(|| args.get("startRef"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow::anyhow!("Missing 'startTarget' or 'startRef'"))?;
                let end_t = args
                    .get("endTarget")
                    .or_else(|| args.get("endRef"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow::anyhow!("Missing 'endTarget' or 'endRef'"))?;
                let pts = self
                    .wd
                    .execute_script(
                        r#"
                        const a = window.__orchardMcp.resolveTarget(arguments[0]);
                        const b = window.__orchardMcp.resolveTarget(arguments[1]);
                        if (!a || !b) return null;
                        const ra = a.getBoundingClientRect();
                        const rb = b.getBoundingClientRect();
                        return [
                          Math.round(ra.left + ra.width/2), Math.round(ra.top + ra.height/2),
                          Math.round(rb.left + rb.width/2), Math.round(rb.top + rb.height/2)
                        ];
                        "#,
                        vec![json!(start_t), json!(end_t)],
                    )
                    .await?;
                let arr = pts
                    .as_array()
                    .filter(|a| a.len() == 4)
                    .ok_or_else(|| anyhow::anyhow!("Could not locate drag source or destination"))?;
                self.wd
                    .mouse_drag_xy(
                        arr[0].as_i64().unwrap_or(0),
                        arr[1].as_i64().unwrap_or(0),
                        arr[2].as_i64().unwrap_or(0),
                        arr[3].as_i64().unwrap_or(0),
                    )
                    .await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_press_key" => {
                let key = req_str(args, "key")?;
                self.wd.press_key(key).await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_handle_dialog" => {
                let accept = args.get("accept").and_then(Value::as_bool).unwrap_or(true);
                let prompt_text = args.get("promptText").and_then(Value::as_str);
                self.wd.handle_dialog(accept, prompt_text).await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_file_upload" => {
                let paths = args
                    .get("paths")
                    .and_then(Value::as_array)
                    .ok_or_else(|| anyhow::anyhow!("Missing 'paths' array"))?;
                let target = get_target(args).unwrap_or("input[type='file']");
                let guest_paths = paths
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|p| self.stage_upload_in_guest(p))
                    .collect::<Result<Vec<_>>>()?;
                if guest_paths.is_empty() {
                    bail!("'paths' must contain at least one file path");
                }
                let elem = self.wd.find_element_by_target(target).await?;
                self.wd.element_send_keys(&elem, &guest_paths.join("\n")).await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }

            // --- Vision / Coordinate Mouse Tools ---
            "browser_mouse_move_xy" => {
                let x = req_i64(args, "x")?;
                let y = req_i64(args, "y")?;
                self.wd.mouse_move_xy(x, y).await?;
                Ok(text_content(format!("Moved mouse to ({x}, {y}).")))
            }
            "browser_mouse_click_xy" => {
                let x = req_i64(args, "x")?;
                let y = req_i64(args, "y")?;
                let button = parse_button(args.get("button").and_then(Value::as_str));
                let clicks = args.get("clickCount").and_then(Value::as_u64).unwrap_or(1) as u32;
                self.wd.mouse_click_xy(x, y, button, clicks).await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_mouse_down" => {
                let button = parse_button(args.get("button").and_then(Value::as_str));
                self.wd.mouse_down(button).await?;
                Ok(text_content("Mouse button pressed."))
            }
            "browser_mouse_up" => {
                let button = parse_button(args.get("button").and_then(Value::as_str));
                self.wd.mouse_up(button).await?;
                Ok(text_content("Mouse button released."))
            }
            "browser_mouse_drag_xy" => {
                let sx = req_i64(args, "startX")?;
                let sy = req_i64(args, "startY")?;
                let ex = req_i64(args, "endX")?;
                let ey = req_i64(args, "endY")?;
                self.wd.mouse_drag_xy(sx, sy, ex, ey).await?;
                Ok(text_content(self.page_state_markdown(true).await?))
            }
            "browser_mouse_wheel" => {
                let dx = args.get("deltaX").and_then(Value::as_i64).unwrap_or(0);
                let dy = args.get("deltaY").and_then(Value::as_i64).unwrap_or(0);
                self.wd.mouse_wheel(dx, dy).await?;
                Ok(text_content(format!("Scrolled by ({dx}, {dy}).")))
            }

            // --- Cookies ---
            "browser_cookie_list" => {
                let v = self.wd.get_cookies().await?;
                Ok(text_content(serde_json::to_string_pretty(&v)?))
            }
            "browser_cookie_get" => {
                let cname = req_str(args, "name")?;
                let v = self.wd.get_cookie(cname).await?;
                Ok(text_content(serde_json::to_string_pretty(&v)?))
            }
            "browser_cookie_set" => {
                let cname = req_str(args, "name")?;
                let cval = req_str(args, "value")?;
                let mut cookie = json!({ "name": cname, "value": cval });
                for k in ["domain", "path", "secure", "httpOnly", "sameSite"] {
                    if let Some(v) = args.get(k) {
                        cookie[k] = v.clone();
                    }
                }
                self.wd.add_cookie(cookie).await?;
                Ok(text_content(format!("Cookie '{cname}' set.")))
            }
            "browser_cookie_delete" => {
                let cname = req_str(args, "name")?;
                self.wd.delete_cookie(cname).await?;
                Ok(text_content(format!("Cookie '{cname}' deleted.")))
            }
            "browser_cookie_clear" => {
                self.wd.delete_all_cookies().await?;
                Ok(text_content("All cookies cleared."))
            }

            // --- localStorage & sessionStorage ---
            "browser_localstorage_list" => self.storage_list("localStorage").await,
            "browser_localstorage_get" => self.storage_get("localStorage", req_str(args, "key")?).await,
            "browser_localstorage_set" => {
                self.storage_set("localStorage", req_str(args, "key")?, req_str(args, "value")?)
                    .await
            }
            "browser_localstorage_delete" => {
                self.storage_delete("localStorage", req_str(args, "key")?).await
            }
            "browser_localstorage_clear" => self.storage_clear("localStorage").await,
            "browser_sessionstorage_list" => self.storage_list("sessionStorage").await,
            "browser_sessionstorage_get" => {
                self.storage_get("sessionStorage", req_str(args, "key")?).await
            }
            "browser_sessionstorage_set" => {
                self.storage_set("sessionStorage", req_str(args, "key")?, req_str(args, "value")?)
                    .await
            }
            "browser_sessionstorage_delete" => {
                self.storage_delete("sessionStorage", req_str(args, "key")?).await
            }
            "browser_sessionstorage_clear" => self.storage_clear("sessionStorage").await,

            // --- Verification & Visual Helpers ---
            "browser_verify_element_visible" => {
                self.wd.ensure_shim().await?;
                let role = args.get("role").and_then(Value::as_str).unwrap_or("");
                let name_q = args.get("accessibleName").and_then(Value::as_str).unwrap_or("");
                let snap = self.wd.snapshot(None, None, false).await?;
                let found = snap.lines().any(|l| {
                    (role.is_empty() || l.contains(&format!("- {role}")))
                        && (name_q.is_empty() || l.contains(name_q))
                });
                if found {
                    Ok(text_content(format!("Verified element visible (role={role:?}, name={name_q:?}).")))
                } else {
                    bail!("Element not visible (role={role:?}, name={name_q:?})")
                }
            }
            "browser_verify_text_visible" => {
                let txt = req_str(args, "text")?;
                let body = self
                    .wd
                    .execute_script("return (document.body && document.body.innerText) || '';", vec![])
                    .await?
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                if body.contains(txt) {
                    Ok(text_content(format!("Verified text visible: {txt:?}")))
                } else {
                    bail!("Text not visible on page: {txt:?}")
                }
            }
            "browser_verify_value" => {
                self.wd.ensure_shim().await?;
                let target = req_target(args)?;
                let expected = req_str(args, "value")?;
                let actual = self
                    .wd
                    .execute_script(
                        "const el = window.__orchardMcp.resolveTarget(arguments[0]); return el ? String(el.value ?? el.textContent ?? '') : null;",
                        vec![json!(target)],
                    )
                    .await?;
                if actual.as_str() == Some(expected) {
                    Ok(text_content(format!("Verified value matches {expected:?}.")))
                } else {
                    bail!("Value mismatch: expected {expected:?}, got {actual:?}")
                }
            }
            "browser_verify_list_visible" => {
                self.wd.ensure_shim().await?;
                let items = args
                    .get("items")
                    .and_then(Value::as_array)
                    .ok_or_else(|| anyhow::anyhow!("Missing 'items' array"))?;
                let body = self
                    .wd
                    .execute_script("return (document.body && document.body.innerText) || '';", vec![])
                    .await?
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                for it in items {
                    if let Some(s) = it.as_str()
                        && !body.contains(s)
                    {
                        bail!("List item not visible: {s:?}");
                    }
                }
                Ok(text_content("Verified all list items are visible."))
            }
            "browser_highlight" => {
                self.wd.ensure_shim().await?;
                let target = req_target(args)?;
                let ok = self
                    .wd
                    .execute_script("return window.__orchardMcp.highlight(arguments[0]);", vec![json!(target)])
                    .await?
                    .as_bool()
                    .unwrap_or(false);
                if ok {
                    Ok(text_content(format!("Highlighted {target}.")))
                } else {
                    bail!("Could not highlight target '{target}'")
                }
            }
            "browser_hide_highlight" => {
                self.wd.ensure_shim().await?;
                self.wd
                    .execute_script("window.__orchardMcp.hideHighlight(); return true;", vec![])
                    .await?;
                Ok(text_content("Highlight hidden."))
            }
            "browser_generate_locator" => {
                self.wd.ensure_shim().await?;
                let target = req_target(args)?;
                let loc = self
                    .wd
                    .execute_script(
                        "return window.__orchardMcp.generateLocator(arguments[0]);",
                        vec![json!(target)],
                    )
                    .await?;
                Ok(text_content(loc.as_str().unwrap_or("").to_string()))
            }
            "browser_emulate_media" => {
                self.wd.ensure_shim().await?;
                let scheme = args.get("colorScheme").and_then(Value::as_str);
                self.wd
                    .execute_script(
                        r#"
                        const scheme = arguments[0];
                        document.documentElement.style.colorScheme = scheme || '';
                        return true;
                        "#,
                        vec![json!(scheme)],
                    )
                    .await?;
                Ok(text_content(format!("Updated media emulation (colorScheme={scheme:?}).")))
            }
            other => bail!("Unknown tool: {other}"),
        }
    }

    async fn storage_list(&mut self, store: &str) -> Result<Vec<Value>> {
        let script = format!(
            "const o = {{}}; for (let i = 0; i < {store}.length; i++) {{ const k = {store}.key(i); o[k] = {store}.getItem(k); }} return o;"
        );
        let v = self.wd.execute_script(&script, vec![]).await?;
        Ok(text_content(serde_json::to_string_pretty(&v)?))
    }

    async fn storage_get(&mut self, store: &str, key: &str) -> Result<Vec<Value>> {
        let script = format!("return {store}.getItem(arguments[0]);");
        let v = self.wd.execute_script(&script, vec![json!(key)]).await?;
        Ok(text_content(serde_json::to_string_pretty(&v)?))
    }

    async fn storage_set(&mut self, store: &str, key: &str, val: &str) -> Result<Vec<Value>> {
        let script = format!("{store}.setItem(arguments[0], arguments[1]); return true;");
        self.wd.execute_script(&script, vec![json!(key), json!(val)]).await?;
        Ok(text_content(format!("Set {store}[{key:?}].")))
    }

    async fn storage_delete(&mut self, store: &str, key: &str) -> Result<Vec<Value>> {
        let script = format!("{store}.removeItem(arguments[0]); return true;");
        self.wd.execute_script(&script, vec![json!(key)]).await?;
        Ok(text_content(format!("Deleted {store}[{key:?}].")))
    }

    async fn storage_clear(&mut self, store: &str) -> Result<Vec<Value>> {
        let script = format!("{store}.clear(); return true;");
        self.wd.execute_script(&script, vec![]).await?;
        Ok(text_content(format!("Cleared {store}.")))
    }
}

fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|r| SUPPORTED_PROTOCOL_VERSIONS.iter().copied().find(|v| *v == r))
        .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0])
}

/// Map a client-supplied file name to a path inside `output_dir`. Relative names are joined to
/// the output directory; absolute names are accepted only if they already point inside it.
/// Anything that could escape the directory (`..`, drive prefixes, other roots) is refused so a
/// page under test cannot steer the agent into writing arbitrary host files.
fn resolve_output_path(output_dir: &Path, filename: &str) -> Result<PathBuf> {
    let requested = Path::new(filename);
    let relative = if requested.is_absolute() {
        requested.strip_prefix(output_dir).map_err(|_| {
            anyhow::anyhow!(
                "refusing to write '{filename}': files can only be saved inside the MCP output directory {} (pass a relative name, or start `wsm mcp` with --output-dir)",
                output_dir.display()
            )
        })?
    } else {
        requested
    };
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        bail!("refusing to write '{filename}': path must stay inside {}", output_dir.display());
    }
    if relative.file_name().is_none() {
        bail!("'{filename}' is not a file name");
    }
    Ok(output_dir.join(relative))
}

/// Single-quote a value for the guest's `zsh -lc` command line.
pub(crate) fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn text_content(text: impl Into<String>) -> Vec<Value> {
    vec![json!({ "type": "text", "text": text.into() })]
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("Missing required string parameter '{key}'"))
}

fn req_i64(args: &Value, key: &str) -> Result<i64> {
    args.get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
        .ok_or_else(|| anyhow::anyhow!("Missing required numeric parameter '{key}'"))
}

fn get_target(args: &Value) -> Option<&str> {
    args.get("target")
        .or_else(|| args.get("ref"))
        .and_then(Value::as_str)
}

fn req_target(args: &Value) -> Result<&str> {
    get_target(args).ok_or_else(|| anyhow::anyhow!("Missing required 'target' (or 'ref') parameter"))
}

fn parse_button(btn: Option<&str>) -> u64 {
    match btn.unwrap_or("left") {
        "middle" => 1,
        "right" => 2,
        _ => 0,
    }
}

fn parse_xy(val: &Value) -> Option<(i64, i64)> {
    Some((val.get("x")?.as_i64()?, val.get("y")?.as_i64()?))
}

/// Pure-Rust standard base64 decoder (for saving screenshots/PDFs without extra dependencies).
pub fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => bail!("invalid base64 byte: {b}"),
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn tool_def(name: &str, title: &str, description: &str, read_only: bool, props: Value, req: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": props,
            "required": req
        },
        "annotations": {
            "title": title,
            "readOnlyHint": read_only
        }
    })
}

/// Build the full `@playwright/mcp`-compatible tool catalog backed by real Apple Safari.
pub fn build_tool_definitions() -> Vec<Value> {
    vec![
        tool_def("browser_navigate", "Navigate to a URL", "Navigate real macOS Safari to a URL", false, json!({
            "url": { "type": "string", "description": "The URL to navigate to" }
        }), &["url"]),
        tool_def("browser_navigate_back", "Go back", "Go back to the previous page in Safari history", false, json!({}), &[]),
        tool_def("browser_snapshot", "Page snapshot", "Capture accessibility snapshot of the current Safari page with ref=eN handles", true, json!({
            "target": { "type": "string", "description": "Optional element ref or CSS selector to scope the snapshot" },
            "ref": { "type": "string", "description": "Alias for target" },
            "depth": { "type": "number", "description": "Optional max tree depth" },
            "boxes": { "type": "boolean", "description": "Include [box=x,y,width,height] bounding boxes" },
            "filename": { "type": "string", "description": "Optional file path to save the snapshot" }
        }), &[]),
        tool_def("browser_click", "Click", "Perform click on a web page element in Safari", false, json!({
            "element": { "type": "string", "description": "Human-readable element description" },
            "target": { "type": "string", "description": "Element ref from snapshot (e.g. e5) or CSS selector" },
            "ref": { "type": "string", "description": "Alias for target" },
            "doubleClick": { "type": "boolean", "description": "Perform a double click" },
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "modifiers": { "type": "array", "items": { "type": "string" } }
        }), &[]),
        tool_def("browser_type", "Type text", "Type text into an editable element in Safari", false, json!({
            "element": { "type": "string" },
            "target": { "type": "string", "description": "Element ref or CSS selector" },
            "ref": { "type": "string", "description": "Alias for target" },
            "text": { "type": "string", "description": "Text to type" },
            "submit": { "type": "boolean", "description": "Press Enter after typing" },
            "slowly": { "type": "boolean" }
        }), &["text"]),
        tool_def("browser_fill_form", "Fill form", "Fill multiple form fields in Safari", false, json!({
            "fields": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "type": { "type": "string", "enum": ["textbox", "checkbox", "radio", "combobox", "slider"] },
                        "ref": { "type": "string" },
                        "target": { "type": "string" },
                        "value": {}
                    }
                }
            }
        }), &["fields"]),
        tool_def("browser_select_option", "Select option", "Select option(s) in a dropdown in Safari", false, json!({
            "element": { "type": "string" },
            "target": { "type": "string" },
            "ref": { "type": "string" },
            "values": { "type": "array", "items": { "type": "string" } }
        }), &["values"]),
        tool_def("browser_hover", "Hover mouse", "Hover over an element on the page in Safari", false, json!({
            "element": { "type": "string" },
            "target": { "type": "string" },
            "ref": { "type": "string" }
        }), &[]),
        tool_def("browser_drag", "Drag mouse", "Perform drag and drop between two elements", false, json!({
            "startElement": { "type": "string" },
            "startTarget": { "type": "string" },
            "startRef": { "type": "string" },
            "endElement": { "type": "string" },
            "endTarget": { "type": "string" },
            "endRef": { "type": "string" }
        }), &[]),
        tool_def("browser_press_key", "Press a key", "Press a keyboard key (e.g. Enter, ArrowLeft, Tab, a)", false, json!({
            "key": { "type": "string" }
        }), &["key"]),
        tool_def("browser_handle_dialog", "Handle dialog", "Accept or dismiss a JavaScript alert/confirm/prompt dialog", false, json!({
            "accept": { "type": "boolean" },
            "promptText": { "type": "string" }
        }), &["accept"]),
        tool_def("browser_file_upload", "Upload files", "Upload one or multiple files to a file input", false, json!({
            "paths": { "type": "array", "items": { "type": "string" } },
            "target": { "type": "string" },
            "ref": { "type": "string" }
        }), &["paths"]),
        tool_def("browser_take_screenshot", "Take a screenshot", "Take a PNG screenshot of the current Safari page or element", true, json!({
            "element": { "type": "string" },
            "target": { "type": "string" },
            "ref": { "type": "string" },
            "type": { "type": "string", "enum": ["png", "jpeg"] },
            "filename": { "type": "string" },
            "fullPage": { "type": "boolean" }
        }), &[]),
        tool_def("browser_pdf_save", "Save as PDF", "Save the current Safari page as a PDF file", true, json!({
            "filename": { "type": "string" }
        }), &[]),
        tool_def("browser_console_messages", "Get console messages", "Returns console messages captured in Safari", true, json!({
            "level": { "type": "string", "enum": ["error", "warning", "info", "debug"] },
            "all": { "type": "boolean" },
            "filename": { "type": "string" }
        }), &[]),
        tool_def("browser_network_requests", "List network requests", "Returns network requests made by the current Safari page", true, json!({
            "includeStatic": { "type": "boolean" },
            "filename": { "type": "string" }
        }), &[]),
        tool_def("browser_evaluate", "Evaluate JavaScript", "Evaluate a JavaScript function in Safari on page or element", false, json!({
            "function": { "type": "string", "description": "() => { ... } or (element) => { ... }" },
            "element": { "type": "string" },
            "target": { "type": "string" },
            "ref": { "type": "string" },
            "filename": { "type": "string" }
        }), &["function"]),
        tool_def("browser_resize", "Resize browser window", "Resize the Safari browser window", false, json!({
            "width": { "type": "number" },
            "height": { "type": "number" }
        }), &["width", "height"]),
        tool_def("browser_tabs", "Manage tabs", "List, create, close, or select a Safari browser tab", false, json!({
            "action": { "type": "string", "enum": ["list", "new", "close", "select"] },
            "index": { "type": "number" }
        }), &["action"]),
        tool_def("browser_wait_for", "Wait for", "Wait for text to appear/disappear or for a specified number of seconds", true, json!({
            "time": { "type": "number" },
            "text": { "type": "string" },
            "textGone": { "type": "string" }
        }), &[]),
        tool_def("browser_close", "Close browser", "Close the Safari WebDriver session", false, json!({}), &[]),
        // Vision / Coordinate mouse tools
        tool_def("browser_mouse_move_xy", "Move mouse", "Move mouse to viewport (x, y) coordinates", false, json!({
            "x": { "type": "number" }, "y": { "type": "number" }
        }), &["x", "y"]),
        tool_def("browser_mouse_click_xy", "Click at coordinates", "Click at viewport (x, y) coordinates", false, json!({
            "x": { "type": "number" }, "y": { "type": "number" },
            "button": { "type": "string", "enum": ["left", "right", "middle"] },
            "clickCount": { "type": "number" }
        }), &["x", "y"]),
        tool_def("browser_mouse_down", "Mouse down", "Press a mouse button down", false, json!({
            "button": { "type": "string", "enum": ["left", "right", "middle"] }
        }), &[]),
        tool_def("browser_mouse_up", "Mouse up", "Release a mouse button", false, json!({
            "button": { "type": "string", "enum": ["left", "right", "middle"] }
        }), &[]),
        tool_def("browser_mouse_drag_xy", "Drag coordinates", "Drag mouse from (startX, startY) to (endX, endY)", false, json!({
            "startX": { "type": "number" }, "startY": { "type": "number" },
            "endX": { "type": "number" }, "endY": { "type": "number" }
        }), &["startX", "startY", "endX", "endY"]),
        tool_def("browser_mouse_wheel", "Mouse wheel", "Scroll the mouse wheel by (deltaX, deltaY)", false, json!({
            "deltaX": { "type": "number" }, "deltaY": { "type": "number" }
        }), &["deltaY"]),
        // Cookies
        tool_def("browser_cookie_list", "List cookies", "List all cookies for the current Safari context", true, json!({}), &[]),
        tool_def("browser_cookie_get", "Get cookie", "Get a specific cookie by name", true, json!({
            "name": { "type": "string" }
        }), &["name"]),
        tool_def("browser_cookie_set", "Set cookie", "Set a cookie in Safari", false, json!({
            "name": { "type": "string" }, "value": { "type": "string" },
            "domain": { "type": "string" }, "path": { "type": "string" },
            "secure": { "type": "boolean" }, "httpOnly": { "type": "boolean" },
            "sameSite": { "type": "string" }
        }), &["name", "value"]),
        tool_def("browser_cookie_delete", "Delete cookie", "Delete a cookie by name", false, json!({
            "name": { "type": "string" }
        }), &["name"]),
        tool_def("browser_cookie_clear", "Clear cookies", "Clear all cookies", false, json!({}), &[]),
        // localStorage & sessionStorage
        tool_def("browser_localstorage_list", "List localStorage", "List all localStorage key-value pairs", true, json!({}), &[]),
        tool_def("browser_localstorage_get", "Get localStorage item", "Get a localStorage value by key", true, json!({ "key": { "type": "string" } }), &["key"]),
        tool_def("browser_localstorage_set", "Set localStorage item", "Set a localStorage key-value pair", false, json!({ "key": { "type": "string" }, "value": { "type": "string" } }), &["key", "value"]),
        tool_def("browser_localstorage_delete", "Delete localStorage item", "Delete a localStorage key", false, json!({ "key": { "type": "string" } }), &["key"]),
        tool_def("browser_localstorage_clear", "Clear localStorage", "Clear all localStorage items", false, json!({}), &[]),
        tool_def("browser_sessionstorage_list", "List sessionStorage", "List all sessionStorage key-value pairs", true, json!({}), &[]),
        tool_def("browser_sessionstorage_get", "Get sessionStorage item", "Get a sessionStorage value by key", true, json!({ "key": { "type": "string" } }), &["key"]),
        tool_def("browser_sessionstorage_set", "Set sessionStorage item", "Set a sessionStorage key-value pair", false, json!({ "key": { "type": "string" }, "value": { "type": "string" } }), &["key", "value"]),
        tool_def("browser_sessionstorage_delete", "Delete sessionStorage item", "Delete a sessionStorage key", false, json!({ "key": { "type": "string" } }), &["key"]),
        tool_def("browser_sessionstorage_clear", "Clear sessionStorage", "Clear all sessionStorage items", false, json!({}), &[]),
        // Verification & visual helpers
        tool_def("browser_verify_element_visible", "Verify element visible", "Verify an element with role and accessible name is visible", true, json!({
            "role": { "type": "string" }, "accessibleName": { "type": "string" }
        }), &["role", "accessibleName"]),
        tool_def("browser_verify_text_visible", "Verify text visible", "Verify text is visible on the page", true, json!({
            "text": { "type": "string" }
        }), &["text"]),
        tool_def("browser_verify_value", "Verify value", "Verify an element's value matches expected text", true, json!({
            "target": { "type": "string" }, "ref": { "type": "string" }, "value": { "type": "string" }
        }), &["value"]),
        tool_def("browser_verify_list_visible", "Verify list visible", "Verify all items in a list are visible on the page", true, json!({
            "items": { "type": "array", "items": { "type": "string" } }
        }), &["items"]),
        tool_def("browser_highlight", "Highlight element", "Highlight an element on the page in Safari", false, json!({
            "target": { "type": "string" }, "ref": { "type": "string" }
        }), &[]),
        tool_def("browser_hide_highlight", "Hide highlight", "Remove any active element highlight", false, json!({}), &[]),
        tool_def("browser_generate_locator", "Generate locator", "Generate a stable CSS/role locator for an element", true, json!({
            "target": { "type": "string" }, "ref": { "type": "string" }
        }), &[]),
        tool_def("browser_emulate_media", "Emulate media", "Emulate CSS media features such as colorScheme (light/dark)", false, json!({
            "colorScheme": { "type": "string", "enum": ["light", "dark", "no-preference"] },
            "reducedMotion": { "type": "string", "enum": ["reduce", "no-preference"] }
        }), &[]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webdriver::key_to_webdriver_code;

    #[test]
    fn exposes_full_playwright_mcp_tool_catalog_with_valid_schemas() {
        let tools = build_tool_definitions();
        assert!(tools.len() >= 44, "expected full playwright/mcp tool catalog, got {}", tools.len());
        let names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        for required in [
            "browser_navigate",
            "browser_snapshot",
            "browser_click",
            "browser_type",
            "browser_fill_form",
            "browser_take_screenshot",
            "browser_console_messages",
            "browser_network_requests",
            "browser_evaluate",
            "browser_tabs",
            "browser_cookie_list",
            "browser_localstorage_list",
            "browser_verify_text_visible",
            "browser_mouse_click_xy",
        ] {
            assert!(names.contains(&required), "missing playwright/mcp tool: {required}");
        }
        for t in &tools {
            assert_eq!(t.pointer("/inputSchema/type").and_then(Value::as_str), Some("object"));
        }
    }

    #[tokio::test]
    async fn handles_mcp_initialize_ping_and_tools_list_without_booting_vm() {
        let mut st = McpServerState::new(
            WsmConfig::default(),
            "http://127.0.0.1:4444".into(),
            default_mcp_output_dir(),
        );
        let init = st
            .handle_jsonrpc(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            }))
            .await
            .unwrap();
        assert_eq!(init.pointer("/result/serverInfo/name").and_then(Value::as_str), Some(SERVER_NAME));
        assert_eq!(init.pointer("/result/protocolVersion").and_then(Value::as_str), Some("2024-11-05"));

        let list = st
            .handle_jsonrpc(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .await
            .unwrap();
        assert!(list.pointer("/result/tools").and_then(Value::as_array).unwrap().len() >= 44);

        let notif = st
            .handle_jsonrpc(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        assert!(notif.is_none());

        // Any message without an id is a notification and must never be answered.
        let unknown_notif = st
            .handle_jsonrpc(json!({ "jsonrpc": "2.0", "method": "tools/list" }))
            .await;
        assert!(unknown_notif.is_none());

        let unknown_method = st
            .handle_jsonrpc(json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }))
            .await
            .unwrap();
        assert_eq!(unknown_method.pointer("/error/code").and_then(Value::as_i64), Some(-32601));
    }

    #[test]
    fn negotiates_supported_protocol_versions() {
        assert_eq!(negotiate_protocol_version(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate_protocol_version(Some("2099-01-01")), SUPPORTED_PROTOCOL_VERSIONS[0]);
        assert_eq!(negotiate_protocol_version(None), SUPPORTED_PROTOCOL_VERSIONS[0]);
    }

    #[test]
    fn output_paths_are_confined_to_the_output_directory() {
        let dir = std::env::temp_dir().join("wsm-mcp-output-test");
        assert_eq!(resolve_output_path(&dir, "shot.png").unwrap(), dir.join("shot.png"));
        assert_eq!(
            resolve_output_path(&dir, "runs/1/page.pdf").unwrap(),
            dir.join("runs").join("1").join("page.pdf")
        );
        let inside = dir.join("inside.yaml");
        assert_eq!(resolve_output_path(&dir, inside.to_str().unwrap()).unwrap(), inside);

        assert!(resolve_output_path(&dir, "../escape.txt").is_err());
        assert!(resolve_output_path(&dir, "a/../../escape.txt").is_err());
        assert!(resolve_output_path(&dir, "").is_err());
        let outside = std::env::temp_dir().join("elsewhere.txt");
        assert!(resolve_output_path(&dir, outside.to_str().unwrap()).is_err());
        #[cfg(windows)]
        {
            assert!(resolve_output_path(&dir, r"C:\Windows\evil.dll").is_err());
            assert!(resolve_output_path(&dir, r"C:evil.dll").is_err());
            assert!(resolve_output_path(&dir, r"\\server\share\x.txt").is_err());
        }
        #[cfg(not(windows))]
        assert!(resolve_output_path(&dir, "/etc/passwd").is_err());
    }

    #[test]
    fn quotes_guest_shell_arguments() {
        assert_eq!(sh_quote("/tmp/a b"), "'/tmp/a b'");
        assert_eq!(sh_quote("it's; rm -rf ~"), "'it'\\''s; rm -rf ~'");
    }

    #[test]
    fn maps_playwright_keys_to_webdriver_unicode_and_decodes_base64() {
        assert_eq!(key_to_webdriver_code("Enter"), "\u{E007}");
        assert_eq!(key_to_webdriver_code("ArrowLeft"), "\u{E012}");
        assert_eq!(key_to_webdriver_code("Escape"), "\u{E00C}");
        assert_eq!(decode_base64("SGVsbG8gU2FmYXJpIQ==").unwrap(), b"Hello Safari!");
    }
}
