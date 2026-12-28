//! Keep the PC from going to sleep by itself while a long command works, such as `wsm install-os`.
//! Closing the lid and the user's own Sleep still work. Where the request is refused, the command
//! runs on as if it had not asked.

/// Holds off the PC's idle sleep until it is dropped, or `wsm` ends.
#[must_use]
pub struct Awake {
    // Closing the handle ends the request.
    #[cfg(windows)]
    _request: Option<std::os::windows::io::OwnedHandle>,
    #[cfg(not(windows))]
    inhibitor: Option<std::process::Child>,
}

#[cfg(windows)]
pub fn hold() -> Awake {
    Awake { _request: request(tr!("Orchard is working on the macOS disk")).ok() }
}

/// Ask Windows to stay awake. `powercfg /requests` shows `why`.
#[cfg(windows)]
fn request(why: &str) -> windows::core::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::Win32::System::Power::{PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest};
    use windows::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
    use windows::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
    };
    use windows::core::PWSTR;

    let mut why: Vec<u16> = why.encode_utf16().chain([0]).collect();
    let context = REASON_CONTEXT {
        Version: POWER_REQUEST_CONTEXT_VERSION,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 { SimpleReasonString: PWSTR(why.as_mut_ptr()) },
    };
    // SAFETY: Windows copies the context during the call, and the new handle has no other owner.
    unsafe {
        let handle = PowerCreateRequest(&context)?;
        let owned = OwnedHandle::from_raw_handle(handle.0);
        PowerSetRequest(handle, PowerRequestSystemRequired)?;
        Ok(owned)
    }
}

#[cfg(not(windows))]
pub fn hold() -> Awake {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let why = tr!("Orchard is working on the macOS disk");
    let (program, args) = inhibit_command(&desktop, why);
    // Not every desktop has its own tool installed.
    let inhibitor = start(program, &args).or_else(|| {
        let (program, args) = inhibit_command("", why);
        start(program, &args)
    });
    Awake { inhibitor }
}

/// The program that holds off the sleep of `desktop` (`XDG_CURRENT_DESKTOP`) while `cat` runs.
/// GNOME and KDE put the PC to sleep themselves and do not ask logind first.
#[cfg(not(windows))]
fn inhibit_command(desktop: &str, why: &str) -> (&'static str, Vec<String>) {
    let is = |name: &str| desktop.split(':').any(|d| d.eq_ignore_ascii_case(name));
    let (program, args) = if is("GNOME") {
        ("gnome-session-inhibit", vec!["--inhibit", "suspend", "--reason", why, "cat"])
    } else if is("KDE") {
        ("kde-inhibit", vec!["--power", "cat"])
    } else {
        let why = format!("--why={why}");
        let args = ["--what=idle", "--mode=block", "--who=Orchard", &why, "cat"];
        return ("systemd-inhibit", args.map(String::from).to_vec());
    };
    (program, args.into_iter().map(String::from).collect())
}

/// Start `program`. Its `cat` ends when our end of the pipe closes, also when `wsm` is killed.
#[cfg(not(windows))]
fn start(program: &str, args: &[String]) -> Option<std::process::Child> {
    use std::process::Stdio;
    std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

#[cfg(not(windows))]
impl Drop for Awake {
    fn drop(&mut self) {
        if let Some(mut child) = self.inhibitor.take() {
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letting_go_takes_no_time() {
        let start = std::time::Instant::now();
        drop(hold());
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[cfg(windows)]
    #[test]
    fn windows_takes_the_request() {
        request("Orchard's test").unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn each_desktop_has_its_inhibitor() {
        for (desktop, program) in [
            ("GNOME", "gnome-session-inhibit"),
            ("ubuntu:GNOME", "gnome-session-inhibit"),
            ("KDE", "kde-inhibit"),
            ("", "systemd-inhibit"),
            ("XFCE", "systemd-inhibit"),
        ] {
            let (found, args) = inhibit_command(desktop, "a test");
            assert_eq!(found, program, "{desktop}");
            assert_eq!(args.last().map(String::as_str), Some("cat"));
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn the_inhibitor_runs_until_it_is_dropped() {
        let mut awake = Awake { inhibitor: start("env", &["cat".into()]) };
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(awake.inhibitor.as_mut().unwrap().try_wait().unwrap().is_none());
        let start = std::time::Instant::now();
        drop(awake);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }
}
