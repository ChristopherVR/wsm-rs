//! Give memory that macOS does not use back to the host.
//!
//! QEMU keeps every page macOS ever touched, and macOS touches nearly all of its RAM while it
//! starts, so the VM holds its full `memory_mb` from then on. Emptying QEMU's working set lets
//! Windows compress the pages that stay unused (and page them out when it needs still more RAM).
//! macOS gets a page back the moment it touches it.
//!
//! Measured on Windows 11 with macOS 26.7.5 and 8192 MiB: 9024 MiB resident while idle, 528 MiB
//! 30 s after a release. The host gained about 5 GiB of that, because the compressed pages still
//! take space. With Safari open, macOS used 1938 MiB.

use std::time::Duration;

/// macOS is done touching memory for its start after this long.
const SETTLED_AFTER: Duration = Duration::from_secs(3 * 60);

/// A running macOS gets its pages back one fault at a time, so release them rarely.
const RELEASE_EVERY: Duration = Duration::from_secs(30 * 60);

/// Whether a running VM should release its memory now: it runs for `uptime`, last released
/// `since_release` ago, and holds `resident_mb` of its `memory_mb`.
pub fn release_due(uptime: Duration, since_release: Option<Duration>, resident_mb: u64, memory_mb: u64) -> bool {
    uptime >= SETTLED_AFTER
        && since_release.is_none_or(|t| t >= RELEASE_EVERY)
        && resident_mb > memory_mb / 2
}

/// Ask the host to take back the memory of process `pid`. Returns the resident size before and
/// after, in MiB, or `None` where the host has no way to do this for another process.
#[cfg(windows)]
pub fn release(pid: u32) -> std::io::Result<Option<(u64, u64)>> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Memory::{
        SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
    };
    // SAFETY: plain calls on a process handle this function opens and closes. Minimum and
    // maximum of usize::MAX are the documented request to empty the working set.
    unsafe {
        let process =
            OpenProcess(PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let before = resident_mb(process);
        let trimmed = SetProcessWorkingSetSizeEx(
            process,
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
        let after = resident_mb(process);
        let _ = CloseHandle(process);
        trimmed?;
        Ok(before.zip(after))
    }
}

/// Resident size of process `pid` in MiB, where [`release`] works.
#[cfg(windows)]
pub fn resident(pid: u32) -> Option<u64> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: the handle is opened and closed here, and only queried in between.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let size = resident_mb(process);
        let _ = CloseHandle(process);
        size
    }
}

/// Memory that process `pid` has reserved for itself alone, and what Windows can still promise to
/// all programs (RAM and page file), in MiB. When the second runs out, QEMU's next allocation
/// fails and it aborts, whatever its resident size: Windows may have paged most of a leak out.
#[cfg(windows)]
pub fn commit(pid: u32) -> Option<(u64, u64)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let mut p = PERFORMANCE_INFORMATION::default();
    // SAFETY: the handle is opened and closed here, and `p` is a valid buffer of the given size.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let counters = counters(process);
        let _ = CloseHandle(process);
        K32GetPerformanceInfo(&mut p, std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32).ok().ok()?;
        let left = p.CommitLimit.saturating_sub(p.CommitTotal) as u64 * p.PageSize as u64;
        Some(((counters?.PagefileUsage >> 20) as u64, left >> 20))
    }
}

#[cfg(not(windows))]
pub fn commit(_pid: u32) -> Option<(u64, u64)> {
    None
}

#[cfg(not(windows))]
pub fn resident(_pid: u32) -> Option<u64> {
    None
}

#[cfg(windows)]
unsafe fn resident_mb(process: windows::Win32::Foundation::HANDLE) -> Option<u64> {
    // SAFETY: the caller passes an open handle.
    unsafe { counters(process) }.map(|m| (m.WorkingSetSize >> 20) as u64)
}

#[cfg(windows)]
unsafe fn counters(
    process: windows::Win32::Foundation::HANDLE,
) -> Option<windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS> {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut m = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: `m` is a valid buffer of `size` bytes, and the caller passes an open handle.
    unsafe { K32GetProcessMemoryInfo(process, &mut m, size) }
        .as_bool()
        .then_some(m)
}

/// Linux lets only privileged processes page out another process's memory.
#[cfg(not(windows))]
pub fn release(_pid: u32) -> std::io::Result<Option<(u64, u64)>> {
    Ok(None)
}

#[cfg(test)]
mod due_tests {
    use super::*;

    #[test]
    fn a_running_vm_releases_after_its_start_and_then_rarely() {
        let min = |m: u64| Duration::from_secs(m * 60);
        assert!(!release_due(min(2), None, 8900, 8192), "macOS is still starting");
        assert!(release_due(min(3), None, 8900, 8192));
        assert!(!release_due(min(3), None, 4000, 8192), "too little to gain");
        assert!(!release_due(min(20), Some(min(17)), 8900, 8192));
        assert!(release_due(min(40), Some(min(30)), 8900, 8192));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Holds memory in a child process, which must keep its contents and shrink.
    #[test]
    fn a_process_gives_its_memory_back() {
        use std::io::{BufRead, BufReader, Write};
        let mut child = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$b = [byte[]]::new(128MB); for ($i = 0; $i -lt $b.Length; $i += 4096) { $b[$i] = 7 }; \
                 'ready'; [Console]::Out.Flush(); [void][Console]::In.ReadLine(); $b[4096 * 1000]",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready");

        assert!(resident(child.id()).unwrap() >= 128);
        let (private, left) = commit(child.id()).unwrap();
        assert!(private >= 128 && left > 0, "{private} MiB, {left} MiB left");
        let (before, after) = release(child.id()).unwrap().unwrap();
        assert!(before >= 128, "the child holds its buffer: {before} MiB");
        assert!(after < before / 2, "{before} MiB -> {after} MiB");
        assert!(commit(child.id()).unwrap().0 >= 128, "still reserved, though no longer resident");

        child.stdin.take().unwrap().write_all(b"\n").unwrap();
        line.clear();
        out.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "7", "the contents survive");
        let _ = child.wait();
    }

    #[test]
    fn a_process_that_ended_is_an_error() {
        let mut child = std::process::Command::new("cmd").args(["/C", "exit"]).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        drop(child);
        assert!(release(pid).is_err());
    }
}
