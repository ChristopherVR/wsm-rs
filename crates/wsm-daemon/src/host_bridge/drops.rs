//! Drops server: two-way drag and drop staging plus host port discovery.

use hyper::body::Incoming;
use hyper::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use hyper::{Method, Request, Response, StatusCode};

use super::{Body, BridgeState, decode_segment, file_body, full, ports, status};

pub(super) async fn handle(
    state: &BridgeState,
    req: Request<Incoming>,
    rest: &str,
) -> Response<Body> {
    let method = req.method().clone();
    if rest == "host-ports" {
        if method != Method::GET && method != Method::HEAD {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        // `?known=80,443&wait=25`: answer when the ports differ from the ones macOS already has,
        // or after `wait` seconds. The agent then needs one request per change, not one every
        // 1.5 s, each of which starts a `curl` in macOS.
        let (wait, known) = ports::parse_wait(req.uri().query().unwrap_or_default());
        let deadline = tokio::time::Instant::now() + wait;
        let ports = loop {
            let excluded = state.excluded_ports.clone();
            let ports = tokio::task::spawn_blocking(move || ports::listening_host_ports(&excluded))
                .await
                .unwrap_or_default();
            if known.as_ref() != Some(&ports) || tokio::time::Instant::now() >= deadline {
                break ports;
            }
            tokio::time::sleep(ports::WAIT_CHECK).await;
        };
        let body = serde_json::json!({ "ports": ports }).to_string();
        let mut r = Response::new(full(body));
        r.headers_mut()
            .insert(CONTENT_TYPE, "application/json".parse().expect("static"));
        r.headers_mut()
            .insert(CACHE_CONTROL, "no-store".parse().expect("static"));
        return r;
    }

    if rest == "interop/sign-in" {
        if method != Method::POST {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        if !state.interop || req.headers().contains_key(hyper::header::ORIGIN) {
            return status(StatusCode::FORBIDDEN);
        }
        let Some(daemon) = state.sign_in.as_ref().and_then(std::sync::Weak::upgrade) else {
            return status(StatusCode::FORBIDDEN);
        };
        let body = match super::read_body_capped(req.into_body(), 8192).await {
            Ok(body) => body,
            Err(code) => return status(code),
        };
        let Some(link) = std::str::from_utf8(&body).ok()
            .and_then(wsm_integration::sign_in_browser::SignInLink::parse) else {
            return status(StatusCode::BAD_REQUEST);
        };
        return if daemon.prepare_sign_in(link.port, false).await
            && tokio::task::spawn_blocking(move || link.open()).await.unwrap_or(false)
        {
            status(StatusCode::NO_CONTENT)
        } else {
            status(StatusCode::FORBIDDEN)
        };
    }

    if rest == "interop/exec" {
        if method != Method::POST {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        if !state.interop {
            return status(StatusCode::FORBIDDEN);
        }
        return super::interop::exec(state, req).await;
    }

    if let Some(op) = rest.strip_prefix("airdrop/") {
        return super::airdrop::handle(state, req, op).await;
    }

    if let Some(raw) = rest.strip_prefix("to-macos/") {
        if method != Method::GET && method != Method::HEAD {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        let Some(name) = single_name(raw) else {
            return status(StatusCode::NOT_FOUND);
        };
        let path = state.drops_dir.join("to-macos").join(name);
        let Ok(file) = tokio::fs::File::open(&path).await else {
            return status(StatusCode::NOT_FOUND);
        };
        let len = match file.metadata().await {
            Ok(m) if m.is_file() => m.len(),
            _ => return status(StatusCode::NOT_FOUND),
        };
        let body = if method == Method::HEAD {
            super::empty()
        } else {
            file_body(file, len)
        };
        let mut r = Response::new(body);
        r.headers_mut().insert(CONTENT_LENGTH, len.into());
        r.headers_mut().insert(
            CONTENT_TYPE,
            "application/octet-stream".parse().expect("static"),
        );
        return r;
    }

    if let Some(raw) = rest.strip_prefix("from-macos/") {
        if method != Method::PUT {
            return status(StatusCode::METHOD_NOT_ALLOWED);
        }
        let Some(name) = single_name(raw) else {
            return status(StatusCode::BAD_REQUEST);
        };
        let dir = state.drops_dir.join("from-macos");
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            tracing::warn!("host bridge: creating {}: {e}", dir.display());
            return status(StatusCode::INTERNAL_SERVER_ERROR);
        }
        let path = dir.join(name);
        // A failed upload leaves no partial file and keeps an earlier drop of the same name.
        return match super::safe_fs::write_body_atomic(req.into_body(), &path).await {
            Ok(_) => Response::new(full(format!("{}\n", path.display()))),
            Err(e) => {
                tracing::warn!("host bridge: drop from macOS {}: {e}", path.display());
                status(StatusCode::INTERNAL_SERVER_ERROR)
            }
        };
    }

    status(StatusCode::NOT_FOUND)
}

/// A single file name (no directories) from a raw, percent-encoded path tail.
fn single_name(raw: &str) -> Option<String> {
    if raw.contains('/') {
        return None;
    }
    decode_segment(raw)
}
