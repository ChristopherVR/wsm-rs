//! AirDrop for macOS (`orchard-airdrop`): `GET /<token>/airdrop/devices` lists devices in
//! range, `POST /<token>/airdrop/send` sends files macOS uploaded to `from-macos/` first.
//!
//! Send request (JSON): `{"files": ["<16 hex>-<name>", ...], "to": "Ann's iPhone"}`. Each
//! entry is a file under `from-macos/` named with a random 16-hex-digit prefix and a dash,
//! which is dropped again so the receiver sees the original name.
//! Reply (JSON): `{"ok": true|false, "message": "..."}`.

use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::{Method, Request, Response, StatusCode};
use serde::Deserialize;

use super::{Body, BridgeState, full, status, valid_segment};

/// Largest send request body (a list of names).
const MAX_REQUEST: usize = 64 * 1024;

#[derive(Deserialize)]
struct SendRequest {
    files: Vec<String>,
    #[serde(default)]
    to: Option<String>,
}

fn json(v: serde_json::Value) -> Response<Body> {
    let mut r = Response::new(full(v.to_string()));
    r.headers_mut()
        .insert(CONTENT_TYPE, "application/json".parse().expect("static"));
    r
}

/// The name the receiver should see: the staged name without its `<16 hex>-` prefix.
pub(super) fn original_name(staged: &str) -> Option<&str> {
    let (prefix, rest) = staged.split_at_checked(17)?;
    let ok = prefix.len() == 17
        && prefix.ends_with('-')
        && prefix[..16].bytes().all(|b| b.is_ascii_hexdigit());
    (ok && valid_segment(rest)).then_some(rest)
}

pub(super) async fn handle(state: &BridgeState, req: Request<Incoming>, op: &str) -> Response<Body> {
    let Some(cfg) = state.airdrop.clone() else {
        return status(StatusCode::FORBIDDEN);
    };
    match (req.method().clone(), op) {
        (Method::GET, "devices") => match crate::airdrop::browse(&cfg, 8).await {
            Ok(list) => json(serde_json::to_value(list).unwrap_or_default()),
            Err(e) => {
                let mut r = Response::new(full(format!("{e:#}")));
                *r.status_mut() = StatusCode::BAD_GATEWAY;
                r
            }
        },
        (Method::POST, "send") => {
            let body = match http_body_util::Limited::new(req.into_body(), MAX_REQUEST)
                .collect()
                .await
            {
                Ok(b) => b.to_bytes(),
                Err(_) => return status(StatusCode::PAYLOAD_TOO_LARGE),
            };
            let Ok(r) = serde_json::from_slice::<SendRequest>(&body) else {
                return status(StatusCode::BAD_REQUEST);
            };
            if r.files.is_empty() || r.files.len() > 1000 {
                return status(StatusCode::BAD_REQUEST);
            }
            // Move each upload into its own folder under its original name, so Owly sends that
            // name; the folder is removed afterwards whatever happens.
            let from = state.drops_dir.join("from-macos");
            let out_dir = state
                .drops_dir
                .join("airdrop-out")
                .join(wsm_integration::random_token_hex(8).unwrap_or_else(|_| "send".into()));
            let mut paths = Vec::new();
            let mut problem = None;
            for (i, staged) in r.files.iter().enumerate() {
                let (Some(name), true) = (original_name(staged), valid_segment(staged)) else {
                    problem = Some(StatusCode::BAD_REQUEST);
                    break;
                };
                let dir = out_dir.join(i.to_string());
                let dst = dir.join(name);
                if tokio::fs::create_dir_all(&dir).await.is_err()
                    || tokio::fs::rename(from.join(staged), &dst).await.is_err()
                {
                    problem = Some(StatusCode::NOT_FOUND);
                    break;
                }
                paths.push(dst);
            }
            let reply = match problem {
                Some(code) => status(code),
                None => match crate::airdrop::send(&cfg, &paths, r.to.as_deref()).await {
                    Ok(message) => json(serde_json::json!({ "ok": true, "message": message })),
                    Err(e) => json(serde_json::json!({ "ok": false, "message": format!("{e:#}") })),
                },
            };
            let _ = tokio::fs::remove_dir_all(&out_dir).await;
            reply
        }
        (_, "devices" | "send") => status(StatusCode::METHOD_NOT_ALLOWED),
        _ => status(StatusCode::NOT_FOUND),
    }
}

#[cfg(test)]
mod tests {
    use super::original_name;

    #[test]
    fn staged_names_keep_the_original() {
        assert_eq!(original_name("0123456789abcdef-photo 1.jpg"), Some("photo 1.jpg"));
        assert_eq!(original_name("0123456789abcdef-"), None);
        assert_eq!(original_name("0123456789abcdeg-x"), None);
        assert_eq!(original_name("0123456789abcdef-.."), None);
        assert_eq!(original_name("short-x"), None);
        assert_eq!(original_name("0123456789abcdefXx"), None);
    }
}
