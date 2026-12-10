//! WSL-style interop: macOS runs a host program through `POST /<token>/interop/exec`.
//!
//! Request (JSON): `{"program": "notepad.exe", "args": ["a.txt"], "cwd": "/Volumes/Host/C/src",
//! "stdin_b64": "..."}`. `cwd` is a macOS path under `/Volumes/Host/<root>/...` and is mapped to
//! the host folder of that root; anything else runs in the host user's home folder.
//! Reply (JSON): `{"exit_code": n, "stdout_b64": "...", "stderr_b64": "..."}`.
//!
//! On by default, as in WSL (`[interop] enabled = false` in wsm.toml turns it off): it lets
//! software inside macOS run programs on the host as the host user.

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::{Request, Response, StatusCode};
use serde::Deserialize;

use wsm_integration::path_bridge::BridgeRoot;

use super::{Body, BridgeState, full, status};

/// Largest request body (arguments plus stdin) accepted.
const MAX_REQUEST: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
struct ExecRequest {
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    stdin_b64: Option<String>,
}

/// Map `/Volumes/Host/<root>/rest` to the host folder of `<root>`. `..` is refused.
pub(super) fn host_cwd(roots: &[BridgeRoot], guest: &str) -> Option<PathBuf> {
    let rest = guest.strip_prefix(wsm_integration::path_bridge::GUEST_HOST_MOUNT)?;
    let mut parts = rest.split('/').filter(|p| !p.is_empty());
    let root_name = parts.next()?;
    let root = roots
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(root_name))?;
    let mut path = root.host_path.clone();
    for p in parts {
        if p == "." {
            continue;
        }
        if p == ".." || p.contains('\\') || p.contains(':') {
            return None;
        }
        path.push(p);
    }
    path.is_dir().then_some(path)
}

fn home_dir() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

pub(super) async fn exec(state: &BridgeState, req: Request<Incoming>) -> Response<Body> {
    let body = match http_body_util::Limited::new(req.into_body(), MAX_REQUEST)
        .collect()
        .await
    {
        Ok(b) => b.to_bytes(),
        Err(_) => return status(StatusCode::PAYLOAD_TOO_LARGE),
    };
    let Ok(r) = serde_json::from_slice::<ExecRequest>(&body) else {
        return status(StatusCode::BAD_REQUEST);
    };
    if r.program.is_empty() || r.program.contains('\0') {
        return status(StatusCode::BAD_REQUEST);
    }
    let stdin = match r.stdin_b64.as_deref().map(|s| B64.decode(s)) {
        Some(Ok(b)) => Some(b),
        Some(Err(_)) => return status(StatusCode::BAD_REQUEST),
        None => None,
    };
    let cwd = r
        .cwd
        .as_deref()
        .and_then(|c| host_cwd(&state.roots.snapshot(), c))
        .unwrap_or_else(home_dir);

    let mut cmd = tokio::process::Command::new(&r.program);
    cmd.args(&r.args)
        .current_dir(&cwd)
        .stdin(if stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    tracing::info!(program = %r.program, cwd = %cwd.display(), "interop: macOS runs a host program");
    let reply = match cmd.spawn() {
        Ok(mut child) => {
            if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
                tokio::spawn(async move {
                    use tokio::io::AsyncWriteExt as _;
                    let _ = pipe.write_all(&data).await;
                });
            }
            match child.wait_with_output().await {
                Ok(out) => serde_json::json!({
                    "exit_code": out.status.code().unwrap_or(1),
                    "stdout_b64": B64.encode(&out.stdout),
                    "stderr_b64": B64.encode(&out.stderr),
                }),
                Err(e) => serde_json::json!({
                    "exit_code": 1,
                    "stdout_b64": "",
                    "stderr_b64": B64.encode(format!("wsm interop: {e}\n")),
                }),
            }
        }
        Err(e) => serde_json::json!({
            "exit_code": if e.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 },
            "stdout_b64": "",
            "stderr_b64": B64.encode(format!("{}: {e}\n", r.program)),
        }),
    };
    let mut resp = Response::new(full(reply.to_string()));
    resp.headers_mut()
        .insert(CONTENT_TYPE, "application/json".parse().expect("static"));
    resp
}

