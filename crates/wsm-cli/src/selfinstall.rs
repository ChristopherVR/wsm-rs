//! `wsm self install` / `wsm self uninstall`: install the `wsm` you downloaded without a script.
//!
//! Copies this `wsm` (and `wsmd` when it sits next to it) into the per-user install folder,
//! puts that folder on the user's PATH, and on Windows installs the official QEMU for Windows
//! with winget when no QEMU is found. Orchard does not redistribute QEMU. Running `wsm.exe` by
//! double-clicking it in Explorer runs the same steps.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

const DOCS_INSTALL: &str = "https://christophervr.github.io/wsm-rs/install/install/";

/// The per-user folder `wsm self install` installs into (the same folder the installer
/// scripts use): `%LOCALAPPDATA%\wsm-rs\bin` on Windows, `~/.local/bin` on Linux.
pub fn default_install_dir() -> Result<PathBuf> {
    if cfg!(windows) {
        let base = std::env::var_os("LOCALAPPDATA").context(crate::i18n::translate("LOCALAPPDATA is not set"))?;
        Ok(PathBuf::from(base).join("wsm-rs").join("bin"))
    } else {
        let home = std::env::var_os("HOME").context(crate::i18n::translate("HOME is not set"))?;
        Ok(PathBuf::from(home).join(".local").join("bin"))
    }
}

fn exe_name(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

/// Files copied next to `wsm` when they are present beside the running executable.
const COMPANION_FILES: &[&str] = &[
    "README.md",
    "LICENSE-APACHE",
    "LICENSE-MIT",
    "THIRD_PARTY_NOTICES.md",
];

pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// `wsm self install`.
pub fn install(dir: Option<PathBuf>, no_qemu: bool) -> Result<()> {
    let dir = match dir {
        Some(d) => d,
        None => default_install_dir()?,
    };
    let exe = std::env::current_exe().context(crate::i18n::translate("cannot find the running wsm executable"))?;
    let src_dir = exe.parent().context(crate::i18n::translate("wsm has no parent folder"))?.to_path_buf();
    println!("{}", tr!("Installing Orchard (wsm {}) to {}", env!("CARGO_PKG_VERSION"), dir.display()));
    std::fs::create_dir_all(&dir).with_context(|| tr!("cannot create {}", dir.display()))?;

    if same_dir(&src_dir, &dir) {
        println!("{}", tr!("  wsm is already in {}", dir.display()));
    } else {
        let mut files = vec![exe_name("wsm"), exe_name("wsmd")];
        if cfg!(windows) {
            files.extend(COMPANION_FILES.iter().map(|s| s.to_string()));
        }
        for name in files {
            let from = if name == exe_name("wsm") { exe.clone() } else { src_dir.join(&name) };
            if !from.is_file() {
                continue;
            }
            let to = dir.join(&name);
            copy_replacing(&from, &to)?;
            println!("{}", tr!("  copied {}", name));
        }
    }

    add_to_user_path(&dir)?;
    if cfg!(windows) {
        ensure_qemu_windows(no_qemu);
        check_windows_runtime();
    } else {
        check_linux_packages();
    }

    println!();
    println!("{}", crate::i18n::translate("Orchard is installed."));
    println!("{}", crate::i18n::translate("Next steps (in a new terminal):"));
    println!("{}", crate::i18n::translate("  1. wsm doctor        check that this machine is ready"));
    println!("{}", crate::i18n::translate("  2. wsm install-os    download and install macOS from Apple"));
    println!("{}", crate::i18n::translate("  3. wsm run safari    open a macOS app as a window on your desktop"));
    println!("{}", tr!("Guide: {}", DOCS_INSTALL));
    Ok(())
}

/// Replace `to` with `from`. A running `wsm.exe`/`wsmd.exe` cannot be overwritten on Windows,
/// but it can be renamed, so move the old file aside first.
fn copy_replacing(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        let old = to.with_extension("old");
        let _ = std::fs::remove_file(&old);
        if std::fs::rename(to, &old).is_err() {
            std::fs::remove_file(to).with_context(|| {
                tr!("cannot replace {} (is wsm or wsmd running? Run `wsm --shutdown` first)", to.display())
            })?;
        }
    }
    std::fs::copy(from, to)
        .with_context(|| tr!("cannot copy {} to {}", from.display(), to.display()))?;
    Ok(())
}

