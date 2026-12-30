//! Tells when Linux killed QEMU because memory ran short: QEMU's log has no word of it then (the
//! idea is reims-vgpu's; it asks systemd's journal, this asks the kernel).

use std::process::ExitStatus;

/// Processes the kernel killed for memory since the host started. systemd-oomd's kills are not in
/// it. `None` on other systems.
pub(crate) fn kills() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    parse_kills(&std::fs::read_to_string("/proc/vmstat").ok()?)
}

fn parse_kills(vmstat: &str) -> Option<u64> {
    vmstat.lines().find_map(|l| l.strip_prefix("oom_kill ")?.trim().parse().ok())
}

/// Why QEMU ended with `status`, if that was for memory: it was killed, and the kernel killed a
/// process for memory since QEMU started, when the count was `before`. Which process that was only
/// the kernel's log says, which users often may not read.
pub(crate) fn reason(status: ExitStatus, before: Option<u64>, now: Option<u64>) -> Option<&'static str> {
    (was_killed(status) && now? > before?).then_some(
        "Linux ended QEMU, most likely because this computer ran short of memory. Close other programs before you start macOS again, or give macOS less memory with `wsm resources --memory <MiB>`.",
    )
}

#[cfg(unix)]
fn was_killed(status: ExitStatus) -> bool {
    const SIGKILL: i32 = 9;
    std::os::unix::process::ExitStatusExt::signal(&status) == Some(SIGKILL)
}

#[cfg(not(unix))]
fn was_killed(_: ExitStatus) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernels_count_is_read() {
        assert_eq!(parse_kills("pgfault 12\noom_kill 3\noom_kill_x 9\n"), Some(3));
        assert_eq!(parse_kills("pgfault 12\n"), None);
        assert_eq!(parse_kills(""), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_killed_qemu_with_a_new_kill_ran_out_of_memory() {
        let status = std::os::unix::process::ExitStatusExt::from_raw;
        let (killed, crashed, failed): (ExitStatus, ExitStatus, ExitStatus) = (status(9), status(11), status(1 << 8));
        assert!(reason(killed, Some(2), Some(3)).is_some());
        assert_eq!(reason(killed, Some(3), Some(3)), None);
        assert_eq!(reason(killed, None, Some(3)), None);
        assert_eq!(reason(killed, Some(3), None), None);
        assert_eq!(reason(crashed, Some(2), Some(3)), None);
        assert_eq!(reason(failed, Some(2), Some(3)), None);
    }
}
