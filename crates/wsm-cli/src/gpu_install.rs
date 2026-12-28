//! `wsm gpu install`: give macOS a real Metal GPU through reims-vgpu
//! (<https://github.com/steelbrain/reims-vgpu>), which runs it on any host GPU with a Vulkan 1.3
//! driver (NVIDIA, AMD, Intel) on Windows (WHPX) and Linux (KVM).
//!
//! reims-vgpu is built and installed by its own installer, or `--download` fetches one of its
//! ready-built releases ([`wsm_integration::reims_release`]). This command copies what Orchard
//! needs from that into Orchard's runtime folder ([`WsmConfig::reims_runtime_dir`]), so
//! an update of reims-vgpu never changes a VM under Orchard's feet:
//! - its QEMU (`reims-ctl/qemu/current` in the user's data folder), checked for the
//!   `reims-graphics-pci` device;
//! - the device's option ROM (`firmware/prebuilt/ReimsGraphics.rom` in its tree);
//! - the guest's kexts (`guest/prebuilt` in its tree, [`wsm_integration::guest_kexts`]).
//!
//! It then points `[vm]` at them and rebuilds the OpenCore image with the kexts, keeping the
//! Mac's identity, so macOS boots with the GPU driver loaded. `--remove` undoes all of it.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use wsm_core::config::{WsmConfig, rename_held};

/// The device reims-vgpu's QEMU must have.
const DEVICE: &str = "reims-graphics-pci";

fn qemu_exe() -> &'static str {
    if cfg!(windows) { "qemu-system-x86_64.exe" } else { "qemu-system-x86_64" }
}

fn home() -> Option<PathBuf> {
    directories::UserDirs::new().map(|u| u.home_dir().to_path_buf())
}

/// reims-vgpu's source tree: `--from`, else `~/reims-vgpu`, where its installer clones it.
fn find_tree(from: Option<PathBuf>) -> Result<PathBuf> {
    let tree = match from {
        Some(p) => p,
        None => {
            let tree = home().context("no home folder")?.join("reims-vgpu");
            // Its Windows installer clones to the drive's root when the user folder has a space.
            let root = PathBuf::from(r"C:\reims-vgpu");
            if cfg!(windows) && !tree.is_dir() && root.is_dir() { root } else { tree }
        }
    };
    if !tree.join("firmware").join("prebuilt").join("ReimsGraphics.rom").is_file() {
        bail!(
            "{}",
            tr!(
                "reims-vgpu was not found at {}. Run `wsm gpu install --download` to get a ready-built release, install it yourself (https://reims-vgpu.com/docs/), or pass --from with its folder.",
                tree.display()
            )
        );
    }
    Ok(tree)
}

/// reims-vgpu's installed QEMU folder: `--qemu`, else `reims-ctl/qemu/current` in
/// `XDG_DATA_HOME` or `~/.local/share` (where reims-vgpu's installer puts it on every host).
fn find_qemu(qemu: Option<PathBuf>) -> Result<PathBuf> {
    let candidates: Vec<PathBuf> = match qemu {
        Some(p) => vec![p],
        None => {
            let mut v = Vec::new();
            if let Some(x) = std::env::var_os("REIMS_CTL_DATA_DIR") {
                v.push(PathBuf::from(x).join("qemu").join("current"));
            }
            if let Some(x) = std::env::var_os("XDG_DATA_HOME") {
                v.push(PathBuf::from(x).join("reims-ctl").join("qemu").join("current"));
            }
            if let Some(h) = home() {
                v.push(h.join(".local").join("share").join("reims-ctl").join("qemu").join("current"));
            }
            v
        }
    };
    for c in &candidates {
        // A folder whose bin holds QEMU, or QEMU's own path.
        let dir = if c.is_file() { c.parent().and_then(Path::parent).map(Path::to_path_buf) } else { Some(c.clone()) };
        if let Some(d) = dir
            && d.join("bin").join(qemu_exe()).is_file()
        {
            // Resolve the `current` link, without Windows' `\\?\` prefix.
            let real = std::fs::canonicalize(&d).unwrap_or(d);
            let s = real.to_string_lossy();
            return Ok(s.strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or_else(|| real.clone()));
        }
    }
    bail!(
        "{}",
        tr!(
            "reims-vgpu's QEMU was not found (looked in {}). Finish reims-vgpu's install, or pass --qemu with the folder that holds bin/{}.",
            candidates.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
            qemu_exe()
        )
    );
}

