//! Waiting for the end of the user's session (sign-out, restart, shutdown) or of `wsmd` itself, so
//! that macOS can shut down first. Without it macOS loses its power in the middle of its work.

/// The session ends. On Windows it goes on ending once this is dropped.
pub struct SessionEnd {
    /// The user closed the console of `wsmd`: Windows ends it within 5 seconds, whatever it does.
    pub at_once: bool,
    #[cfg(windows)]
    _done: Option<std::sync::mpsc::Sender<()>>,
}

/// Wait until systemd, `docker stop` or the user's terminal asks `wsmd` to end.
#[cfg(unix)]
pub async fn wait(_why: String, _busy: impl Fn() -> bool + Send + 'static) -> anyhow::Result<SessionEnd> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    // `nohup wsm daemon &` is meant to outlive its terminal.
    let unless_ignored = |kind: SignalKind| (!ignored(kind.as_raw_value())).then(|| signal(kind)).transpose();
    let mut interrupt = unless_ignored(SignalKind::interrupt())?;
    let mut hang_up = unless_ignored(SignalKind::hangup())?;
    tokio::select! {
        _ = terminate.recv() => {}
        Some(_) = async { interrupt.as_mut()?.recv().await } => {}
        Some(_) = async { hang_up.as_mut()?.recv().await } => {}
    }
    Ok(SessionEnd { at_once: false })
}

/// Give `wsmd`, and the QEMU it starts, a systemd scope of their own. systemd kills what is left
/// of a scope after a time that some distributions cut to 10 seconds, too few for macOS.
/// Without systemd, or where it refuses, nothing changes.
#[cfg(target_os = "linux")]
pub async fn take_time_to_end() {
    let group = std::fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    if !wants_scope(&group) {
        return;
    }
    let pid = std::process::id().to_string();
    let scope = format!("orchard-{pid}.scope");
    // macOS gets up to about 40 seconds (`end_session`), and Fedora's systemd gives the whole
    // user session 60.
    let limit = std::time::Duration::from_secs(50).as_micros().to_string();
    let mut call = tokio::process::Command::new("busctl");
    call.args(["--user", "call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1"])
        .args(["org.freedesktop.systemd1.Manager", "StartTransientUnit", "ssa(sv)a(sa(sv))"])
        .args([scope.as_str(), "fail", "3"])
        .args(["Description", "s", "Orchard (macOS)"])
        .args(["PIDs", "au", "1", pid.as_str()])
        .args(["TimeoutStopUSec", "t", limit.as_str(), "0"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(std::time::Duration::from_secs(1), call.output()).await {
        Ok(Ok(out)) if out.status.success() => tracing::info!(scope, "systemd gives macOS time to shut down"),
        Ok(Ok(out)) => tracing::debug!("no systemd scope: {}", String::from_utf8_lossy(&out.stderr).trim()),
        Ok(Err(e)) => tracing::debug!("no systemd scope: {e}"),
        Err(_) => tracing::debug!("no systemd scope: systemd did not answer"),
    }
}

/// Whether the process in `cgroup` (`/proc/self/cgroup`) should get a scope. Only one that the
/// user's own systemd runs: moving one from an SSH login there would end macOS at the logout.
/// Not one the user made a service, which has a limit of its own. Desktops start apps as `app-`
/// services.
#[cfg(target_os = "linux")]
fn wants_scope(cgroup: &str) -> bool {
    let Some(path) = cgroup.lines().find_map(|l| l.strip_prefix("0::")) else { return false };
    let unit = path.rsplit('/').find(|part| part.ends_with(".scope") || part.ends_with(".service"));
    path.contains("/user@") && unit.is_some_and(|u| u.ends_with(".scope") || u.starts_with("app-"))
}

/// Whether whoever started `wsmd` made it ignore `signal`.
#[cfg(unix)]
fn ignored(signal: i32) -> bool {
    // SAFETY: only reads the current action into `old`, which outlives the call.
    unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut old) == 0 && old.sa_sigaction == libc::SIG_IGN
    }
}

/// Wait until Windows ends the session, or the user ends `wsmd` in its console. While `busy`,
/// Windows waits for the [`SessionEnd`] and shows its user `why`.
#[cfg(windows)]
pub async fn wait(why: String, busy: impl Fn() -> bool + Send + 'static) -> anyhow::Result<SessionEnd> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
    let (tx, mut ended) = tokio::sync::mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("wsm-session-end".into())
        .spawn(move || windows_session::watch(windows_session::Watcher { why, busy: Box::new(busy), ended: tx }))?;
    let (mut c, mut brk, mut close) = (ctrl_c()?, ctrl_break()?, ctrl_close()?);
    // The console's signals still count where the window could not be made.
    let from_windows = async {
        match ended.recv().await {
            Some(done) => done,
            None => std::future::pending().await,
        }
    };
    let (done, at_once) = tokio::select! {
        done = from_windows => (Some(done), false),
        _ = c.recv() => (None, false),
        _ = brk.recv() => (None, false),
        _ = close.recv() => (None, true),
    };
    Ok(SessionEnd { at_once, _done: done })
}

/// A hidden window that Windows asks before it ends the session. The approach (the reason it
/// shows, being asked early, and doing the work once the end is certain) is WSM's, from
/// `src/wsm-runtime/src/wsmd.cpp` (https://github.com/mxhm11cr/WSM, Copyright 2026 mxhm11cr and
/// WSM contributors, Apache-2.0), rewritten in Rust.
#[cfg(windows)]
mod windows_session {
    use std::cell::RefCell;
    use std::sync::mpsc::Sender;

