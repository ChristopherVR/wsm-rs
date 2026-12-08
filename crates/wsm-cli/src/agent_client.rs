//! Lightweight TCP JSON-line client for talking to `orchard-agent` inside macOS
//! over QEMU user-mode port forwarding (`127.0.0.1:47901` -> guest `47901`).

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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

#[derive(Debug, Clone, Deserialize)]
pub struct HidTileMove {
    #[allow(dead_code)]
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

#[derive(Debug, Clone)]
pub struct AgentClient {
    addr: String,
}

impl AgentClient {
    pub fn new(addr: impl Into<String>) -> Self {
        Self { addr: addr.into() }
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

        let mut line = serde_json::to_string(&payload)?;
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut resp = String::new();
        reader.read_line(&mut resp)?;
        if resp.trim().is_empty() {
            bail!("empty response from orchard-agent");
        }
        let val: Value = serde_json::from_str(resp.trim())?;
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
        let v = self.request(json!({ "cmd": "list_all_windows" }))?;
        if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
            return self.list_windows();
        }
        let list = v
            .get("windows")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![]));
        Ok(serde_json::from_value(list)?)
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

    pub fn setup_host_integration(&self) -> Result<Value> {
        self.request(json!({ "cmd": "setup_host" }))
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

    pub fn exec_command(&self, command: &str, args: &[String]) -> Result<(i32, String, String)> {
        let v = self.request_with_timeout(
            json!({
                "cmd": "exec",
                "command": command,
                "args": args,
            }),
            Duration::from_secs(30),
        )?;
        let code = v.get("exit_code").and_then(|c| c.as_i64()).unwrap_or(1) as i32;
        let stdout = v
            .get("stdout")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        let stderr = v
            .get("stderr")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        Ok((code, stdout, stderr))
    }

    /// Fetch the real macOS app icon (64x64 32-bit BGRA) from `orchard-agent`, with local disk caching.
    pub fn get_app_icon_bgra(&self, app: &str, size: u32) -> Option<(u32, Vec<u8>)> {
        let safe: String = app
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let cache_dir = wsm_core::default_data_dir().join("icons");
        let _ = std::fs::create_dir_all(&cache_dir);
        let cache_bin = cache_dir.join(format!("{}_{size}.bgra", safe.to_ascii_lowercase()));
        let expected_len = (size as usize) * (size as usize) * 4;
        if let Ok(bytes) = std::fs::read(&cache_bin)
            && bytes.len() == expected_len
        {
            return Some((size, bytes));
        }

        let v = self
            .request(json!({ "cmd": "app_icon", "app": app, "size": size }))
            .ok()?;
        let b64 = v.get("bgra_b64")?.as_str()?;
        let raw = decode_base64(b64)?;
        if raw.len() != expected_len {
            return None;
        }
        let _ = std::fs::write(&cache_bin, &raw);
        Some((size, raw))
    }
}

/// Write a top-down 32-bit BGRA icon buffer as a standard Windows `.ico` file.
pub fn write_bgra_as_ico(size: u32, bgra: &[u8], out_path: &std::path::Path) -> Result<()> {
    let w = size as usize;
    let h = size as usize;
    if bgra.len() != w * h * 4 {
        bail!("invalid BGRA buffer length for {size}x{size} icon");
    }
    let and_row_bytes = ((w + 31) / 32) * 4;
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

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out_path, ico)?;
    Ok(())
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
