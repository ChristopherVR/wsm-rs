//! Host preflight for `wsm install-os`: check free disk space, memory, and the hypervisor
//! before anything is downloaded, so a host that cannot run macOS fails in seconds with a
//! clear fix instead of after a long download. The checks follow WSM's setup preflight
//! (free space, commit memory, hypervisor), reimplemented for Orchard.

use std::path::{Path, PathBuf};

use crate::locale::{FormatMessage, render};
use crate::capabilities::{HostCapabilities, HostOs, HypervisorKind};

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

/// The recovery download and its bootable copy (BaseSystem.dmg ~0.9 GB + BaseSystem.img ~2.5 GB),
/// rounded up.
pub const RECOVERY_BYTES: u64 = 4 * GIB;
/// Space left on a drive after the install below which preflight warns.
pub const HEADROOM_BYTES: u64 = 10 * GIB;
/// Memory QEMU itself needs beyond the guest RAM (device emulation, VNC, page tables).
pub const QEMU_OVERHEAD_MB: u64 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightCheck {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
    /// What to do about a warning or failure.
    pub fix: Option<String>,
}

impl PreflightCheck {
    fn new(name: &'static str, status: CheckStatus, detail: String, fix: Option<String>) -> Self {
        Self { name, status, detail, fix }
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / GIB as f64)
}

/// Free space a disk image of `disk_gb` GiB still needs: the full size minus what the image
/// file already holds (a qcow2 grows as macOS writes, up to its virtual size).
pub fn disk_bytes_needed(disk_gb: u32, existing_image_bytes: u64) -> u64 {
    (disk_gb as u64 * GIB).saturating_sub(existing_image_bytes)
}

/// Free space check for one drive. `needed` is what the install will write there.
pub fn check_disk_space(volume: &str, available: u64, needed: u64) -> PreflightCheck {
    check_disk_space_with(volume, available, needed, render)
}

fn check_disk_space_with(volume: &str, available: u64, needed: u64, msg: FormatMessage) -> PreflightCheck {
    let detail = msg("{}: {} free, macOS needs {}", &[&volume, &gib(available), &gib(needed)]);
    if available < needed {
        PreflightCheck::new(
            "Disk space",
            CheckStatus::Fail,
            detail,
            Some(msg(
                "Free at least {} on {}, or put the disk on a larger drive with `wsm setup --disk-image <path>` (or a smaller `--disk-gb`, 64 minimum).",
                &[&gib(needed - available), &volume],
            )),
        )
    } else if available - needed < HEADROOM_BYTES {
        PreflightCheck::new(
            "Disk space",
            CheckStatus::Warn,
            detail,
            Some(msg(
                "Only {} would be left on {} once the macOS disk is full; Windows/Linux and app installs inside macOS need room too.",
                &[&gib(available - needed), &volume],
            )),
        )
    } else {
        PreflightCheck::new("Disk space", CheckStatus::Ok, detail, None)
    }
}

/// Memory check. `commit_available_mb` is what the host can still hand out: free RAM plus free
/// page file / swap (Windows "commit" limit minus commit charge).
pub fn check_memory(
    guest_mb: u64,
    total_mb: u64,
    available_mb: u64,
    commit_available_mb: u64,
) -> PreflightCheck {
    check_memory_with(guest_mb, total_mb, available_mb, commit_available_mb, render)
}

fn check_memory_with(
    guest_mb: u64,
    total_mb: u64,
    available_mb: u64,
    commit_available_mb: u64,
    msg: FormatMessage,
) -> PreflightCheck {
    let need = guest_mb + QEMU_OVERHEAD_MB;
    let detail = msg(
        "macOS gets {} MiB; host has {} MiB, {} MiB free, {} MiB committable",
        &[&guest_mb, &total_mb, &available_mb, &commit_available_mb],
    );
    // The host must keep at least 2 GiB for itself.
    if total_mb < need + 2048 {
        return PreflightCheck::new(
            "Memory",
            CheckStatus::Fail,
            detail,
            Some(msg(
                "This host has too little RAM for {} MiB of macOS. Lower it with `wsm resources --memory <MiB>` (4096 minimum) or set [vm] memory_mb.",
                &[&guest_mb],
            )),
        );
    }
    if commit_available_mb < need {
        return PreflightCheck::new(
            "Memory",
            CheckStatus::Fail,
            detail,
            Some(msg(
                "QEMU could not reserve {} MiB right now. Close programs, enlarge the page file (Windows) or swap (Linux), or lower [vm] memory_mb.",
                &[&need],
            )),
        );
    }
    if available_mb < need {
        return PreflightCheck::new(
            "Memory",
            CheckStatus::Warn,
            detail,
            Some(msg("Less RAM is free than macOS will use, so the host will page. Close programs for a faster install.", &[])),
        );
    }
    PreflightCheck::new("Memory", CheckStatus::Ok, detail, None)
}