/// Whether the QEMU at `exe` has reims-vgpu's device. An error where QEMU does not start, as on a
/// Linux that lacks a library of a ready-built release.
fn has_device(exe: &Path) -> Result<bool> {
    let out = Command::new(exe)
        .args(["-device", "help"])
        .output()
        .with_context(|| tr!("could not run {}", exe.display()))?;
    let found = String::from_utf8_lossy(&out.stdout).contains(&format!("\"{DEVICE}\""));
    if !found && !out.status.success() {
        bail!("{}", start_failure(exe, &String::from_utf8_lossy(&out.stderr), &out.status.to_string()));
    }
    Ok(found)
}

/// Why the QEMU at `exe` did not start, from its last words `said`, and what helps. Windows says
/// nothing of a missing DLL, so its exit `status` stands in.
fn start_failure(exe: &Path, said: &str, status: &str) -> String {
    let said = said.trim();
    let why = tr!("{} does not start: {}", exe.display(), if said.is_empty() { status } else { said });
    // The words of glibc's dynamic loader, which it does not translate this early.
    let missing = said
        .split_once("error while loading shared libraries: ")
        .and_then(|(_, rest)| rest.split_once(": cannot open shared object file"))
        .map(|(library, _)| library);
    if let Some(library) = missing {
        format!("{why}\n{}", tr!("Install the package that contains {}, then try again.", library))
    } else if said.contains(": undefined symbol: ") || (said.contains(": version `") && said.contains("' not found")) {
        format!("{why}\n{}", tr!("This Linux has older libraries than this reims-vgpu needs. Update it, or build reims-vgpu on this PC (https://reims-vgpu.com/docs/) and run `wsm gpu install`."))
    } else {
        why
    }
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from).with_context(|| format!("failed to read {}", from.display()))? {
        let e = e?;
        let src = e.path();
        let dst = to.join(e.file_name());
        // Follow links: the install's `current` is one, and its files are what QEMU runs.
        let meta = std::fs::metadata(&src)?;
        if meta.is_dir() {
            copy_tree(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).with_context(|| format!("failed to copy {}", src.display()))?;
        }
    }
    Ok(())
}

/// Replace `dst` with a copy of `src`, through a sibling folder, so a failed copy leaves the
/// old one in place.
fn replace_dir(src: &Path, dst: &Path) -> Result<()> {
    replace_dir_with(src, dst, rename_held)
}

