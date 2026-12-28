//! `wsm wsl`: Orchard's own WSL distribution, where QEMU runs and the macOS disk lives on a
//! Linux file system (Windows, WSL2 backend). See `wsm_core::wsl`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use wsm_core::WsmConfig;
use wsm_core::wsl::{self, DISTRO};
use wsm_hypervisor::VmState;
use wsm_integration::wsl_distro;

#[derive(Subcommand, Debug)]
pub enum WslCommands {
    /// Create Orchard's WSL distribution (Alpine Linux with a current QEMU). `wsm install-os`
    /// does this by itself on the WSL2 backend.
    Install,
    /// Whether the distribution exists, is used, and its QEMU version.
    Status,
    /// Move this instance's macOS disk (and recovery image) from the Windows drive into the
    /// distribution, where disk access is several times faster. macOS must be shut down.
    MoveDisk {
        /// Delete the copy on the Windows drive after the move (default: keep it, and print
        /// where it is).
        #[arg(long)]
        delete_original: bool,
    },
    /// Remove the distribution and everything in it, including macOS disks moved into it.
    Uninstall {
        /// Confirm that the macOS disks inside it may be deleted.
        #[arg(long)]
        yes: bool,
    },
}

pub async fn cmd_wsl(config: WsmConfig, cfg_path: &Path, action: WslCommands) -> Result<()> {
    match action {
        WslCommands::Install => {
            ensure_distro(true).await?;
            Ok(())
        }
        WslCommands::Status => {
            let s = wsl_distro::status();
            println!("{}", tr!("Orchard's WSL distribution ({}): {}", DISTRO, if s.ready { tr!("installed") } else if s.registered { tr!("not finished (run `wsm wsl install`)") } else { tr!("not installed") }));
            if let Some(v) = s.qemu_version.filter(|_| s.ready) {
                println!("  QEMU: {v}");
            }
            println!("{}", tr!("  Folder: {}", s.install_dir.display()));
            println!(
                "{}", tr!("  QEMU runs in: {}", wsl::distro().map_or_else(|| tr!("the default WSL distribution").to_string(), |d| tr!("the {} distribution", d))));
            let disk = &config.vm.disk_image;
            println!(
                "{}", tr!("  This instance's disk: {}{}", disk.display(), if wsl::is_in_distro(disk) { "" } else { tr!(" (on the Windows drive; `wsm wsl move-disk` moves it)") }));
            Ok(())
        }
        WslCommands::MoveDisk { delete_original } => move_disk(config, cfg_path, delete_original).await,
        WslCommands::Uninstall { yes } => {
            if !yes {
                bail!(
                    "{}", tr!("this deletes the {} distribution and every macOS disk inside it; run `wsm wsl uninstall --yes` to confirm", DISTRO));
            }
            crate::wsl::cmd_shutdown().await?;
            wsl_distro::uninstall_with(crate::i18n::format_message)?;
            println!("{}", tr!("Removed the {} WSL distribution. QEMU runs in the default WSL distribution again.", DISTRO));
            Ok(())
        }
    }
}

/// Create the distribution if it is missing, then restart idle daemons so they use it.
/// Returns whether it is ready.
pub async fn ensure_distro(verbose: bool) -> Result<bool> {
    if !cfg!(windows) {
        bail!("{}", tr!("Orchard's WSL distribution is only used on Windows hosts"));
    }
    if wsl_distro::status().ready && wsl::distro().as_deref() == Some(DISTRO) {
        if verbose {
            println!("{}", tr!("Orchard's WSL distribution is already installed."));
        }
        return Ok(true);
    }
    wsl_distro::install_with(|line| println!("      {line}"), crate::i18n::format_message).await?;
    // Daemons started before decided on the default distribution; idle ones exit now and start
    // again with the new one on the next command.
    restart_idle_daemons().await;
    Ok(true)
}