/// What the hypervisor probe found, as plain facts (so the check can be tested anywhere).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HypervisorFacts {
    pub os: HostOs,
    pub kind: HypervisorKind,
    pub available: bool,
    /// reims-vgpu (its own QEMU, which boots macOS on WHPX) is installed.
    pub reims_installed: bool,
    /// Linux: `/dev/kvm` exists but this user cannot open it.
    pub kvm_permission_denied: bool,
}

pub fn check_hypervisor(f: &HypervisorFacts) -> PreflightCheck {
    check_hypervisor_with(f, render)
}

fn check_hypervisor_with(f: &HypervisorFacts, msg: FormatMessage) -> PreflightCheck {
    let name = "Hypervisor";
    match (f.os, f.kind, f.available) {
        (HostOs::Linux, _, false) => PreflightCheck::new(
            name,
            CheckStatus::Fail,
            msg("/dev/kvm is missing", &[]),
            Some(msg("Turn on Intel VT-x or AMD-V (SVM) in the BIOS/UEFI and load KVM (`sudo modprobe kvm_intel` or `kvm_amd`). In a VM, enable nested virtualization.", &[])),
        ),
        (HostOs::Linux, _, true) if f.kvm_permission_denied => PreflightCheck::new(
            name,
            CheckStatus::Fail,
            msg("/dev/kvm exists but this user cannot open it", &[]),
            Some(msg("Add yourself to the kvm group (`sudo usermod -aG kvm $USER`), then sign out and in again.", &[])),
        ),
        (HostOs::Linux, _, true) => {
            PreflightCheck::new(name, CheckStatus::Ok, "KVM (/dev/kvm)".into(), None)
        }
        (HostOs::Windows, HypervisorKind::WslKvm, true) => PreflightCheck::new(
            name,
            CheckStatus::Ok,
            msg("WSL2 with nested KVM (/dev/kvm)", &[]),
            None,
        ),
        (HostOs::Windows, HypervisorKind::Whpx, true) if f.reims_installed => PreflightCheck::new(
            name,
            CheckStatus::Ok,
            msg("Windows Hypervisor Platform with reims-vgpu", &[]),
            None,
        ),
        (HostOs::Windows, HypervisorKind::Whpx, true) => PreflightCheck::new(
            name,
            CheckStatus::Warn,
            msg("Windows Hypervisor Platform is on, but stock QEMU cannot boot macOS on WHPX", &[]),
            Some(msg("Install reims-vgpu, or enable WSL2 with nested virtualization (`wsl --install`, then `nestedVirtualization=true` in %UserProfile%\\.wslconfig) so Orchard runs QEMU with KVM inside WSL2.", &[])),
        ),
        (HostOs::Windows, _, _) => PreflightCheck::new(
            name,
            CheckStatus::Fail,
            msg("neither Windows Hypervisor Platform nor WSL2 KVM is available", &[]),
            Some(msg("Turn on Intel VT-x or AMD-V (SVM) in the BIOS/UEFI; enable the feature (`dism /online /enable-feature /featurename:HypervisorPlatform /all`, then restart); and make sure the hypervisor starts (`bcdedit /set hypervisorlaunchtype auto`). Or install WSL2 with nested virtualization.", &[])),
        ),
        (_, _, true) => PreflightCheck::new(name, CheckStatus::Ok, format!("{:?}", f.kind), None),
        (_, _, false) => PreflightCheck::new(
            name,
            CheckStatus::Fail,
            msg("no hardware hypervisor found", &[]),
            Some(msg("Orchard needs WHPX/WSL2 KVM on Windows or KVM on Linux.", &[])),
        ),
    }
}

/// Whether this x86 CPU has AVX2. macOS 13 and later panic at their first process without it.
/// `true` on other CPUs, which this check says nothing about.
pub fn host_has_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        true
    }
}