fn replace_dir_with(src: &Path, dst: &Path, rename: impl Fn(&Path, &Path) -> std::io::Result<()>) -> Result<()> {
    let staging = dst.with_extension("new");
    let old = dst.with_extension("old");
    // A run that was cut off between the two moves below.
    if !dst.exists() && old.exists() {
        rename(&old, dst)?;
    }
    let _ = std::fs::remove_dir_all(&staging);
    copy_tree(src, &staging)?;
    let _ = std::fs::remove_dir_all(&old);
    let replaces = dst.exists();
    if replaces {
        rename(dst, &old).with_context(|| {
            tr!("could not replace {} (is macOS still running, or another program using a file in it? Run `wsm shutdown` first)", dst.display())
        })?;
    }
    if let Err(e) = rename(&staging, dst) {
        if replaces && rename(&old, dst).is_err() {
            bail!("{}", tr!("could not put the new files at {}: {}. The previous ones are in {}: run the command again to bring them back.", dst.display(), e, old.display()));
        }
        let _ = std::fs::remove_dir_all(&staging);
        bail!("{}", tr!("could not put the new files at {}: {}. Another program, often antivirus, may still read them. Nothing was replaced: try again.", dst.display(), e));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// QEMU inside a ready-built reims-vgpu release, next to its `firmware` and `guest` folders.
fn bundled_qemu(tree: &Path) -> Option<PathBuf> {
    let dir = tree.join("qemu");
    dir.join("bin").join(qemu_exe()).is_file().then_some(dir)
}

/// Download the newest ready-built release with the low-latency encoder (weekly, or `nightly`) into `dir` and return
/// its unpacked folder.
async fn download_release(dir: &Path, nightly: bool) -> Result<PathBuf> {
    use wsm_integration::reims_release;
    let (release, asset) = reims_release::find(nightly).await?;
    println!(
        "{}",
        tr!("Downloading reims-vgpu {} ({} MiB) from {}...", release.tag_name, asset.size >> 20, "github.com/steelbrain/reims-vgpu")
    );
    // The archive, its unpacked files and Orchard's copy of them.
    let need = asset.size * 10;
    if let Some((vol, free)) = wsm_core::preflight::volume_for(dir)
        && free < need
    {
        bail!("{}", tr!("not enough space on {}: {} MiB needed, {} MiB free", vol, need >> 20, free >> 20));
    }
    let shown = std::cell::Cell::new(0);
    reims_release::fetch(&asset, dir, |done, total| {
        let step = done * 10 / total.max(1);
        if step > shown.replace(step) {
            println!("      {:>3}%  {} / {} MiB", step * 10, done >> 20, total >> 20);
        }
    })
    .await
}

/// Whether macOS surely gets the low-latency H.264 encoder that ChatGPT Skydive and video calls
/// open, and what it depends on. `None` when macOS does not run on reims-vgpu.
pub fn low_latency_status(config: &WsmConfig, gpu_vendor: Option<u32>) -> Option<(bool, &'static str)> {
    let kexts = config.reims_guest_kexts()?;
    // <qemu folder>/bin/qemu-system-x86_64
    let qemu = config.vm.qemu_binary.as_deref()?.parent()?.parent()?;
    Some(low_latency_with(gpu_vendor, wsm_integration::reims_release::has_low_latency_encoder(qemu, &kexts)))
}

/// `has_encoder`: this reims-vgpu has the encoder for NVIDIA GPUs. For the others it came later,
/// and only where the GPU's driver encodes H.264 (Linux) or passes reims-vgpu's trial (Windows).
fn low_latency_with(gpu_vendor: Option<u32>, has_encoder: bool) -> (bool, &'static str) {
    const NVIDIA: u32 = 0x10de;
    if !has_encoder {
        (false, tr!("not available: this reims-vgpu is too old. Run `wsm gpu install --download`"))
    } else if gpu_vendor == Some(NVIDIA) {
        (true, tr!("offered to macOS 26 through NVENC, and to macOS 12 to 15 by reims-vgpu of 2026-12-28 or later (test it with `wsm gpu encoder`)"))
    } else {
        (false, tr!("depends on your GPU's driver, and needs reims-vgpu of 2026-12-28 or later (test it with `wsm gpu encoder`)"))
    }
}

/// reims-vgpu's QEMU refuses Linux before 7.2, where huge guest pages reach the GPU malformed.
fn kernel_too_old(release: &str) -> bool {
    let mut v = release.trim().split(|c: char| !c.is_ascii_digit()).map(|n| n.parse::<u32>().ok());
    matches!((v.next().flatten(), v.next().flatten()), (Some(major), Some(minor)) if (major, minor) < (7, 2))
}

fn is_wsl_path(p: &Path) -> bool {
    let s = p.to_string_lossy().to_ascii_lowercase();
    s.starts_with(r"\\wsl.localhost\") || s.starts_with(r"\\wsl$\")
}

/// Keep one copy of the OpenCore image as it was before the first install, beside it.
fn back_up_opencore(image: &Path) {
    if !image.is_file() {
        return;
    }
    let backup = image.with_extension("pre-reims.img");
    if !backup.exists() && std::fs::copy(image, &backup).is_ok() {
        println!("{}", tr!("  Kept the previous boot image as {}", backup.display()));
    }
}

pub async fn install(
    config: &mut WsmConfig,
    cfg_path: &Path,
    from: Option<PathBuf>,
    qemu: Option<PathBuf>,
    // Download a release; `Some(true)`: the newest nightly.
    download: Option<bool>,
    running: bool,
) -> Result<()> {
    if running {
        bail!("{}", tr!("macOS is running. Run `wsm shutdown`, then try again."));
    }
    if config.uses_macos27() {
        bail!("{}", tr!("the macOS 27 build manages its own boot images; reims-vgpu is not set up for it here."));
    }
    let downloads = wsm_core::default_data_dir().join("cache").join("reims-vgpu");
    let tree = if let Some(nightly) = download { download_release(&downloads, nightly).await? } else { find_tree(from)? };
    let qemu_dir = find_qemu(qemu.or_else(|| bundled_qemu(&tree)))?;
    let qemu_bin = qemu_dir.join("bin").join(qemu_exe());
    println!("{}", tr!("reims-vgpu source: {}", tree.display()));
    println!("{}", tr!("reims-vgpu QEMU:   {}", qemu_dir.display()));
    if !has_device(&qemu_bin)? {
        bail!("{}", tr!("{} has no {} device: it is not reims-vgpu's QEMU.", qemu_bin.display(), DEVICE));
    }
    // Check the kexts before anything changes.
    let kext_src = tree.join("guest").join("prebuilt");
    wsm_integration::guest_kexts::read_set(&kext_src)?;

    let rt = config.reims_runtime_dir();
    std::fs::create_dir_all(rt.join("firmware"))?;
    println!("{}", tr!("Copying reims-vgpu into {}...", rt.display()));
    replace_dir(&qemu_dir, &rt.join("qemu"))?;
    let rom = rt.join("firmware").join("ReimsGraphics.rom");
    std::fs::copy(tree.join("firmware").join("prebuilt").join("ReimsGraphics.rom"), &rom)?;
    let kexts = wsm_integration::guest_kexts::copy_set(&kext_src, &rt.join("guest"))?;
    let installed_qemu = rt.join("qemu").join("bin").join(qemu_exe());
    if !has_device(&installed_qemu)? {
        bail!("{}", tr!("the copied QEMU at {} does not start; check the folder and try again.", installed_qemu.display()));
    }

    config.vm.qemu_binary = Some(installed_qemu);
    config.vm.reims_rom = Some(rom);
    // QEMU's own UEFI firmware, when the stock one it pointed at is gone.
    let edk2 = rt.join("qemu").join("share").join("edk2-x86_64-code.fd");
    if !config.vm.ovmf_code.is_file() && edk2.is_file() {
        config.vm.ovmf_code = edk2;
    }
    back_up_opencore(&config.vm.opencore_image);
    println!("{}", tr!("Rebuilding the OpenCore boot image with {} reims-vgpu kexts (same Mac identity)...", kexts.len()));
    crate::provision_opencore(config, true).await?;
    config.save(cfg_path)?;
    if download.is_some() {
        let _ = std::fs::remove_dir_all(&downloads);
    }

    if let Ok(release) = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        && kernel_too_old(&release)
    {
        println!("{}", tr!("Warning: reims-vgpu needs Linux 7.2 or newer, and this PC runs {}. macOS may not start with the GPU until you update the kernel.", release.trim()));
    }
    println!("{}", tr!("reims-vgpu is installed. macOS starts with a Metal GPU on the host's graphics card."));
    if cfg!(windows) && !wsm_core::capabilities::whpx_usable() {
        println!(
            "{}",
            tr!("Next: turn on the Windows Hypervisor Platform (run in an administrator PowerShell: Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform -All), then restart Windows.")
        );
    }
    if is_wsl_path(&config.vm.disk_image) {
        println!(
            "{}",
            tr!(
                "Note: the macOS disk is inside WSL ({}). reims-vgpu runs on Windows, so copy the disk to a Windows folder and set disk_image in {} to the copy before you start macOS.",
                config.vm.disk_image.display(),
                cfg_path.display()
            )
        );
    }
    println!("{}", tr!("Check it with `wsm gpu info`, then start macOS with `wsm start`."));
    Ok(())
}

pub async fn remove(config: &mut WsmConfig, cfg_path: &Path, running: bool) -> Result<()> {
    if running {
        bail!("{}", tr!("macOS is running. Run `wsm shutdown`, then try again."));
    }
    let rt = config.reims_runtime_dir();
    config.vm.qemu_binary = config.vm.qemu_binary.take().filter(|q| !q.starts_with(&rt));
    config.vm.reims_rom = None;
    if config.vm.ovmf_code.starts_with(&rt) {
        let stock = WsmConfig::default().vm.ovmf_code;
        config.vm.ovmf_code = stock;
    }
    if !config.uses_macos27() {
        println!("{}", tr!("Rebuilding the OpenCore boot image without reims-vgpu's kexts..."));
        crate::provision_opencore(config, true).await?;
    }
    config.save(cfg_path)?;
    if rt.exists() {
        std::fs::remove_dir_all(&rt).with_context(|| tr!("could not remove {}", rt.display()))?;
    }
    println!("{}", tr!("reims-vgpu is removed from Orchard. macOS starts with basic graphics again."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_wsl_disks() {
        assert!(is_wsl_path(Path::new(r"\\wsl.localhost\Orchard\var\lib\orchard\macos.qcow2")));
        assert!(is_wsl_path(Path::new(r"\\WSL$\Orchard\x.qcow2")));
        assert!(!is_wsl_path(Path::new(r"C:\Users\me\macos.qcow2")));
    }

    #[test]
    fn knows_kernels_reims_vgpu_refuses() {
        assert!(kernel_too_old("6.6.87.2-microsoft-standard-WSL2"));
        assert!(kernel_too_old("7.1.9-arch1-1\n"));
        assert!(!kernel_too_old("7.2.0"));
        assert!(!kernel_too_old("8.0-rc1"));
        assert!(!kernel_too_old("unknown"));
    }

    #[test]
    fn promises_the_low_latency_encoder_only_on_nvidia() {
        let (nvidia, amd, intel) = (Some(0x10de), Some(0x1002), Some(0x8086));
        for vendor in [nvidia, amd, intel, None] {
            let (sure, why) = low_latency_with(vendor, false);
            assert!(!sure && why.contains("too old"), "{why}");
        }
        let (sure, why) = low_latency_with(nvidia, true);
        assert!(sure && why.contains("NVENC"), "{why}");
        for vendor in [amd, intel, None] {
            let (sure, why) = low_latency_with(vendor, true);
            assert!(!sure && why.contains("driver") && !why.contains("not available"), "{why}");
        }
    }

    #[test]
    fn says_why_qemu_does_not_start() {
        let exe = Path::new("qemu");
        let gone = "qemu: error while loading shared libraries: libfdt.so.1: cannot open shared object file: No such file or directory\n";
        let text = start_failure(exe, gone, "exit status: 127");
        assert!(text.contains(gone.trim()), "{text}");
        assert!(text.contains("the package that contains libfdt.so.1,"), "{text}");
        for old in [
            "qemu: /lib/x86_64-linux-gnu/libc.so.6: version `GLIBC_2.41' not found (required by qemu)",
            "qemu: symbol lookup error: qemu: undefined symbol: g_variant_builder_init_static",
        ] {
            let text = start_failure(exe, old, "exit status: 1");
            assert!(text.contains(old) && text.contains("older libraries"), "{text}");
        }
        assert_eq!(start_failure(exe, " ", "exit code: 0xc0000135"), "qemu does not start: exit code: 0xc0000135");
    }

    #[cfg(unix)]
    #[test]
    fn a_qemu_that_does_not_start_is_not_taken_for_another_one() {
        // `false` fails without a word, `echo` starts and has no such device.
        assert!(has_device(Path::new("false")).unwrap_err().to_string().contains("does not start"));
        assert!(!has_device(Path::new("echo")).unwrap());
    }

    #[test]
    fn uses_the_qemu_inside_a_release() {
        let base = std::env::temp_dir().join(format!("wsm-gpu-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("qemu").join("bin")).unwrap();
        assert_eq!(bundled_qemu(&base), None);
        std::fs::write(base.join("qemu").join("bin").join(qemu_exe()), b"x").unwrap();
        assert_eq!(bundled_qemu(&base), Some(base.join("qemu")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn replaces_a_folder_whole() {
        let base = std::env::temp_dir().join(format!("wsm-gpu-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::write(src.join("bin").join("q"), b"new").unwrap();
        let dst = base.join("qemu");
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("stale"), b"old").unwrap();
        replace_dir(&src, &dst).unwrap();
        assert_eq!(std::fs::read(dst.join("bin").join("q")).unwrap(), b"new");
        assert!(!dst.join("stale").exists());
        assert!(!base.join("qemu.new").exists() && !base.join("qemu.old").exists());

        // The new folder cannot be moved: the one in place stays.
        std::fs::write(src.join("bin").join("q"), b"newer").unwrap();
        let held = |from: &Path, to: &Path| {
            if from.ends_with("qemu.new") { Err(std::io::Error::other("held")) } else { std::fs::rename(from, to) }
        };
        let err = replace_dir_with(&src, &dst, held).unwrap_err().to_string();
        assert!(err.contains("held"), "{err}");
        assert_eq!(std::fs::read(dst.join("bin").join("q")).unwrap(), b"new");
        assert!(!base.join("qemu.new").exists() && !base.join("qemu.old").exists());

        // Nor can the old one be moved back. The next run does it, even if it cannot copy.
        let stuck = |from: &Path, to: &Path| {
            if to.ends_with("qemu") { Err(std::io::Error::other("held")) } else { std::fs::rename(from, to) }
        };
        let err = replace_dir_with(&src, &dst, stuck).unwrap_err().to_string();
        assert!(err.contains("qemu.old") && !dst.exists(), "{err}");
        assert!(replace_dir(&base.join("missing"), &dst).is_err());
        assert_eq!(std::fs::read(dst.join("bin").join("q")).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&base);
    }
}
