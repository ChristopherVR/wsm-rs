//! Interactive inline PTY shell client for `wsm run Terminal` / `wsm shell` / `wsm terminal`.
//! Replaces the current Windows PowerShell / Windows Terminal view directly with a live
//! macOS `zsh` PTY session (just like `wsl`), without spawning a separate macOS GUI window.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::json;

/// Track rapid double-Ctrl+C (`0x03` pressed twice within 600ms) so single Ctrl+C still sends
/// SIGINT to cancel commands inside macOS zsh, while pressing Ctrl+C twice cleanly exits `wsm shell`.
struct CtrlCExitTracker {
    last_ctrl_c: Option<Instant>,
    window: Duration,
}

impl CtrlCExitTracker {
    fn new(window: Duration) -> Self {
        Self {
            last_ctrl_c: None,
            window,
        }
    }

    /// Inspect an incoming raw input chunk. Returns `true` when two `0x03` presses occur
    /// within `self.window` (either in the same chunk or across consecutive reads).
    fn observe(&mut self, bytes: &[u8], now: Instant) -> bool {
        for &b in bytes {
            if b == 0x03 {
                if let Some(prev) = self.last_ctrl_c {
                    if now.duration_since(prev) <= self.window {
                        self.last_ctrl_c = None;
                        return true;
                    }
                }
                self.last_ctrl_c = Some(now);
            } else {
                self.last_ctrl_c = None;
            }
        }
        false
    }
}

/// Attach the current terminal directly to an interactive macOS `zsh` PTY over `orchard-agent`.
pub fn run_inline_macos_shell(agent_addr: &str) -> Result<()> {
    let sock: SocketAddr = agent_addr
        .parse()
        .with_context(|| format!("invalid guest agent address '{agent_addr}'"))?;
    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(3))
        .with_context(|| format!("could not connect to orchard-agent at {agent_addr}"))?;
    let _ = stream.set_nodelay(true);

    let (cols, rows) = get_terminal_size();
    let _guard = RawConsoleGuard::enter();

    let header = format!("{}\n", json!({ "cmd": "shell", "cols": cols, "rows": rows }));
    stream.write_all(header.as_bytes())?;
    stream.flush()?;

    let mut reader_stream = stream.try_clone()?;
    let writer_handle = std::thread::spawn(move || {
        // Brief pause so macOS zsh PTY initializes before piped commands arrive
        std::thread::sleep(Duration::from_millis(120));
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 1024];
        let mut ctrl_c = CtrlCExitTracker::new(Duration::from_millis(600));
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 {
                break;
            }
            if ctrl_c.observe(&buf[..n], Instant::now()) {
                // Double Ctrl+C: cleanly close session and return to host shell
                let _ = stream.write_all(b"\x03\x04");
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Both);
                break;
            }
            if stream.write_all(&buf[..n]).is_err() {
                break;
            }
            let _ = stream.flush();
        }
    });

    let mut stdout = std::io::stdout().lock();
    let mut buf = [0u8; 8192];
    while let Ok(n) = reader_stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        let _ = stdout.write_all(&buf[..n]);
        let _ = stdout.flush();
    }

    drop(writer_handle);
    Ok(())
}

#[cfg(target_os = "windows")]
fn get_terminal_size() -> (u16, u16) {
    use windows::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    unsafe {
        if let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) {
            let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
            if GetConsoleScreenBufferInfo(h, &mut info).is_ok() {
                let cols = (info.srWindow.Right - info.srWindow.Left + 1).max(40) as u16;
                let rows = (info.srWindow.Bottom - info.srWindow.Top + 1).max(12) as u16;
                return (cols, rows);
            }
        }
    }
    (120, 30)
}

#[cfg(not(target_os = "windows"))]
fn get_terminal_size() -> (u16, u16) {
    (120, 30)
}

#[cfg(target_os = "windows")]
struct RawConsoleGuard {
    in_handle: windows::Win32::Foundation::HANDLE,
    out_handle: windows::Win32::Foundation::HANDLE,
    orig_in_mode: windows::Win32::System::Console::CONSOLE_MODE,
    orig_out_mode: windows::Win32::System::Console::CONSOLE_MODE,
    active: bool,
}

#[cfg(target_os = "windows")]
impl RawConsoleGuard {
    fn enter() -> Self {
        use windows::Win32::System::Console::{
            CONSOLE_MODE, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
            ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
            ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE,
            STD_OUTPUT_HANDLE, SetConsoleMode,
        };
        unsafe {
            let Ok(in_h) = GetStdHandle(STD_INPUT_HANDLE) else {
                return Self::inactive();
            };
            let Ok(out_h) = GetStdHandle(STD_OUTPUT_HANDLE) else {
                return Self::inactive();
            };
            let mut orig_in = CONSOLE_MODE(0);
            let mut orig_out = CONSOLE_MODE(0);
            if GetConsoleMode(in_h, &mut orig_in).is_err()
                || GetConsoleMode(out_h, &mut orig_out).is_err()
            {
                return Self::inactive();
            }

            // Raw VT100 input (disable line buffering, local echo, and local Ctrl+C)
            let raw_in = CONSOLE_MODE(
                (orig_in.0 & !(ENABLE_LINE_INPUT.0 | ENABLE_ECHO_INPUT.0 | ENABLE_PROCESSED_INPUT.0))
                    | ENABLE_VIRTUAL_TERMINAL_INPUT.0,
            );
            let vt_out = CONSOLE_MODE(
                orig_out.0 | ENABLE_PROCESSED_OUTPUT.0 | ENABLE_VIRTUAL_TERMINAL_PROCESSING.0,
            );
            let _ = SetConsoleMode(in_h, raw_in);
            let _ = SetConsoleMode(out_h, vt_out);

            Self {
                in_handle: in_h,
                out_handle: out_h,
                orig_in_mode: orig_in,
                orig_out_mode: orig_out,
                active: true,
            }
        }
    }

    fn inactive() -> Self {
        Self {
            in_handle: windows::Win32::Foundation::HANDLE::default(),
            out_handle: windows::Win32::Foundation::HANDLE::default(),
            orig_in_mode: windows::Win32::System::Console::CONSOLE_MODE(0),
            orig_out_mode: windows::Win32::System::Console::CONSOLE_MODE(0),
            active: false,
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for RawConsoleGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                let _ = windows::Win32::System::Console::SetConsoleMode(
                    self.in_handle,
                    self.orig_in_mode,
                );
                let _ = windows::Win32::System::Console::SetConsoleMode(
                    self.out_handle,
                    self.orig_out_mode,
                );
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
struct RawConsoleGuard;

#[cfg(not(target_os = "windows"))]
impl RawConsoleGuard {
    fn enter() -> Self {
        Self
    }
}

#[cfg(test)]
mod tests {
    use super::CtrlCExitTracker;
    use std::time::{Duration, Instant};

    #[test]
    fn single_ctrl_c_forwards_while_rapid_double_ctrl_c_exits() {
        let mut t = CtrlCExitTracker::new(Duration::from_millis(600));
        let t0 = Instant::now();
        assert!(!t.observe(b"\x03", t0));
        assert!(t.observe(b"\x03", t0 + Duration::from_millis(250)));

        // Spaced apart or separated by other input resets the double-press window
        assert!(!t.observe(b"\x03", t0 + Duration::from_millis(1000)));
        assert!(!t.observe(b"ls\r", t0 + Duration::from_millis(1100)));
        assert!(!t.observe(b"\x03", t0 + Duration::from_millis(1200)));
        assert!(!t.observe(b"\x03", t0 + Duration::from_millis(2000)));
    }
}