/// The failure for installing macOS 13 or later on a CPU without AVX2.
pub fn check_avx2_with(has_avx2: bool, msg: FormatMessage) -> Option<PreflightCheck> {
    (!has_avx2).then(|| {
        PreflightCheck::new(
            "CPU",
            CheckStatus::Fail,
            msg("this CPU has no AVX2, which macOS 13 and later need to start", &[]),
            Some(msg("Install macOS 12 (`wsm install-os --macos monterey`), or use a PC whose CPU has AVX2.", &[])),
        )
    })
}

/// Whether any check failed (the install must not start without `--force`).
pub fn has_failures(checks: &[PreflightCheck]) -> bool {
    checks.iter().any(|c| c.status == CheckStatus::Fail)
}

/// The nearest existing ancestor of `path` (the file itself may not exist yet).
fn existing_ancestor(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    loop {
        if p.exists() {
            return std::fs::canonicalize(&p).unwrap_or(p);
        }
        if !p.pop() {
            return std::fs::canonicalize(".").unwrap_or_else(|_| PathBuf::from("."));
        }
    }
}

/// Keep native path components so a mount like /mnt/data never matches /mnt/database.
#[cfg(not(windows))]
fn norm(p: &Path) -> PathBuf {
    p.to_path_buf()
}

/// Canonical Windows paths have a verbatim prefix that volume mount points may lack.
#[cfg(windows)]
fn norm(p: &Path) -> PathBuf {
    let path = p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    if let Some(share) = path.strip_prefix(r"\\?\unc\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(&path))
}

/// The mounted volume holding `path`: `(mount point, available bytes)`.
pub fn volume_for(path: &Path) -> Option<(String, u64)> {
    volume_with(path, |d| (d.mount_point().display().to_string(), d.available_space()))
}

fn volume_with<T>(path: &Path, read: impl Fn(&sysinfo::Disk) -> T) -> Option<T> {
    let target = norm(&existing_ancestor(path));
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|d| {
            let m = norm(d.mount_point());
            !m.as_os_str().is_empty() && target.starts_with(&m)
        })
        .max_by_key(|d| d.mount_point().components().count())
        .map(read)
}

/// `(available RAM MiB, committable MiB)`: free RAM, and free RAM plus free swap / page file.
pub fn memory_now() -> (u64, u64) {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let avail = sys.available_memory() / MIB;
    let swap_free = sys.free_swap() / MIB;
    (avail, avail + swap_free)
}

/// The most host memory macOS's graphics take beside macOS's own on a GPU without memory of its
/// own (measured by reims-vgpu).
pub const SHARED_GRAPHICS_MB: u64 = 2560;

/// Whether starting a macOS with `guest_mb` of memory, and `graphics_mb` beside it, leaves the PC
/// less than 2 GiB of the `available_mb` it has free now.
pub fn memory_short_at_start(guest_mb: u64, graphics_mb: u64, available_mb: u64) -> bool {
    available_mb < guest_mb + graphics_mb + 2048
}

