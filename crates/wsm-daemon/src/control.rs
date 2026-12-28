use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use wsm_compositor::WindowSummary;
use wsm_core::TelemetrySnapshot;
use wsm_gpu::VgpuStats;
use wsm_hypervisor::VmStatusReport;
use wsm_hypervisor::usb::UsbDeviceStatus;
use wsm_proto::MacAppInfo;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonRequest {
    Status,
    /// Check support or prepare the return port for a freshly copied sign-in.
    /// The viewer keeps the URL out of the control protocol.
    SignInBrowser {
        copied_port: Option<u16>,
    },
    StartVm {
        #[serde(default)]
        gui: bool,
    },
    StopVm {
        force: bool,
        /// The client knows [`DaemonResponse::CutOff`]. An older one gets that text as an `Ok`.
        #[serde(default)]
        reads_cut_off: bool,
    },
    /// Stop the VM gracefully, then exit the daemon (WSL's `--shutdown`). The next `wsm`
    /// command starts a fresh daemon, which reads `wsm.toml` again.
    Shutdown,
    PauseVm,
    ResumeVm,
    ListApps,
    ListWindows,
    LaunchApp {
        target: String,
        args: Vec<String>,
    },
    InstallPackage {
        host_path: String,
    },
    ExecCommand {
        command: String,
        args: Vec<String>,
    },
    Telemetry,
    VgpuStats,
    /// Lightweight keepalive sent by active viewer windows so idle auto-pause never freezes
    /// an open macOS application or modal dialog mid-session.
    Heartbeat,
    /// Host USB devices QEMU can see, and which are attached to macOS.
    UsbList,
    /// Attach a host USB device (`vid:pid`) to the running VM now.
    UsbAttach {
        id: String,
    },
    /// Detach a host USB device (`vid:pid`) from the running VM and keep it on the host until
    /// it is unplugged.
    UsbDetach {
        id: String,
    },
    /// What the AirDrop bridge is doing.
    AirDropStatus,
    /// AirDrop devices in range (`owly browse` for `seconds`).
    AirDropDevices {
        #[serde(default = "default_browse_seconds")]
        seconds: u64,
    },
    /// Send host files with AirDrop to `to` (a name or ID; the first device found if `None`).
    AirDropSend {
        paths: Vec<String>,
        #[serde(default)]
        to: Option<String>,
    },
    /// `owly doctor`: what the Wi-Fi card can do for AirDrop.
    AirDropDoctor,
    /// Start (`enable`) or stop the host-desktop server macOS Screen Sharing connects to.
    HostDesktop {
        enable: bool,
        /// Share every display instead of the main one.
        #[serde(default)]
        all_displays: bool,
    },
}

fn default_browse_seconds() -> u64 {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DaemonResponse {
    Ok {
        message: String,
    },
    Error {
        message: String,
    },
    Status(VmStatusReport),
    SignInBrowser { ready: bool },
    Apps(Vec<MacAppInfo>),
    Windows(Vec<WindowSummary>),
    Launched {
        pid: Option<u32>,
        message: String,
    },
    ExecOutput {
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    Telemetry(TelemetrySnapshot),
    Vgpu(VgpuStats),
    Usb {
        devices: Vec<UsbDeviceStatus>,
        /// Setup steps still missing on this host (UsbDk, usbipd bind, ...).
        notes: Vec<String>,
    },
    /// The host-desktop server is listening on loopback `port`.
    HostDesktop {
        port: u16,
        password: String,
    },
    /// The VM is stopped, but macOS did not shut down: its power was cut.
    CutOff {
        message: String,
    },
}

/// Send a single control request to a running `wsmd` daemon over its control address,
/// authenticated with this user's control token (see [`control_token_path`]).
pub async fn send_daemon_request(addr: &str, req: &DaemonRequest) -> Result<DaemonResponse> {
    let line = request_line(req)?;
    let resp = exchange(addr, &line).await?;
    // A wsmd from before control-plane authentication cannot parse the envelope. It has no
    // authentication to protect, so talk to it the old way (lets `wsm --shutdown` stop it).
    if let DaemonResponse::Error { message } = &resp
        && message.starts_with(LEGACY_PARSE_ERROR)
    {
        let mut legacy = serde_json::to_string(req)?;
        legacy.push('\n');
        return exchange(addr, &legacy).await;
    }
    Ok(resp)
}

/// Error prefix older daemons answered unparseable requests with.
const LEGACY_PARSE_ERROR: &str = "invalid request JSON";

async fn exchange(addr: &str, line: &str) -> Result<DaemonResponse> {
    let stream = TcpStream::connect(addr).await?;
    let _ = stream.set_nodelay(true);
    let (read_half, mut write_half) = tokio::io::split(stream);
    write_half.write_all(line.as_bytes()).await?;
    write_half.flush().await?;

    let mut reader = BufReader::new(read_half);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).await?;
    let resp: DaemonResponse = serde_json::from_str(&resp_line)?;
    Ok(resp)
}

// ---------------------------------------------------------------------------------------------
// Control-plane authentication
//
// The control port is loopback TCP, so any local process (of any user) can connect. Every
// request therefore carries an HMAC-SHA256 over the request, keyed with a per-user secret in
// the data dir (readable only by that user). The secret itself never goes over the socket, so
// a process that grabs the port before wsmd starts learns nothing it can reuse, and each
// (timestamp, nonce) pair is accepted once.

/// How far a request's timestamp may be from the daemon's clock, in seconds.
pub const CONTROL_MAX_SKEW_SECS: u64 = 120;

/// Signed control request, sent as one JSON line.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlEnvelope {
    /// Envelope version (1).
    pub v: u32,
    /// Seconds since the Unix epoch when the client built the request.
    pub ts: u64,
    /// Random hex string, unique per request.
    pub nonce: String,
    /// The [`DaemonRequest`] as a JSON string (signed byte for byte).
    pub request: String,
    /// Lowercase hex HMAC-SHA256 of `"{v}\n{ts}\n{nonce}\n{request}"` keyed with the token.
    pub mac: String,
}

