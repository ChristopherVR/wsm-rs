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
                if let Some(prev) = self.last_ctrl_c
                    && now.duration_since(prev) <= self.window {
                        self.last_ctrl_c = None;
                        return true;
                    }
                self.last_ctrl_c = Some(now);
            } else {
                self.last_ctrl_c = None;
            }
        }
        false
    }
}

/// In-band resize message understood by orchard-agent 2.0+ (`ESC ] 7714 ; cols ; rows BEL`):
/// the agent strips it from the input and applies it to the guest PTY, which delivers
/// SIGWINCH to the running program.
fn resize_message(cols: u16, rows: u16) -> Vec<u8> {
    format!("\x1b]7714;{cols};{rows}\x07").into_bytes()
}

/// Windows (and other hosts): the console has no resize signal we can wait on without
/// consuming input, so poll its size a few times a second.
#[cfg(not(target_os = "linux"))]
fn spawn_resize_poller(mut stream: TcpStream, initial: (u16, u16)) {
    std::thread::spawn(move || {
        let mut last = initial;
        loop {
            std::thread::sleep(Duration::from_millis(400));
            let size = get_terminal_size();
            if size != last {
                if stream.write_all(&resize_message(size.0, size.1)).is_err() {
                    break;
                }
                last = size;
            }
        }
    });
}

/// Quote `s` for a POSIX shell (single quotes, embedded quotes escaped).
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Attach the current terminal directly to an interactive macOS `zsh` PTY over `orchard-agent`.
/// When `cwd` is set the shell starts in that macOS directory (like `wsl --cd`).
pub fn run_inline_macos_shell(agent_addr: &str, cwd: Option<&str>) -> Result<()> {
    let sock: SocketAddr = agent_addr
        .parse()
        .with_context(|| format!("invalid guest agent address '{agent_addr}'"))?;

    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(3))
        .with_context(|| format!("could not connect to orchard-agent at {agent_addr}"))?;
    let _ = stream.set_nodelay(true);

    let (cols, rows) = get_terminal_size();
    let _guard = RawConsoleGuard::enter();

    let mut header = json!({ "cmd": "shell", "cols": cols, "rows": rows });
    if let Ok(token) = wsm_integration::agent::load_or_create_agent_token() {
        header["token"] = serde_json::Value::String(token);
    }
    let mut first = format!("{header}\n");
    if let Some(dir) = cwd.filter(|d| !d.is_empty()) {
        first.push_str(&format!("cd -- {} && clear\n", shell_quote(dir)));
    }
    stream.write_all(first.as_bytes())?;
    stream.flush()?;

    // Keep the guest PTY the same size as this terminal.
    if let Ok(resize_stream) = stream.try_clone() {
        #[cfg(target_os = "linux")]
        if _guard.is_active() {
            unix_tty::spawn_resize_watcher(resize_stream, (cols, rows));
        }
        #[cfg(not(target_os = "linux"))]
        spawn_resize_poller(resize_stream, (cols, rows));
    }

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