/// Remove the launchers (and on Windows the file associations) Orchard made for the install in
/// `dir`. Those of another copy of `wsm` stay.
#[cfg(windows)]
fn remove_launchers(dir: &Path) {
    use wsm_integration::win_shell::{LauncherDirs, remove_file_associations, remove_windows_launchers};
    if let Some(dirs) = LauncherDirs::current() {
        for path in remove_windows_launchers(&dirs, dir) {
            println!("{}", tr!("  removed {}", path.display()));
        }
    }
    for ext in remove_file_associations(r"Software\Classes", dir) {
        println!("{}", tr!("  removed {}", ext));
    }
}

#[cfg(not(windows))]
fn remove_launchers(dir: &Path) {
    use wsm_integration::linux_launchers::{
        default_xdg_dirs, desktop_folder, refresh_desktop_caches, remove_linux_launchers,
    };
    let (apps_dir, icons_root) = default_xdg_dirs();
    for path in remove_linux_launchers(dir, &apps_dir, &icons_root, desktop_folder().as_deref()) {
        println!("{}", tr!("  removed {}", path.display()));
    }
    refresh_desktop_caches(&apps_dir, &icons_root);
}

/// `wsm self uninstall`: removes the installed binaries, Orchard's launchers and file
/// associations, and the PATH entry. macOS disks, settings and the Apple SMC key are kept
/// (delete them with `wsm --unregister`).
pub fn uninstall(dir: Option<PathBuf>) -> Result<()> {
    let dir = match dir {
        Some(d) => d,
        None => default_install_dir()?,
    };
    remove_launchers(&dir);
    let mut names = vec![exe_name("wsm"), exe_name("wsmd")];
    names.extend(COMPANION_FILES.iter().map(|s| s.to_string()));
    for name in names {
        let p = dir.join(&name);
        if p.is_file() {
            // The running wsm.exe cannot be deleted on Windows; rename it so the next
            // install replaces it, and say so.
            if std::fs::remove_file(&p).is_err() {
                let _ = std::fs::rename(&p, p.with_extension("old"));
            }
            println!("{}", tr!("  removed {}", p.display()));
        }
    }
    remove_from_user_path(&dir)?;
    println!("{}", crate::i18n::translate("Orchard is uninstalled. Your macOS instances and settings were kept; remove them with `wsm --unregister <name>` before uninstalling if you want them gone."));
    Ok(())
}

// ---------------------------------------------------------------- PATH

