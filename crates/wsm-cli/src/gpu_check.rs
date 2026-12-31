//! The GPU check of `wsm diagnostics`: does the host's GPU driver compute, draw and decode video
//! correctly? A driver that answers wrongly says nothing, so no log tells its fault from one of
//! reims-vgpu's.
//!
//! reims-vgpu's QEMU has the check since its release of 2026-12-28: with the object
//! `reims-gpu-check` it runs some thirty tests with known answers and exits, without a VM or a
//! hypervisor, so it can run beside one. It writes a line for each test, and its name before it
//! starts. The report is in English, as the rest of the file is.

use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use wsm_core::config::WsmConfig;

const OBJECT: &str = "reims-gpu-check";
/// A test in which the driver hangs would never end. reims-vgpu starts no test after 60 s (20 s in
/// its release of 2026-12-28), and the rest is for QEMU's start and the last test: a driver without
/// cached shaders is slow, not hung.
const LIMIT: Duration = Duration::from_secs(90);
/// How reims-vgpu's line of a test goes on that it did not start in time.
const LATE: &str = "not run: the checks before it took ";
/// How much of each output the report keeps.
const KEPT: usize = 16 * 1024;

enum End {
    Exited(ExitStatus),
    TimedOut,
    NotStarted(std::io::Error),
}

/// The check with the VM's own QEMU. `None` when macOS does not run on reims-vgpu, or QEMU runs in
/// WSL (`wsl`).
pub fn command(config: &WsmConfig, wsl: bool) -> Option<Command> {
    config.reims_guest_kexts()?;
    let qemu = config.vm.qemu_binary.as_deref().filter(|_| !wsl)?;
    Some(with_qemu(Path::new(&wsm_core::qemu_path(qemu))))
}

fn with_qemu(qemu: &Path) -> Command {
    let mut cmd = Command::new(qemu);
    cmd.args(["-M", "none", "-nodefaults", "-display", "none", "-object"])
        .arg(format!("{OBJECT},id=check"))
        .env("REIMS_VGPU_LOG", "info")
        .env("REIMS_VGPU_WINDOW", "0");
    cmd
}

/// Run the check: how it went, then what it wrote.
pub fn report(check: Command) -> String {
    let (end, stdout, stderr) = run(check, LIMIT);
    let mut text = format!("{}\n", conclusion(&end, &stdout, &stderr));
    for (name, said) in [("Results", &stdout), ("Log", &stderr)] {
        if !said.trim().is_empty() {
            text += &format!("\n{name}:\n{}\n", last_lines(said, KEPT).trim_end());
        }
    }
    text
}

/// How `cmd` ended within `limit`, and its two outputs.
fn run(mut cmd: Command, limit: Duration) -> (End, String, String) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return (End::NotStarted(e), String::new(), String::new()),
    };
    let (stdout, stderr) = (child.stdout.take().map(chunks), child.stderr.take().map(chunks));
    let deadline = Instant::now() + limit;
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => break End::Exited(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                // No wait: a process that hangs inside the driver may not die until the PC restarts.
                let _ = child.kill();
                break End::TimedOut;
            }
        }
    };
    // A process QEMU started may outlive it and keep the pipes open.
    let until = Instant::now() + Duration::from_secs(2);
    let text = |chunks: Option<Receiver<Vec<u8>>>| {
        let mut all = Vec::new();
        while let Some(chunk) = chunks.as_ref().and_then(|c| c.recv_timeout(until.saturating_duration_since(Instant::now())).ok()) {
            all.extend(chunk);
        }
        String::from_utf8_lossy(&all).into_owned()
    };
    let (stdout, stderr) = (text(stdout), text(stderr));
    let _ = child.try_wait();
    (end, stdout, stderr)
}

/// What `pipe` gives, read on a thread of its own so a full pipe never stops the child.
fn chunks(mut pipe: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut buf = [0; 8192];
        while let Ok(n @ 1..) = pipe.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    rx
}

/// The end of `text`, at most `max` bytes, from the start of a line.
fn last_lines(text: &str, max: usize) -> &str {
    let Some(cut) = text.len().checked_sub(max).filter(|c| *c > 0) else { return text };
    match text.as_bytes()[cut..].iter().position(|b| *b == b'\n') {
        Some(end) => &text[cut + end + 1..],
        None => "",
    }
}

fn last_line(text: &str) -> Option<&str> {
    text.lines().rfind(|l| !l.trim().is_empty())
}