    use tokio::sync::mpsc::UnboundedSender;
    use tracing::warn;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
    use windows::Win32::System::Threading::SetProcessShutdownParameters;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
        WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::{HSTRING, w};

    pub struct Watcher {
        pub why: String,
        pub busy: Box<dyn Fn() -> bool + Send>,
        pub ended: UnboundedSender<Sender<()>>,
    }

    thread_local! {
        static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
    }

    /// Make the window on this thread. Not a message-only window: those are not asked.
    pub fn open(watcher: Watcher) -> windows::core::Result<HWND> {
        WATCHER.set(Some(watcher));
        let class = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: w!("OrchardSessionEnd"), ..Default::default() };
        // SAFETY: `proc` is a window procedure that lives as long as the program.
        unsafe {
            RegisterClassW(&class);
            CreateWindowExW(WS_EX_TOOLWINDOW, class.lpszClassName, w!("Orchard"), WS_POPUP, 0, 0, 0, 0, None, None, None, None)
        }
    }

    pub fn watch(watcher: Watcher) {
        if let Err(e) = open(watcher) {
            warn!(error = %e, "macOS will not be shut down when Windows shuts down");
            return;
        }
        // SAFETY: plain calls; `msg` outlives them.
        unsafe {
            // Be asked before other programs, QEMU among them.
            let _ = SetProcessShutdownParameters(0x3FF, 0);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_QUERYENDSESSION => {
                WATCHER.with_borrow(|w| {
                    if let Some(w) = w && (w.busy)() {
                        let _ = unsafe { ShutdownBlockReasonCreate(hwnd, &HSTRING::from(&w.why)) };
                    }
                });
                // The user may still cancel, so macOS is left alone until WM_ENDSESSION.
                LRESULT(1)
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    let (done, wait) = std::sync::mpsc::channel();
                    let told = WATCHER.with_borrow(|w| w.as_ref().is_some_and(|w| w.ended.send(done).is_ok()));
                    if told {
                        // Until the `SessionEnd` is dropped. Windows ends `wsmd` once this returns.
                        let _ = wait.recv();
                    }
                }
                let _ = unsafe { ShutdownBlockReasonDestroy(hwnd) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(all(test, unix))]
mod unix_tests {
    #[test]
    fn a_signal_the_starter_turned_off_stays_off() {
        // One that nothing else in the tests uses.
        assert!(!super::ignored(libc::SIGWINCH));
        unsafe { libc::signal(libc::SIGWINCH, libc::SIG_IGN) };
        assert!(super::ignored(libc::SIGWINCH));
        unsafe { libc::signal(libc::SIGWINCH, libc::SIG_DFL) };
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_what_the_users_systemd_runs_gets_a_scope() {
        let user = "0::/user.slice/user-1000.slice/user@1000.service";
        for (group, wanted) in [
            (format!("{user}/app.slice/app-org.gnome.Terminal.slice/vte-spawn-1.scope\n"), true),
            (format!("{user}/app.slice/app-org.kde.konsole-1.scope/tab(2).scope"), true),
            (format!("{user}/app.slice/app-Orchard.macOS.App.Safari@1.service"), true),
            (format!("{user}/app.slice/my-wsmd.service"), false),
            (user.to_string(), false),
            ("0::/user.slice/user-1000.slice/session-3.scope".into(), false),
            ("0::/system.slice/wsmd.service".into(), false),
            ("0::/".into(), false),
            ("4:memory:/user@1000.service/a.scope".into(), false),
        ] {
            assert_eq!(super::wants_scope(&group), wanted, "{group}");
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::windows_session::{Watcher, open};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Shutdown::ShutdownBlockReasonQuery;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SendMessageW, WM_ENDSESSION, WM_QUERYENDSESSION};
    use windows::core::PWSTR;

    /// What Windows sends, to a window of this thread, without ending any session.
    #[test]
    fn windows_waits_for_macos_and_only_once_the_end_is_certain() {
        for busy in [true, false] {
            let (tx, mut ended) = tokio::sync::mpsc::unbounded_channel();
            let hwnd = open(Watcher { why: "macOS is shutting down".into(), busy: Box::new(move || busy), ended: tx }).unwrap();
            let reason = || {
                let mut buf = [0u16; 64];
                let mut len = buf.len() as u32;
                unsafe { ShutdownBlockReasonQuery(hwnd, Some(PWSTR(buf.as_mut_ptr())), &mut len) }
                    .is_ok()
                    .then(|| String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap()]))
            };
            let send = |msg, yes| unsafe { SendMessageW(hwnd, msg, Some(WPARAM(yes)), Some(LPARAM(0))).0 };

            assert_eq!(send(WM_QUERYENDSESSION, 0), 1, "never refuses");
            assert_eq!(reason().as_deref(), busy.then_some("macOS is shutting down"));
            // The user cancelled.
            send(WM_ENDSESSION, 0);
            assert_eq!(reason(), None);
            assert!(ended.try_recv().is_err());

            send(WM_QUERYENDSESSION, 0);
            let work = std::thread::spawn(move || {
                let done = ended.blocking_recv().unwrap();
                std::thread::sleep(Duration::from_millis(300));
                drop(done);
            });
            let asked = Instant::now();
            send(WM_ENDSESSION, 1);
            assert!(asked.elapsed() >= Duration::from_millis(300), "Windows went on before macOS was down");
            assert_eq!(reason(), None);
            work.join().unwrap();
            unsafe { DestroyWindow(hwnd).unwrap() };
        }
    }
}
