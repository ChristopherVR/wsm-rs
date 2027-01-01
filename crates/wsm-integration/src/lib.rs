//! # wsm-integration
//!
//! Deep host OS integration for both **Windows** and **Linux**:
//! - Apple `.app` (`Info.plist`), `.icns` -> PNG/ICO, `.dmg` (UDIF), `.pkg` (XAR) parsers
//! - Bidirectional host <-> macOS path translation (`wslpath`-style)
//! - Native Start Menu (Windows) & XDG `.desktop` (Linux) app shortcut generator
//! - Loop-free bidirectional clipboard bridge (SHA-256 deduplicated + path rewriting)
//! - Low-latency PCM audio ring buffer (WASAPI / PipeWire ready)
//! - OpenCore boot image builder (pinned OpenCorePkg release, GPT + FAT32 ESP, `config.plist`)

pub mod agent;
pub mod airdrop;
pub mod apple_bundle;
pub mod apple_installer;
pub mod apple_recovery;
pub mod audio;
pub mod auto_login;
pub mod clipboard;
pub mod efi_image;
pub mod guest_kexts;
pub mod guest_settings;
pub mod linux_launchers;
pub mod mac_serial;
pub mod opencore;
pub mod path_bridge;
pub mod provision;
pub mod reims_release;
pub mod shortcuts;
pub mod sign_in_browser;
#[cfg(target_os = "windows")]
pub mod win_shell;
pub mod wsl_distro;

pub use apple_bundle::{
    ApplePackageKind, PackageInspection, extract_png_from_icns, inspect_apple_package,
    parse_app_bundle, wrap_png_as_ico,
};
pub use apple_recovery::{
    DownloadedRecoveryAssets, MacOsRelease, RecoveryImageManifest, download_recovery_assets,
    resolve_apple_recovery_image,
};
pub use audio::{AudioBridgeStats, AudioRingBridge};
pub use clipboard::ClipboardBridge;
pub use opencore::{
    MachineIdentity, OpenCoreImageStatus, ensure_opencore_image, generate_opencore_config_plist,
};
pub use path_bridge::PathTranslator;
pub use shortcuts::{ShortcutSyncReport, sync_app_shortcuts};

/// Hex-encoded random token of `bytes` bytes from the OS CSPRNG.
pub fn random_token_hex(bytes: usize) -> anyhow::Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| anyhow::anyhow!("OS random generator failed: {e}"))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Write `data` to `path` so only the current user can read it (mode 0600 on Unix; files under
/// the per-user app data directory are already private on Windows).
pub fn write_private_file(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}