async fn restart_idle_daemons() {
    use wsm_daemon::{DaemonRequest, send_daemon_request};
    for name in crate::wsl::list_instances() {
        let Ok(cfg) = WsmConfig::load_or_default(&crate::wsl::instance_config_path(&name)) else { continue };
        if send_daemon_request(&cfg.daemon.control_addr, &DaemonRequest::Status).await.is_err() {
            continue;
        }
        if !matches!(crate::wsl::instance_state(&cfg).await, VmState::Stopped | VmState::Error) {
            println!("{}", tr!("      {} keeps running with the old QEMU until it is shut down (`wsm --shutdown`).", name));
            continue;
        }
        let _ = send_daemon_request(&cfg.daemon.control_addr, &DaemonRequest::Shutdown).await;
        for _ in 0..50 {
            if send_daemon_request(&cfg.daemon.control_addr, &DaemonRequest::Status).await.is_err() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

/// `images/<vm name>/<file>` inside the store, for this instance's files.
pub fn store_rel(config: &WsmConfig, file: &str) -> String {
    let vm: String = config
        .vm
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    format!("images/{vm}/{file}")
}

/// The Windows path of `rel` inside the store.
pub fn store_path(rel: &str) -> PathBuf {
    wsl::unc_path(DISTRO, &format!("{}/{rel}", wsl::STORE_LINUX))
}

/// Create a qcow2 disk inside the store with the distribution's qemu-img.
pub fn create_store_disk(rel: &str, gb: u32) -> Result<PathBuf> {
    let linux = format!("{}/{rel}", wsl::STORE_LINUX);
    let st = std::process::Command::new("wsl.exe")
        .args(["-d", DISTRO, "-u", "root", "-e", "sh", "-c", "mkdir -p \"$(dirname \"$1\")\" && qemu-img create -q -f qcow2 \"$1\" \"$2\"", "orchard-disk"])
        .arg(&linux)
        .arg(format!("{gb}G"))
        .status()
        .context(tr!("could not run qemu-img in Orchard's WSL distribution"))?;
    if !st.success() {
        bail!("{}", tr!("qemu-img could not create {} in Orchard's WSL distribution", linux));
    }
    Ok(store_path(rel))
}

async fn move_disk(mut config: WsmConfig, cfg_path: &Path, delete_original: bool) -> Result<()> {
    let disk = config.vm.disk_image.clone();
    if wsl::is_in_distro(&disk) {
        println!("{}", tr!("The disk is already in Orchard's WSL distribution: {}", disk.display()));
        return Ok(());
    }
    if !disk.is_file() {
        bail!("{}", tr!("there is no disk at {} to move", disk.display()));
    }
    if !matches!(crate::wsl::instance_state(&config).await, VmState::Stopped | VmState::Error) {
        bail!("{}", tr!("shut macOS down first (`wsm --shutdown`)"));
    }
    // What macOS writes to the original from here on would be missing in the copy.
    let hold = crate::parity::hold_disk(&disk)?;
    let _awake = crate::awake::hold();
    ensure_distro(false).await?;
    let size = std::fs::metadata(&disk).map(|m| m.len()).unwrap_or(0);
    let name = disk.file_name().and_then(|n| n.to_str()).unwrap_or("macos.qcow2").to_string();
    println!("{}", tr!("Copying {} ({} GiB) into Orchard's WSL distribution...", disk.display(), format_args!("{:.1}", size as f64 / (1u64 << 30) as f64)));
    let started = std::time::Instant::now();
    let rel = store_rel(&config, &name);
    let src = disk.clone();
    let new_disk = tokio::task::spawn_blocking(move || wsl_distro::copy_into_store_with(&src, &rel, crate::i18n::format_message)).await??;
    let new_size = std::fs::metadata(&new_disk).map(|m| m.len()).unwrap_or(0);
    if new_size != size {
        bail!("{}", tr!("the copy has {} bytes, the original {}; the original is unchanged", new_size, size));
    }
    println!("{}", tr!("  done in {}s: {}", format_args!("{:.0}", started.elapsed().as_secs_f64()), new_disk.display()));
    config.vm.disk_image = new_disk;
    if let Some(media) = config.vm.install_media.clone().filter(|m| m.is_file() && !wsl::is_in_distro(m)) {
        let name = media.file_name().and_then(|n| n.to_str()).unwrap_or("BaseSystem.img").to_string();
        let rel = store_rel(&config, &name);
        config.vm.install_media = Some(tokio::task::spawn_blocking(move || wsl_distro::copy_into_store_with(&media, &rel, crate::i18n::format_message)).await??);
    }
    config.save(cfg_path)?;
    // wsmd re-reads the config when it starts.
    let _ = wsm_daemon::send_daemon_request(&config.daemon.control_addr, &wsm_daemon::DaemonRequest::Shutdown).await;
    drop(hold);
    if delete_original {
        std::fs::remove_file(&disk).with_context(|| tr!("could not delete {}", disk.display()))?;
        println!("{}", tr!("Deleted {}.", disk.display()));
    } else {
        println!(
            "{}", tr!("The original is still at {}. Delete it once macOS starts from the new disk (or run with --delete-original).", disk.display()));
    }
    Ok(())
}