/// File holding the control-plane secret (created on first use, readable only by this user).
pub fn control_token_path() -> PathBuf {
    wsm_core::default_data_dir().join("control-token")
}

/// Read this user's control token, creating it if needed.
pub fn load_or_create_control_token() -> Result<String> {
    load_or_create_token_at(&control_token_path())
}

/// Read the token at `path`, or create it so only the current user can read it. Safe against
/// the CLI and the daemon creating it at the same time: exactly one creator wins.
pub fn load_or_create_token_at(path: &Path) -> Result<String> {
    for _ in 0..50 {
        match std::fs::read_to_string(path) {
            Ok(t) if is_valid_token(t.trim()) => {
                restrict_permissions(path);
                return Ok(t.trim().to_string());
            }
            Ok(_) => {
                // Empty or partial: another process is still writing it.
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("cannot read {}", path.display()));
            }
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let token = wsm_integration::random_token_hex(32)?;
        match create_new_private(path, token.as_bytes()) {
            Ok(()) => return Ok(token),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", path.display())),
        }
    }
    // A file that stays empty or corrupt: replace it.
    let token = wsm_integration::random_token_hex(32)?;
    wsm_integration::write_private_file(path, token.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(token)
}

fn is_valid_token(t: &str) -> bool {
    t.len() >= 32 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn create_new_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

/// Keep the token file private even if it was created by hand or copied with loose bits.
fn restrict_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = std::fs::metadata(path)
            && m.permissions().mode() & 0o077 != 0
        {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// HMAC-SHA256 (RFC 2104) as lowercase hex.
fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner);
    outer.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn envelope_mac(token: &str, v: u32, ts: u64, nonce: &str, request: &str) -> String {
    hmac_sha256_hex(
        token.as_bytes(),
        format!("{v}\n{ts}\n{nonce}\n{request}").as_bytes(),
    )
}

/// Build the signed JSON line (with trailing newline) for `req` using `token`.
pub fn signed_request_line(token: &str, req: &DaemonRequest) -> Result<String> {
    let request = serde_json::to_string(req)?;
    let nonce = wsm_integration::random_token_hex(16)?;
    let ts = now_secs();
    let env = ControlEnvelope {
        v: 1,
        ts,
        mac: envelope_mac(token, 1, ts, &nonce, &request),
        nonce,
        request,
    };
    let mut line = serde_json::to_string(&env)?;
    line.push('\n');
    Ok(line)
}

/// Signed JSON line for `req` with this user's control token. For synchronous callers
/// (heartbeat threads) that write to the control port themselves.
pub fn request_line(req: &DaemonRequest) -> Result<String> {
    signed_request_line(&load_or_create_control_token()?, req)
}

/// Server-side verifier: checks signatures, timestamps, and rejects replayed nonces.
pub struct ControlAuth {
    token: String,
    seen: parking_lot::Mutex<HashMap<String, u64>>,
}

impl ControlAuth {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            seen: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    /// Decide what to do with one request line: the request to run, or why it was refused.
    pub fn check_line(&self, line: &str) -> Result<DaemonRequest, Rejection> {
        self.check_line_at(line, now_secs())
    }

    fn check_line_at(&self, line: &str, now: u64) -> Result<DaemonRequest, Rejection> {
        let trimmed = line.trim_start();
        // A browser (or anything else speaking HTTP) is never a control client. Answering it
        // with nothing keeps cross-protocol requests from web pages from doing anything.
        if looks_like_http(trimmed) {
            return Err(Rejection::Http);
        }
        let unauthorized = |why: &str| {
            Err(Rejection::Reply(format!(
                    "unauthorized: {why}. The control token is {}; use the same user account as wsmd, \
                     or run `wsm --shutdown` and try again if wsm was just updated.",
                control_token_path().display()
            )))
        };
        let Ok(env) = serde_json::from_str::<ControlEnvelope>(trimmed) else {
            return unauthorized("request is not signed");
        };
        if env.v != 1 {
            return unauthorized("unsupported request version");
        }
        if env.ts.abs_diff(now) > CONTROL_MAX_SKEW_SECS {
            return unauthorized("request timestamp is out of range");
        }
        if env.nonce.len() < 16 || env.nonce.len() > 64 {
            return unauthorized("bad nonce");
        }
        let expected = envelope_mac(&self.token, env.v, env.ts, &env.nonce, &env.request);
        if !constant_time_eq(expected.as_bytes(), env.mac.as_bytes()) {
            return unauthorized("bad signature");
        }
        {
            let mut seen = self.seen.lock();
            seen.retain(|_, ts| ts.abs_diff(now) <= CONTROL_MAX_SKEW_SECS);
            if seen.insert(env.nonce.clone(), env.ts).is_some() {
                return unauthorized("replayed request");
            }
        }
        serde_json::from_str::<DaemonRequest>(&env.request)
            .map_err(|e| Rejection::Reply(format!("malformed control request: {e}")))
    }
}

/// Why [`ControlAuth::check_line`] refused a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// Looks like HTTP (a browser): close the connection without answering.
    Http,
    /// Answer with this error message.
    Reply(String),
}

/// Whether `line` is the start of an HTTP request (`GET / HTTP/1.1`, `POST ...`).
pub fn looks_like_http(line: &str) -> bool {
    let first = line.lines().next().unwrap_or("");
    let method = first.split(' ').next().unwrap_or("");
    (!method.is_empty() && method.bytes().all(|b| b.is_ascii_uppercase()) && first.contains(" HTTP/"))
        || first.starts_with("PRI * HTTP/2")
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn hmac_matches_rfc4231_case_2() {
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn signed_requests_are_accepted_once() {
        let auth = ControlAuth::new(TOKEN);
        let line = signed_request_line(TOKEN, &DaemonRequest::StopVm { force: true, reads_cut_off: true }).unwrap();
        match auth.check_line(&line) {
            Ok(DaemonRequest::StopVm { force: true, .. }) => {}
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(auth.check_line(&line), Err(Rejection::Reply(_))));
    }

    #[test]
    fn wrong_token_missing_signature_and_tampering_are_rejected() {
        let auth = ControlAuth::new(TOKEN);
        let other = "ff".repeat(32);
        let line = signed_request_line(&other, &DaemonRequest::Status).unwrap();
        assert!(auth.check_line(&line).is_err());
        // The pre-authentication wire format: a bare request.
        assert!(auth.check_line("\"Status\"\n").is_err());
        assert!(auth.check_line("{\"ExecCommand\":{\"command\":\"id\",\"args\":[]}}\n").is_err());
        // Signed Status turned into Shutdown.
        let line = signed_request_line(TOKEN, &DaemonRequest::Status).unwrap();
        let tampered = line.replace("\\\"Status\\\"", "\\\"Shutdown\\\"");
        assert_ne!(line, tampered);
        assert!(auth.check_line(&tampered).is_err());
    }

    #[test]
    fn stale_requests_are_rejected() {
        let auth = ControlAuth::new(TOKEN);
        let line = signed_request_line(TOKEN, &DaemonRequest::Status).unwrap();
        let later = now_secs() + CONTROL_MAX_SKEW_SECS + 5;
        assert!(auth.check_line_at(&line, later).is_err());
    }

    #[test]
    fn http_requests_get_no_answer() {
        let auth = ControlAuth::new(TOKEN);
        for l in [
            "POST / HTTP/1.1\r\n",
            "GET /status HTTP/1.0\r\n",
            "OPTIONS * HTTP/1.1\r\n",
            "PRI * HTTP/2.0\r\n",
        ] {
            assert!(looks_like_http(l), "{l}");
            assert_eq!(auth.check_line(l).unwrap_err(), Rejection::Http, "{l}");
        }
        assert!(!looks_like_http("\"Status\""));
        assert!(!looks_like_http("{\"v\":1}"));
    }

    #[test]
    fn token_file_is_created_once_and_reused() {
        let dir = std::env::temp_dir().join(format!("wsm-ctl-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("control-token");
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let p = path.clone();
                std::thread::spawn(move || load_or_create_token_at(&p).unwrap())
            })
            .collect();
        let tokens: Vec<String> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(tokens.iter().all(|t| t == &tokens[0]));
        assert_eq!(tokens[0].len(), 64);
        assert_eq!(load_or_create_token_at(&path).unwrap(), tokens[0]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
