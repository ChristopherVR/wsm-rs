//! # wsm-integration
//!
//! Deep host OS integration for both **Windows** and **Linux**:
//! - Apple `.app` (`Info.plist`), `.icns` -> PNG/ICO, `.dmg` (UDIF), `.pkg` (XAR) parsers
//! - Bidirectional host <-> macOS path translation (`wslpath`-style)
//! - Native Start Menu (Windows) & XDG `.desktop` (Linux) app shortcut generator
//! - Loop-free bidirectional clipboard bridge (SHA-256 deduplicated + path rewriting)
//! - Low-latency PCM audio ring buffer (WASAPI / PipeWire ready)
//! - OpenCore `config.plist` generator for macOS QEMU virtualization

pub mod apple_bundle;
pub mod apple_recovery;
pub mod audio;
pub mod clipboard;
pub mod opencore;
pub mod path_bridge;
pub mod shortcuts;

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
pub use opencore::generate_opencore_config_plist;
pub use path_bridge::PathTranslator;
pub use shortcuts::{ShortcutSyncReport, sync_app_shortcuts};