#[cfg(windows)]
fn powershell_user_path(script: &str, dir: &Path) -> Result<String> {
    // The folder goes through an environment variable, so no quoting is needed.
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("WSM_SELF_DIR", dir)
        .output()
        .context(crate::i18n::translate("cannot run powershell.exe to update the user PATH"))?;
    if !out.status.success() {
        anyhow::bail!(
            "{}", tr!("updating the user PATH failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(windows)]
fn add_to_user_path(dir: &Path) -> Result<()> {
    // SetEnvironmentVariable also tells Explorer, so new terminals see the change.
    let r = powershell_user_path(
        r#"$d = $env:WSM_SELF_DIR.TrimEnd('\')
$p = [Environment]::GetEnvironmentVariable('Path','User')
$e = @(); if ($p) { $e = $p -split ';' | Where-Object { $_ -and $_.Trim() } }
if ($e | Where-Object { $_.TrimEnd('\') -ieq $d }) { 'present' }
else { [Environment]::SetEnvironmentVariable('Path', (($e + $d) -join ';'), 'User'); 'added' }"#,
        dir,
    )?;
    if r == "added" {
        println!("{}", tr!("  added {} to your user PATH (open a new terminal to use `wsm`)", dir.display()));
    } else {
        println!("{}", tr!("  {} is already on your user PATH", dir.display()));
    }
    Ok(())
}

#[cfg(windows)]
fn remove_from_user_path(dir: &Path) -> Result<()> {
    let r = powershell_user_path(
        r#"$d = $env:WSM_SELF_DIR.TrimEnd('\')
$p = [Environment]::GetEnvironmentVariable('Path','User')
$e = @(); if ($p) { $e = $p -split ';' | Where-Object { $_ -and $_.Trim() } }
$k = @($e | Where-Object { $_.TrimEnd('\') -ine $d })
if ($k.Count -ne $e.Count) { [Environment]::SetEnvironmentVariable('Path', ($k -join ';'), 'User'); 'removed' } else { 'absent' }"#,
        dir,
    )?;
    if r == "removed" {
        println!("{}", tr!("  removed {} from your user PATH", dir.display()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn add_to_user_path(dir: &Path) -> Result<()> {
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|e| same_dir(&e, dir)))
        .unwrap_or(false);
    if on_path {
        println!("{}", tr!("  {} is already on your PATH", dir.display()));
    } else {
        println!(
            "{}", tr!("  {} is not on your PATH. Add this line to ~/.bashrc or ~/.zshrc:\n    export PATH=\"{}:$PATH\"", dir.display(), dir.display()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn remove_from_user_path(_dir: &Path) -> Result<()> {
    Ok(())
}

// ---------------------------------------------------------------- QEMU and runtime checks

/// QEMU from the official installer (winget, Chocolatey), Scoop, MSYS2 or PATH.
fn find_qemu_windows() -> Option<PathBuf> {
    let mut dirs = wsm_core::config::windows_qemu_dirs(|k| std::env::var_os(k));
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter()
        .map(|d| d.join("qemu-system-x86_64.exe"))
        .find(|c| c.is_file())
}

fn ensure_qemu_windows(no_qemu: bool) {
    if let Some(q) = find_qemu_windows() {
        println!("{}", tr!("  using QEMU at {}", q.display()));
        return;
    }
    if no_qemu {
        println!("{}", crate::i18n::translate("  QEMU is not installed. Install it before starting macOS: winget install SoftwareFreedomConservancy.QEMU"));
        return;
    }
    println!("{}", crate::i18n::translate("  installing QEMU for Windows with winget (Windows may ask for permission)..."));
    let status = Command::new("winget.exe")
        .args([
            "install",
            "--id",
            "SoftwareFreedomConservancy.QEMU",
            "--exact",
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ])
        .status();
    match (status, find_qemu_windows()) {
        (_, Some(q)) => println!("{}", tr!("  installed QEMU at {}", q.display())),
        (Err(_), None) => println!(
            "{}", crate::i18n::translate("  winget is not available. Install QEMU for Windows from https://qemu.weilnetz.de/w64/ and run `wsm doctor`.")),
        (Ok(_), None) => println!(
            "{}", crate::i18n::translate("  QEMU did not install. Install it from https://qemu.weilnetz.de/w64/ and run `wsm doctor`.")),
    }
}

/// Stock QEMU on WHPX does not boot macOS: Windows needs the reims-vgpu runtime or QEMU in
/// WSL2 with KVM. Say so when neither is present.
fn check_windows_runtime() {
    let reims = std::env::var_os("LOCALAPPDATA").map(|l| {
        PathBuf::from(l).join(r"wsm-rs\wsm\data\runtime\reims-vgpu\qemu\bin\qemu-system-x86_64.exe")
    });
    if reims.as_deref().is_some_and(Path::is_file) {
        return;
    }
    let wsl_ok = Command::new("wsl.exe")
        .args(["-u", "root", "-e", "sh", "-c"])
        .arg(format!("command -v qemu-system-x86_64 >/dev/null && {{ {}; }}", wsm_core::wsl::LOAD_KVM_SCRIPT))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !wsl_ok {
        println!();
        println!("{}", crate::i18n::translate("macOS needs one of these to run on Windows:"));
        println!("{}", crate::i18n::translate("  - WSL2 with QEMU (free):  wsl --install, then in WSL: sudo apt install qemu-system-x86"));
        println!("{}", crate::i18n::translate("  - the reims-vgpu runtime (GPU acceleration); see the guide below"));
    }
}

fn check_linux_packages() {
    let has = |name: &str| {
        std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
            .unwrap_or(false)
    };
    if has("qemu-system-x86_64") {
        return;
    }
    let os = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let like = |id: &str| os.lines().any(|l| (l.starts_with("ID=") || l.starts_with("ID_LIKE=")) && l.contains(id));
    let cmd = if like("debian") || like("ubuntu") {
        "sudo apt install qemu-system-x86 qemu-utils ovmf libxkbcommon-x11-0"
    } else if like("fedora") || like("rhel") {
        "sudo dnf install qemu-system-x86 qemu-img edk2-ovmf libxkbcommon-x11"
    } else if like("arch") {
        "sudo pacman -S qemu-full edk2-ovmf libxkbcommon-x11"
    } else if like("suse") {
        "sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64"
    } else {
        "install QEMU (qemu-system-x86_64) and OVMF from your distribution"
    };
    println!("{}", tr!("  Orchard needs QEMU and OVMF UEFI firmware from your distribution: {}", cmd));
}

// ---------------------------------------------------------------- double-click from Explorer

/// True when `wsm.exe` was started by double-clicking it: the console window was created for
/// this process alone, instead of belonging to a terminal.
#[cfg(windows)]
pub fn launched_from_explorer() -> bool {
    let mut pids = [0u32; 4];
    let n = unsafe { windows::Win32::System::Console::GetConsoleProcessList(&mut pids) };
    n == 1
}

#[cfg(not(windows))]
pub fn launched_from_explorer() -> bool {
    false
}

/// What double-clicking `wsm.exe` does: install it (or say it is installed), then wait for
/// Enter so the window does not vanish before it can be read.
pub fn double_click_install() -> Result<()> {
    println!("{}", crate::i18n::translate("Orchard - macOS Subsystem for Windows and Linux\n"));
    let installed_here = default_install_dir()
        .ok()
        .zip(std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)))
        .is_some_and(|(dir, here)| same_dir(&dir, &here));
    let result = if installed_here {
        println!("{}", crate::i18n::translate("Orchard is installed. Open a terminal (PowerShell or Windows Terminal) and run `wsm`."));
        println!("{}", tr!("Guide: {}", DOCS_INSTALL));
        Ok(())
    } else {
        install(None, false)
    };
    if let Err(e) = &result {
        println!("{}", tr!("\nInstall failed: {}", format_args!("{:#}", e)));
    }
    println!("{}", crate::i18n::translate("\nPress Enter to close this window."));
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_dir_is_per_user() {
        let d = default_install_dir().unwrap();
        if cfg!(windows) {
            assert!(d.ends_with(r"wsm-rs\bin"));
        } else {
            assert!(d.ends_with(".local/bin"));
        }
    }

    #[test]
    fn install_copies_into_a_fresh_folder() {
        let tmp = std::env::temp_dir().join(format!("wsm-self-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        // Only the copy step is exercised: QEMU and PATH changes are skipped by not calling them.
        let exe = std::env::current_exe().unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        let to = tmp.join(exe_name("wsm"));
        copy_replacing(&exe, &to).unwrap();
        copy_replacing(&exe, &to).unwrap(); // replacing an existing file works too
        assert!(to.is_file());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
