//! Host preflight for `wsm install-os`: check free disk space, memory, and the hypervisor
//! before anything is downloaded, so a host that cannot run macOS fails in seconds with a
//! clear fix instead of after a long download. The checks follow WSM's setup preflight
//! (free space, commit memory, hypervisor), reimplemented for Orchard.

use std::path::{Path, PathBuf};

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
    let detail = format!("{volume}: {} free, macOS needs {}", gib(available), gib(needed));
    if available < needed {
        PreflightCheck::new(
            "Disk space",
            CheckStatus::Fail,
            detail,
            Some(format!(
                "Free at least {} on {volume}, or put the disk on a larger drive with `wsm setup --disk-image <path>` (or a smaller `--disk-gb`, 64 minimum).",
                gib(needed - available)
            )),
        )
    } else if available - needed < HEADROOM_BYTES {
        PreflightCheck::new(
            "Disk space",
            CheckStatus::Warn,
            detail,
            Some(format!(
                "Only {} would be left on {volume} once the macOS disk is full; Windows/Linux and app installs inside macOS need room too.",
                gib(available - needed)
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
    let need = guest_mb + QEMU_OVERHEAD_MB;
    let detail = format!(
        "macOS gets {guest_mb} MiB; host has {total_mb} MiB, {available_mb} MiB free, {commit_available_mb} MiB committable"
    );
    // The host must keep at least 2 GiB for itself.
    if total_mb < need + 2048 {
        return PreflightCheck::new(
            "Memory",
            CheckStatus::Fail,
            detail,
            Some(format!(
                "This host has too little RAM for {guest_mb} MiB of macOS. Lower it with `wsm resources --memory <MiB>` (4096 minimum) or set [vm] memory_mb."
            )),
        );
    }
    if commit_available_mb < need {
        return PreflightCheck::new(
            "Memory",
            CheckStatus::Fail,
            detail,
            Some(format!(
                "QEMU could not reserve {need} MiB right now. Close programs, enlarge the page file (Windows) or swap (Linux), or lower [vm] memory_mb."
            )),
        );
    }
    if available_mb < need {
        return PreflightCheck::new(
            "Memory",
            CheckStatus::Warn,
            detail,
            Some("Less RAM is free than macOS will use, so the host will page. Close programs for a faster install.".into()),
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
    let name = "Hypervisor";
    match (f.os, f.kind, f.available) {
        (HostOs::Linux, _, false) => PreflightCheck::new(
            name,
            CheckStatus::Fail,
            "/dev/kvm is missing".into(),
            Some("Turn on Intel VT-x or AMD-V (SVM) in the BIOS/UEFI and load KVM (`sudo modprobe kvm_intel` or `kvm_amd`). In a VM, enable nested virtualization.".into()),
        ),
        (HostOs::Linux, _, true) if f.kvm_permission_denied => PreflightCheck::new(
            name,
            CheckStatus::Fail,
            "/dev/kvm exists but this user cannot open it".into(),
            Some("Add yourself to the kvm group (`sudo usermod -aG kvm $USER`), then sign out and in again.".into()),
        ),
        (HostOs::Linux, _, true) => {
            PreflightCheck::new(name, CheckStatus::Ok, "KVM (/dev/kvm)".into(), None)
        }
        (HostOs::Windows, HypervisorKind::WslKvm, true) => PreflightCheck::new(
            name,
            CheckStatus::Ok,
            "WSL2 with nested KVM (/dev/kvm)".into(),
            None,
        ),
        (HostOs::Windows, HypervisorKind::Whpx, true) if f.reims_installed => PreflightCheck::new(
            name,
            CheckStatus::Ok,
            "Windows Hypervisor Platform with reims-vgpu".into(),
            None,
        ),
        (HostOs::Windows, HypervisorKind::Whpx, true) => PreflightCheck::new(
            name,
            CheckStatus::Warn,
            "Windows Hypervisor Platform is on, but stock QEMU cannot boot macOS on WHPX".into(),
            Some("Install reims-vgpu, or enable WSL2 with nested virtualization (`wsl --install`, then `nestedVirtualization=true` in %UserProfile%\\.wslconfig) so Orchard runs QEMU with KVM inside WSL2.".into()),
        ),
        (HostOs::Windows, _, _) => PreflightCheck::new(
            name,
            CheckStatus::Fail,
            "neither Windows Hypervisor Platform nor WSL2 KVM is available".into(),
            Some("Turn on Intel VT-x or AMD-V (SVM) in the BIOS/UEFI; enable the feature (`dism /online /enable-feature /featurename:HypervisorPlatform /all`, then restart); and make sure the hypervisor starts (`bcdedit /set hypervisorlaunchtype auto`). Or install WSL2 with nested virtualization.".into()),
        ),
        (_, _, true) => PreflightCheck::new(name, CheckStatus::Ok, format!("{:?}", f.kind), None),
        (_, _, false) => PreflightCheck::new(
            name,
            CheckStatus::Fail,
            "no hardware hypervisor found".into(),
            Some("Orchard needs WHPX/WSL2 KVM on Windows or KVM on Linux.".into()),
        ),
    }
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
            return PathBuf::from(".");
        }
    }
}

/// Normalize a path for mount-point prefix matching (no `\\?\` prefix, `/` separators,
/// case-insensitive on Windows).
fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/").unwrap_or(&s).to_string();
    if cfg!(windows) { s.to_ascii_lowercase() } else { s }
}

/// The mounted volume holding `path`: `(mount point, available bytes)`.
pub fn volume_for(path: &Path) -> Option<(String, u64)> {
    let target = norm(&existing_ancestor(path));
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|d| {
            let m = norm(d.mount_point());
            target.starts_with(&m)
        })
        .max_by_key(|d| norm(d.mount_point()).len())
        .map(|d| (d.mount_point().display().to_string(), d.available_space()))
}

/// `(available RAM MiB, committable MiB)`: free RAM, and free RAM plus free swap / page file.
pub fn memory_now() -> (u64, u64) {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let avail = sys.available_memory() / MIB;
    let swap_free = sys.free_swap() / MIB;
    (avail, avail + swap_free)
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
    let mut checks = Vec::new();

    let existing = std::fs::metadata(disk_image).map(|m| m.len()).unwrap_or(0);
    let disk_need = disk_bytes_needed(disk_gb, existing);
    let recovery_need = if recovery_cached { 0 } else { RECOVERY_BYTES };
    match (volume_for(disk_image), volume_for(recovery_dir)) {
        (Some((dv, davail)), Some((rv, ravail))) if dv != rv => {
            checks.push(check_disk_space(&dv, davail, disk_need));
            if recovery_need > 0 {
                checks.push(check_disk_space(&rv, ravail, recovery_need));
            }
        }
        (Some((dv, davail)), _) => {
            checks.push(check_disk_space(&dv, davail, disk_need + recovery_need));
        }
        (None, _) => checks.push(PreflightCheck::new(
            "Disk space",
            CheckStatus::Warn,
            format!("could not tell which drive holds {}", disk_image.display()),
            Some(format!("Make sure about {disk_gb} GiB are free there.")),
        )),
    }

    let (avail, commit) = memory_now();
    checks.push(check_memory(guest_memory_mb, caps.total_memory_mb, avail, commit));

    checks.push(check_hypervisor(&HypervisorFacts {
        os: caps.os,
        kind: caps.hypervisor,
        available: caps.hypervisor_available,
        reims_installed: caps.reims_rom_path.is_some(),
        kvm_permission_denied: kvm_permission_denied(),
    }));
    checks
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn finds_a_volume_for_a_path_that_does_not_exist_yet() {
        let p = std::env::temp_dir().join("wsm-preflight-missing").join("macos.qcow2");
        // Some sandboxes list no disks at all; then there is nothing to assert.
        if let Some((mount, _)) = volume_for(&p) {
            assert!(!mount.is_empty());
        }
    }
}
