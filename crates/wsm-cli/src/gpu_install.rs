//! `wsm gpu install`: give macOS a real Metal GPU through reims-vgpu
//! (<https://github.com/steelbrain/reims-vgpu>), which runs it on any host GPU with a Vulkan 1.3
//! driver (NVIDIA, AMD, Intel) on Windows (WHPX) and Linux (KVM).
//!
//! reims-vgpu is built and installed by its own installer. This command copies what Orchard
//! needs from that install into Orchard's runtime folder ([`WsmConfig::reims_runtime_dir`]), so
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
use wsm_core::config::WsmConfig;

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
        None => home().context("no home folder")?.join("reims-vgpu"),
    };
    if !tree.join("firmware").join("prebuilt").join("ReimsGraphics.rom").is_file() {
        bail!(
            "{}",
            tr!(
                "reims-vgpu was not found at {}. Install it first (https://reims-vgpu.com/docs/), or pass --from with its folder.",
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

/// Whether the QEMU at `exe` has reims-vgpu's device.
fn has_device(exe: &Path) -> Result<bool> {
    let out = Command::new(exe)
        .args(["-device", "help"])
        .output()
        .with_context(|| tr!("could not run {}", exe.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.contains(&format!("\"{DEVICE}\"")))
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
    let staging = dst.with_extension("new");
    let old = dst.with_extension("old");
    let _ = std::fs::remove_dir_all(&staging);
    copy_tree(src, &staging)?;
    let _ = std::fs::remove_dir_all(&old);
    if dst.exists() {
        std::fs::rename(dst, &old).with_context(|| {
            tr!("could not replace {} (is macOS still running? Run `wsm shutdown` first)", dst.display())
        })?;
    }
    std::fs::rename(&staging, dst)?;
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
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
    running: bool,
) -> Result<()> {
    if running {
        bail!("{}", tr!("macOS is running. Run `wsm shutdown`, then try again."));
    }
    if config.uses_macos27() {
        bail!("{}", tr!("the macOS 27 build manages its own boot images; reims-vgpu is not set up for it here."));
    }
    let tree = find_tree(from)?;
    let qemu_dir = find_qemu(qemu)?;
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
        let _ = std::fs::remove_dir_all(&base);
    }
}