/// Linux: whether `/dev/kvm` exists and cannot be opened read-write by this user.
pub fn kvm_permission_denied() -> bool {
    #[cfg(target_os = "linux")]
    {
        let p = Path::new("/dev/kvm");
        p.exists()
            && matches!(
                std::fs::OpenOptions::new().read(true).write(true).open(p),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied
            )
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Linux: the clock source the kernel keeps time by, such as `tsc`.
pub fn clock_source() -> Option<String> {
    let file = "/sys/devices/system/clocksource/clocksource0/current_clocksource";
    let name = std::fs::read_to_string(file).ok()?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Linux: whether KVM may leave the interrupts between virtual CPUs to the CPU itself (AMD's AVIC,
/// Intel's IPI virtualization), such as `kvm_amd avic=Y`. A VM behaves differently then, and only a
/// report shows it (after reims-vgpu).
pub fn kvm_interrupts() -> Option<String> {
    kvm_interrupts_in(std::path::Path::new("/sys/module"))
}

fn kvm_interrupts_in(modules: &std::path::Path) -> Option<String> {
    let found: Vec<String> = [("kvm_amd", "avic"), ("kvm_intel", "enable_ipiv")]
        .iter()
        .filter_map(|(module, name)| {
            let value = std::fs::read_to_string(modules.join(module).join("parameters").join(name)).ok()?;
            Some(format!("{module} {name}={}", value.trim()))
        })
        .collect();
    (!found.is_empty()).then(|| found.join(", "))
}

/// Whether Linux keeps time by a slow timer, which it does when it found the CPU's own clock (TSC)
/// unreliable. KVM then lets the clocks of the virtual CPUs drift apart, and macOS can panic with
/// "Non-monotonic time" (found by reims-vgpu). `kvm-clock` and Hyper-V's clocks are a VM's own.
pub fn clock_is_untrusted(source: &str) -> bool {
    matches!(source, "hpet" | "acpi_pm" | "jiffies" | "refined-jiffies")
}

/// A disk image grows past 4 GiB, the largest file FAT holds: the install would fail midway.
pub fn check_file_system_with(volume: &str, file_system: &str, msg: FormatMessage) -> Option<PreflightCheck> {
    let fat = matches!(
        file_system.to_ascii_lowercase().as_str(),
        "fat" | "fat16" | "fat32" | "vfat" | "msdos"
    );
    fat.then(|| {
        PreflightCheck::new(
            "Disk space",
            CheckStatus::Fail,
            msg("{} is formatted as {}, which cannot hold files larger than 4 GB such as the macOS disk", &[&volume, &file_system]),
            Some(msg("Use a folder on an NTFS drive (Windows) or an ext4, Btrfs or XFS one (Linux).", &[])),
        )
    })
}

/// Run every install preflight check for a disk image at `disk_image` of `disk_gb` GiB, with
/// the recovery files in `recovery_dir` (skip its space when `recovery_cached`).
pub fn install_preflight(
    caps: &HostCapabilities,
    guest_memory_mb: u64,
    disk_image: &Path,
    disk_gb: u32,
    recovery_dir: &Path,
    recovery_cached: bool,
) -> Vec<PreflightCheck> {
    install_preflight_with(caps, guest_memory_mb, disk_image, disk_gb, recovery_dir, recovery_cached, render)
}

/// Format user-facing checks in the CLI language without changing the checks themselves.
pub fn install_preflight_with(
    caps: &HostCapabilities,
    guest_memory_mb: u64,
    disk_image: &Path,
    disk_gb: u32,
    recovery_dir: &Path,
    recovery_cached: bool,
    msg: FormatMessage,
) -> Vec<PreflightCheck> {
    let mut checks = Vec::new();

    checks.extend(
        volume_with(disk_image, |d| {
            (d.mount_point().display().to_string(), d.file_system().to_string_lossy().into_owned())
        })
        .and_then(|(volume, fs)| check_file_system_with(&volume, &fs, msg)),
    );

    let existing = std::fs::metadata(disk_image).map(|m| m.len()).unwrap_or(0);
    let disk_need = disk_bytes_needed(disk_gb, existing);
    let recovery_need = if recovery_cached { 0 } else { RECOVERY_BYTES };
    match (volume_for(disk_image), volume_for(recovery_dir)) {
        (Some((dv, davail)), Some((rv, ravail))) if dv != rv => {
            checks.push(check_disk_space_with(&dv, davail, disk_need, msg));
            if recovery_need > 0 {
                checks.push(check_disk_space_with(&rv, ravail, recovery_need, msg));
            }
        }
        (Some((dv, davail)), _) => {
            checks.push(check_disk_space_with(&dv, davail, disk_need + recovery_need, msg));
        }
        (None, _) => checks.push(PreflightCheck::new(
            "Disk space",
            CheckStatus::Warn,
            msg("could not tell which drive holds {}", &[&disk_image.display()]),
            Some(msg("Make sure about {} GiB are free there.", &[&disk_gb])),
        )),
    }

    let (avail, commit) = memory_now();
    checks.push(check_memory_with(guest_memory_mb, caps.total_memory_mb, avail, commit, msg));

    checks.push(check_hypervisor_with(&HypervisorFacts {
        os: caps.os,
        kind: caps.hypervisor,
        available: caps.hypervisor_available,
        reims_installed: caps.reims_rom_path.is_some(),
        kvm_permission_denied: kvm_permission_denied(),
    }, msg));
    checks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_slow_timers_mean_that_linux_distrusts_the_cpu_clock() {
        for bad in ["hpet", "acpi_pm", "refined-jiffies"] {
            assert!(clock_is_untrusted(bad), "{bad}");
        }
        for good in ["tsc", "kvm-clock", "hyperv_clocksource_tsc_page", "arch_sys_counter"] {
            assert!(!clock_is_untrusted(good), "{good}");
        }
    }

    #[test]
    fn graphics_count_where_they_make_memory_short() {
        assert!(!memory_short_at_start(8192, 0, 10_240));
        assert!(memory_short_at_start(8192, 0, 10_239));
        assert!(memory_short_at_start(8192, SHARED_GRAPHICS_MB, 12_799));
        assert!(!memory_short_at_start(8192, SHARED_GRAPHICS_MB, 12_800));
    }

    #[test]
    fn only_a_cpu_without_avx2_fails() {
        assert_eq!(check_avx2_with(true, render), None);
        let check = check_avx2_with(false, render).unwrap();
        assert_eq!(check.status, CheckStatus::Fail);
        assert!(check.detail.contains("macOS 13") && check.fix.unwrap().contains("monterey"));
    }

    #[test]
    fn fat_volumes_cannot_hold_the_disk() {
        for fs in ["FAT32", "vfat", "FAT"] {
            let c = check_file_system_with("E:", fs, render).unwrap();
            assert_eq!(c.status, CheckStatus::Fail);
        }
        for fs in ["NTFS", "ext4", "exFAT", "ReFS", "btrfs", ""] {
            assert!(check_file_system_with("E:", fs, render).is_none(), "{fs}");
        }
    }

    #[test]
    fn translated_checks_preserve_limits_and_literal_paths() {
        fn localize(key: &str, values: &[&dyn std::fmt::Display]) -> String {
            format!("local/{}", render(key, values))
        }
        let volume = "/media/{}";
        let disk = check_disk_space_with(volume, 5 * GIB, 10 * GIB, localize);
        assert_eq!(disk.status, CheckStatus::Fail);
        assert_eq!(disk.detail, "local//media/{}: 5.0 GiB free, macOS needs 10.0 GiB");
        assert!(disk.fix.unwrap().starts_with("local/Free at least 5.0 GiB on /media/{}"));

        let memory = check_memory_with(8192, 16384, 5000, 7000, localize);
        assert_eq!(memory.status, CheckStatus::Fail);
        assert!(memory.fix.unwrap().starts_with("local/QEMU could not reserve 8704 MiB"));
        assert_eq!(memory.detail, format!("local/{}", check_memory(8192, 16384, 5000, 7000).detail));
    }

    #[test]
    fn disk_space_thresholds() {
        let need = disk_bytes_needed(80, 0);
        assert_eq!(need, 80 * GIB);
        assert_eq!(check_disk_space("C:\\", 50 * GIB, need).status, CheckStatus::Fail);
        assert_eq!(check_disk_space("C:\\", 85 * GIB, need).status, CheckStatus::Warn);
        assert_eq!(check_disk_space("C:\\", 200 * GIB, need).status, CheckStatus::Ok);
        let fail = check_disk_space("C:\\", 50 * GIB, need);
        assert!(fail.fix.unwrap().contains("30.0 GiB"));
        // An image that already holds 70 GiB needs only 10 more.
        assert_eq!(disk_bytes_needed(80, 70 * GIB), 10 * GIB);
        assert_eq!(disk_bytes_needed(80, 90 * GIB), 0);
    }

    #[test]
    fn kvms_interrupt_settings_are_read_where_the_module_is_loaded() {
        let dir = std::env::temp_dir().join(format!("wsm-kvm-modules-{}", std::process::id()));
        assert_eq!(kvm_interrupts_in(&dir), None);
        let set = |module: &str, name: &str, value: &str| {
            let parameters = dir.join(module).join("parameters");
            std::fs::create_dir_all(&parameters).unwrap();
            std::fs::write(parameters.join(name), value).unwrap();
        };
        set("kvm_amd", "npt", "Y\n");
        assert_eq!(kvm_interrupts_in(&dir), None);
        set("kvm_amd", "avic", "Y\n");
        assert_eq!(kvm_interrupts_in(&dir).as_deref(), Some("kvm_amd avic=Y"));
        set("kvm_intel", "enable_ipiv", "N\n");
        assert_eq!(kvm_interrupts_in(&dir).as_deref(), Some("kvm_amd avic=Y, kvm_intel enable_ipiv=N"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn memory_thresholds() {
        // 8 GiB guest on a 16 GiB host with plenty free: ok.
        assert_eq!(check_memory(8192, 16384, 12000, 20000).status, CheckStatus::Ok);
        // Host too small to give 8 GiB and keep 2 GiB.
        assert_eq!(check_memory(8192, 8192, 7000, 9000).status, CheckStatus::Fail);
        // Commit exhausted.
        assert_eq!(check_memory(8192, 16384, 4000, 8000).status, CheckStatus::Fail);
        // Commit fine but RAM busy: pages.
        assert_eq!(check_memory(8192, 16384, 4000, 16000).status, CheckStatus::Warn);
    }

    #[test]
    fn hypervisor_messages() {
        let f = |os, kind, available, reims, perm| HypervisorFacts {
            os,
            kind,
            available,
            reims_installed: reims,
            kvm_permission_denied: perm,
        };
        use CheckStatus::*;
        use HypervisorKind as H;
        assert_eq!(check_hypervisor(&f(HostOs::Linux, H::Kvm, false, false, false)).status, Fail);
        assert_eq!(check_hypervisor(&f(HostOs::Linux, H::Kvm, true, false, true)).status, Fail);
        assert_eq!(check_hypervisor(&f(HostOs::Linux, H::Kvm, true, false, false)).status, Ok);
        assert_eq!(check_hypervisor(&f(HostOs::Windows, H::WslKvm, true, false, false)).status, Ok);
        assert_eq!(check_hypervisor(&f(HostOs::Windows, H::Whpx, true, true, false)).status, Ok);
        assert_eq!(check_hypervisor(&f(HostOs::Windows, H::Whpx, true, false, false)).status, Warn);
        let off = check_hypervisor(&f(HostOs::Windows, H::Whpx, false, false, false));
        assert_eq!(off.status, Fail);
        assert!(off.fix.as_deref().unwrap().contains("hypervisorlaunchtype"));
        assert!(has_failures(&[off]));
    }

    #[test]
    fn mount_matches_only_whole_components() {
        let target = norm(Path::new("/mnt/database/image"));
        assert!(target.starts_with(norm(Path::new("/"))));
        assert!(target.starts_with(norm(Path::new("/mnt/database"))));
        assert!(target.starts_with(norm(Path::new("/mnt/database/image"))));
        assert!(!target.starts_with(norm(Path::new("/mnt/data"))));
    }

    #[cfg(windows)]
    #[test]
    fn canonical_drive_paths_match_mixed_case_mounts() {
        let target = norm(Path::new(r"\\?\C:\Volumes\Store\image"));
        assert!(target.starts_with(norm(Path::new(r"c:\"))));
        assert!(target.starts_with(norm(Path::new("c:/volumes/STORE/"))));
        assert!(!target.starts_with(norm(Path::new("C:/Volumes/St"))));
        assert!(!target.starts_with(norm(Path::new("D:/"))));
    }

    #[cfg(windows)]
    #[test]
    fn canonical_network_path_matches_only_its_own_share() {
        let target = norm(Path::new(r"\\?\UNC\Host\Share\image"));
        assert!(target.starts_with(norm(Path::new(r"\\host\share"))));
        assert!(!target.starts_with(norm(Path::new(r"\\host\sha"))));
    }

    #[cfg(unix)]
    #[test]
    fn backslash_is_not_a_unix_path_separator() {
        let target = norm(Path::new(r"/mnt/data\backup/image"));
        assert!(!target.starts_with(norm(Path::new("/mnt/data"))));
    }

    #[test]
    fn missing_relative_image_uses_the_current_volume() {
        let image = Path::new("wsm-preflight-nonexistent-relative-image.qcow2");
        assert_eq!(existing_ancestor(image), std::fs::canonicalize(".").unwrap());
    }

    #[test]
    fn finds_a_volume_for_a_path_that_does_not_exist_yet() {
        let p = std::env::temp_dir().join("wsm-preflight-missing").join("macos.qcow2");
        // Some sandboxes list no disks at all; then there is nothing to assert.
        if let Some((mount, _)) = volume_for(&p) {
            assert!(!mount.is_empty());
        }
    }
}