/// How the check went, in a line, with the tests that had no time left.
fn conclusion(end: &End, stdout: &str, stderr: &str) -> String {
    let said = verdict(end, stdout, stderr);
    let late: Vec<&str> =
        stdout.lines().filter_map(|l| l.split_once(": ")).filter(|(_, said)| said.starts_with(LATE)).map(|(name, _)| name).collect();
    if late.is_empty() {
        return said;
    }
    format!("{said}; not run, because the checks before them took too long: {}", late.join(", "))
}

fn verdict(end: &End, stdout: &str, stderr: &str) -> String {
    let status = match end {
        End::NotStarted(e) => return format!("not checked: QEMU could not start ({e})"),
        End::Exited(status) => Some(status),
        End::TimedOut => None,
    };
    // QEMU names an object type it does not know.
    if stdout.is_empty() && status.is_some() && stderr.contains(OBJECT) {
        return "not checked: this reims-vgpu is older than the check. Run `wsm gpu install --download`".into();
    }
    if stdout.lines().any(|l| l.starts_with("no check ran")) {
        return "not checked: reims-vgpu found no GPU it can use".into();
    }
    if let Some(check) = stdout.lines().find_map(|l| l.strip_prefix("GPU lost in: ")) {
        return format!("the GPU was lost in {check}");
    }
    // `<check>: wrong: <what>`. reims-vgpu avoids the faults its `driver-` checks look for.
    let wrong = |l: &&str| l.split_once(": ").is_some_and(|(name, said)| !name.contains(' ') && said.starts_with("wrong"));
    let mut faults = stdout.lines().filter(wrong);
    if let Some(line) = faults.clone().find(|l| !l.starts_with("driver-")) {
        return format!("a check is wrong: {line}");
    }
    // The last line, unless a check crashed or hung.
    if stdout.lines().any(|l| l.starts_with("every check is done")) {
        let right = stdout.lines().any(|l| l.split_once(": ").is_some_and(|(_, said)| said.starts_with("right")));
        return match faults.next() {
            Some(line) => format!("the driver has a fault that reims-vgpu avoids: {line}"),
            None if right => "every check that ran is right".into(),
            None => "no check could run on this GPU".into(),
        };
    }
    let during = last_line(stdout).or(last_line(stderr)).unwrap_or("its start").trim_end_matches([':', ' ']);
    match status {
        None => format!("stopped after {} s, during: {during}", LIMIT.as_secs()),
        Some(status) if status.success() => "every check that ran is right".into(),
        Some(status) => format!("QEMU ended early ({status}), during: {during}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exit(code: i32) -> End {
        #[cfg(windows)]
        let status = std::os::windows::process::ExitStatusExt::from_raw(code as u32);
        #[cfg(unix)]
        let status = std::os::unix::process::ExitStatusExt::from_raw(code << 8);
        End::Exited(status)
    }

    #[test]
    fn says_how_the_check_went() {
        let right = "GPU: Some GPU\nadd: right (2 ms)\ndraw: not run: refused (0 ms)\n";
        let wrong = format!("{right}driver-loop: wrong: 1 of 2\nh264: wrong: 3 of 4 words (9 ms)\n");
        let driver = format!("{right}driver-loop: wrong: 1 of 2\n");
        let driver_done = format!("{driver}every check is done, after 5 ms\n");
        for (end, stdout, stderr, want) in [
            (exit(0), right, "", "every check that ran is right"),
            (exit(1), &wrong, "", "a check is wrong: h264: wrong: 3 of 4 words (9 ms)"),
            (End::TimedOut, &wrong, "", "a check is wrong: h264: wrong: 3 of 4 words (9 ms)"),
            (exit(1), &driver_done, "", "the driver has a fault that reims-vgpu avoids: driver-loop: wrong: 1 of 2"),
            // A fault reims-vgpu avoids does not hide a later check that hangs.
            (End::TimedOut, &format!("{driver}h264: "), "", "stopped after 90 s, during: h264"),
            (exit(1), "GPU: Some GPU\nadd: not run: refused (0 ms)\nevery check is done, after 5 ms\n", "", "no check could run on this GPU"),
            (End::TimedOut, "add: right (2 ms)\nh264: ", "a log line", "stopped after 90 s, during: h264"),
            (End::TimedOut, "", "", "stopped after 90 s, during: its start"),
            (exit(1), "add: right (2 ms)\nGPU lost in: h264\n", "", "the GPU was lost in h264"),
            (exit(1), "no check ran: no GPU\n", "", "not checked: reims-vgpu found no GPU it can use"),
        ] {
            assert_eq!(conclusion(&end, stdout, stderr), want);
        }
        let old = conclusion(&exit(1), "", "qemu: -object reims-gpu-check,id=check: Parameter 'qom-type' does not accept value 'reims-gpu-check'\n");
        assert!(old.contains("older than the check"), "{old}");
        let crashed = conclusion(&exit(1), &format!("{driver}h264: "), "");
        assert!(crashed.starts_with("QEMU ended early") && crashed.ends_with("during: h264"), "{crashed}");
        // Unknown text: the exit code decides.
        assert_eq!(conclusion(&exit(0), "all good", ""), "every check that ran is right");
        let odd = conclusion(&exit(1), "", "a library is missing\n");
        assert!(odd.starts_with("QEMU ended early") && odd.ends_with("a library is missing"), "{odd}");
        let gone = run(Command::new("orchard-no-such-program"), LIMIT);
        assert!(conclusion(&gone.0, &gone.1, &gone.2).starts_with("not checked: QEMU could not start"));
    }

    #[test]
    fn names_the_checks_that_had_no_time() {
        let late = "h264: not run: the checks before it took 60 s (0 ms)\nhevc: not run: the checks before it took 60 s (0 ms)\n";
        let done = "every check is done, after 61000 ms\n";
        let named = "; not run, because the checks before them took too long: h264, hevc";
        assert_eq!(
            conclusion(&exit(0), &format!("add: right (2 ms)\ndraw: not run: refused (0 ms)\n{late}{done}"), ""),
            format!("every check that ran is right{named}")
        );
        assert_eq!(
            conclusion(&exit(1), &format!("add: wrong: 1 of 2\n{late}{done}"), ""),
            format!("a check is wrong: add: wrong: 1 of 2{named}")
        );
    }

    /// Lines reims-vgpu 2026-12-28.5b25cbd wrote on an RTX 5080 with driver 617.14 (shortened).
    #[test]
    fn reads_a_real_check() {
        let stdout = "reims-vgpu: build 5b25cbd on metal2vulkan 8a3f8b8\n\
            GPU: NVIDIA GeForce RTX 5080 (10de:2c02), driver 617.14\n\
            driver-reload: wrong: its own word: 32 of 32 words, first at 0 (377 ms)\n\
            compute-reload: right (585 ms)\n\
            texture-over-imported-buffer: not run: not run: this system has no dma-buf (30 ms)\n\
            driver-video-landing: right (180 ms)\n\
            every check is done, after 3879 ms\n";
        let said = conclusion(&exit(1), stdout, "");
        assert!(said.starts_with("the driver has a fault that reims-vgpu avoids: driver-reload: wrong"), "{said}");
    }

    #[test]
    #[ignore = "needs reims-vgpu's QEMU in ORCHARD_REIMS_QEMU, and a GPU"]
    fn runs_the_real_check() {
        let Some(qemu) = std::env::var_os("ORCHARD_REIMS_QEMU") else { return };
        let said = report(with_qemu(Path::new(&qemu)));
        println!("{said}");
        assert!(said.contains("every check is done"), "{said}");
    }

    #[test]
    fn stops_a_check_that_hangs() {
        let mut cmd = Command::new(if cfg!(windows) { "ping" } else { "sh" });
        if cfg!(windows) {
            cmd.args(["-n", "30", "127.0.0.1"]);
        } else {
            // The shell's child keeps the pipes.
            cmd.args(["-c", "echo start; sleep 30; echo end"]);
        }
        let start = Instant::now();
        // A busy PC needs a while to start it.
        let (end, stdout, _) = run(cmd, Duration::from_secs(4));
        assert!(matches!(end, End::TimedOut) && !stdout.is_empty());
        assert!(start.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn keeps_whole_lines_at_the_end() {
        assert_eq!(last_lines("one\ntwo é\nthree\n", 11), "three\n");
        assert_eq!(last_lines("one\n", 11), "one\n");
        assert_eq!(last_lines("ééé", 3), "");
    }

    #[test]
    fn only_checks_reims_vgpus_qemu() {
        let mut config = WsmConfig::default();
        config.vm.reims_rom = None;
        config.vm.qemu_binary = Some("qemu".into());
        assert!(command(&config, false).is_none());
    }
}