#[cfg(target_os = "linux")]
fn get_terminal_size() -> (u16, u16) {
    unix_tty::terminal_size().unwrap_or((120, 30))
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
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

#[cfg(target_os = "linux")]
use unix_tty::RawConsoleGuard;

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
struct RawConsoleGuard;

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
impl RawConsoleGuard {
    fn enter() -> Self {
        Self
    }
}

/// Linux raw terminal mode, restore-on-every-exit, and SIGWINCH -> guest PTY resize.
#[cfg(target_os = "linux")]
mod unix_tty {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::time::Duration;

    /// Original termios of stdin, restored by Drop, the panic hook and fatal signals.
    static ORIG: Mutex<Option<libc::termios>> = Mutex::new(None);
    /// Copy readable from a signal handler without locking.
    static mut ORIG_RAW: Option<libc::termios> = None;
    static WINCH_PIPE_W: AtomicI32 = AtomicI32::new(-1);

    pub fn stdin_is_tty() -> bool {
        unsafe { libc::isatty(libc::STDIN_FILENO) == 1 }
    }

    pub fn terminal_size() -> Option<(u16, u16)> {
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        for fd in [libc::STDOUT_FILENO, libc::STDIN_FILENO, libc::STDERR_FILENO] {
            if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
                return Some((ws.ws_col.max(20), ws.ws_row.max(5)));
            }
        }
        None
    }

    fn restore() {
        if let Some(t) = ORIG.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, t);
            }
        }
    }

    extern "C" fn on_fatal_signal(sig: libc::c_int) {
        // Async-signal-safe: tcsetattr + write + _exit only.
        unsafe {
            if let Some(t) = (*std::ptr::addr_of!(ORIG_RAW)).as_ref() {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, t);
            }
            let msg = b"\r\n";
            libc::write(libc::STDOUT_FILENO, msg.as_ptr().cast(), msg.len());
            libc::_exit(128 + sig);
        }
    }

    extern "C" fn on_winch(_sig: libc::c_int) {
        let fd = WINCH_PIPE_W.load(Ordering::Relaxed);
        if fd >= 0 {
            let b = [1u8];
            unsafe {
                libc::write(fd, b.as_ptr().cast(), 1);
            }
        }
    }

    pub struct RawConsoleGuard {
        active: bool,
    }

    impl RawConsoleGuard {
        pub fn enter() -> Self {
            if !stdin_is_tty() {
                return Self { active: false };
            }
            let mut orig: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut orig) } != 0 {
                return Self { active: false };
            }
            *ORIG.lock().unwrap_or_else(|e| e.into_inner()) = Some(orig);
            unsafe {
                *std::ptr::addr_of_mut!(ORIG_RAW) = Some(orig);
            }

            // Restore the terminal even if anything panics while we are attached.
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                restore();
                prev(info);
            }));
            // Fatal signals from outside (kill, hangup) restore the terminal before exiting.
            // In raw mode Ctrl+C and Ctrl+\ are plain bytes forwarded to the guest.
            unsafe {
                for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT] {
                    libc::signal(sig, on_fatal_signal as *const () as libc::sighandler_t);
                }
            }

            let mut raw = orig;
            unsafe {
                libc::cfmakeraw(&mut raw);
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw);
            }
            Self { active: true }
        }

        pub fn is_active(&self) -> bool {
            self.active
        }
    }

    impl Drop for RawConsoleGuard {
        fn drop(&mut self) {
            if self.active {
                restore();
            }
        }
    }


    /// Propagate host terminal resizes (SIGWINCH) to the guest PTY with the in-band resize
    /// message (see [`super::resize_message`]).
    pub fn spawn_resize_watcher(mut stream: std::net::TcpStream, initial: (u16, u16)) {
        use std::io::Write as _;
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return;
        }
        let (rfd, wfd) = (fds[0], fds[1]);
        unsafe {
            libc::fcntl(wfd, libc::F_SETFL, libc::O_NONBLOCK);
            libc::fcntl(rfd, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(wfd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        WINCH_PIPE_W.store(wfd, Ordering::Relaxed);
        unsafe {
            libc::signal(libc::SIGWINCH, on_winch as *const () as libc::sighandler_t);
        }
        std::thread::spawn(move || {
            let mut last = initial;
            let mut buf = [0u8; 64];
            loop {
                // Blocks until a SIGWINCH arrives (no polling).
                let n = unsafe { libc::read(rfd, buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                if n <= 0 {
                    break;
                }
                // Let a burst of resize events settle.
                std::thread::sleep(Duration::from_millis(80));
                let Some(size) = terminal_size() else { continue };
                if size == last {
                    continue;
                }
                if stream.write_all(&super::resize_message(size.0, size.1)).is_err() {
                    break;
                }
                last = size;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{CtrlCExitTracker, shell_quote};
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

    #[test]
    fn cwd_is_single_quoted_for_zsh() {
        assert_eq!(shell_quote("/Volumes/Host/C/My Dir"), "'/Volumes/Host/C/My Dir'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn resize_message_matches_the_agent_protocol() {
        assert_eq!(super::resize_message(132, 40), b"\x1b]7714;132;40\x07");
    }
}
