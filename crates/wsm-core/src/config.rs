use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

/// Top-level WSM-RS configuration persisted as `wsm.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsmConfig {
    pub vm: VmConfig,
    pub gpu: GpuConfig,
    pub compositor: CompositorConfig,
    pub audio: AudioConfig,
    #[serde(default)]
    pub devices: DevicesConfig,
    pub shared_folders: Vec<SharedFolderConfig>,
    pub daemon: DaemonConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmConfig {
    pub name: String,
    pub vcpus: u32,
    pub memory_mb: u64,
    pub balloon_min_mb: u64,
    pub disk_image: PathBuf,
    pub opencore_image: PathBuf,
    pub ovmf_code: PathBuf,
    pub ovmf_vars: PathBuf,
    pub qemu_binary: Option<PathBuf>,
    /// Optional `ReimsGraphics.rom` path for hardware Metal2Vulkan `reims-graphics-pci` vGPU.
    #[serde(default)]
    pub reims_rom: Option<PathBuf>,
    /// Guest virtual display resolution (e.g., `"1920x1080"` or `"2560x1440"`).
    #[serde(default = "default_display_resolution")]
    pub display_resolution: String,
    pub network_mode: NetworkMode,
    /// Automatically pause the VM after N seconds with no active macOS windows (0 = disabled).
    pub idle_pause_secs: u64,
    /// Optional: gracefully shut down a paused VM after N additional seconds to reclaim all RAM (0 = disabled).
    #[serde(default)]
    pub idle_shutdown_secs: u64,
    /// Enable QEMU I/O threads per VirtIO block device for high disk concurrency.
    pub enable_iothreads: bool,
    /// Pin vCPU threads to host physical cores when supported.
    pub pin_vcpus: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkMode {
    UserSlirp,
    Bridged,
    VirtioVhost,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuConfig {
    pub backend: GpuBackendKind,
    pub shader_worker_threads: usize,
    pub tile_worker_threads: usize,
    pub shader_cache_dir: PathBuf,
    pub max_shader_cache_entries: usize,
    pub target_fps: u32,
    pub enable_dirty_tile_compression: bool,
    pub tile_size: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuBackendKind {
    Auto,
    Vulkan,
    Software,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositorConfig {
    pub seamless_mode: bool,
    pub high_dpi: bool,
    pub keyboard_remap: KeyboardRemapMode,
    /// Bundle IDs where Ctrl should NOT be swapped with Cmd (e.g., Terminal, iTerm2).
    pub remap_exempt_bundles: Vec<String>,
    pub clipboard_sync: bool,
    pub sync_desktop_shortcuts: bool,
    /// Display scaling for macOS app windows ("auto" follows Windows DPI, or "100".."300").
    #[serde(default = "default_ui_scale")]
    pub ui_scale: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyboardRemapMode {
    /// Ergonomic Windows/Linux mode: Ctrl acts as macOS Cmd in GUI apps.
    SwapCmdCtrl,
    /// Pass Super/Win key directly as macOS Cmd and Ctrl as Ctrl.
    Native,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioConfig {
    pub enabled: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub target_latency_ms: u32,
    pub enable_microphone: bool,
}

/// Host hardware device passthrough configuration (Bluetooth, Audio I/O, Webcam, USB).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevicesConfig {
    /// Pass host speakers / headphones to macOS CoreAudio (ICH9 HDA).
    #[serde(default = "default_true")]
    pub audio_output: bool,
    /// Pass host microphone / audio input to macOS CoreAudio (hda-duplex).
    #[serde(default = "default_true")]
    pub audio_input: bool,
    /// Enable USB Bluetooth controller passthrough into macOS.
    #[serde(default)]
    pub bluetooth_passthrough: bool,
    /// Host Bluetooth adapter USB ID in `vid:pid` hex format (e.g. "8087:0033").
    #[serde(default)]
    pub bluetooth_usb: Option<String>,
    /// Enable USB Webcam passthrough into macOS.
    #[serde(default)]
    pub webcam_passthrough: bool,
    /// Host Webcam USB ID in `vid:pid` hex format (e.g. "046d:085e").
    #[serde(default)]
    pub webcam_usb: Option<String>,
    /// Additional host USB devices to pass through by `vid:pid` hex format (e.g. ["05ac:12a8"]).
    #[serde(default)]
    pub usb_passthrough: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_display_resolution() -> String {
    "1920x1080".to_string()
}

fn default_ui_scale() -> String {
    "auto".to_string()
}

impl Default for DevicesConfig {
    fn default() -> Self {
        Self {
            audio_output: true,
            audio_input: true,
            bluetooth_passthrough: false,
            bluetooth_usb: None,
            webcam_passthrough: false,
            webcam_usb: None,
            usb_passthrough: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedFolderConfig {
    pub tag: String,
    pub host_path: PathBuf,
    pub guest_mount: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonConfig {
    /// Local control plane endpoint (TCP loopback or Unix socket path).
    pub control_addr: String,
    /// Guest agent transport endpoint (TCP loopback, vsock CID:port, or Unix socket).
    pub guest_agent_addr: String,
    /// QMP monitor socket/TCP address.
    pub qmp_addr: String,
    /// Worker thread count for async Tokio runtime (0 = auto-detect logical CPUs).
    pub worker_threads: usize,
}

impl Default for WsmConfig {
    fn default() -> Self {
        let base_dir = default_data_dir();
        let env_fw_dir = std::env::var_os("WSM_RUNTIME_DIR")
            .map(|p| PathBuf::from(p).join("firmware"))
            .filter(|d| d.is_dir());
        let bundled_fw_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("runtime").join("firmware")))
            .filter(|d| d.is_dir());
        let managed_fw_dir = Some(base_dir.join("runtime").join("firmware")).filter(|d| d.is_dir());
        let fw_dir = env_fw_dir
            .or(bundled_fw_dir)
            .or(managed_fw_dir)
            .unwrap_or_else(|| base_dir.join("firmware"));
        let logical_cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let vm_vcpus = (logical_cpus / 2).clamp(2, 16) as u32;

        let mut shared_folders = Vec::new();
        if let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf()) {
            shared_folders.push(SharedFolderConfig {
                tag: "host-home".to_string(),
                host_path: home,
                guest_mount: "/Volumes/Host/Home".to_string(),
                read_only: false,
            });
        }

        let reims_dir = base_dir.join("runtime").join("reims-vgpu");
        let active_reims = if reims_dir.join("firmware").join("ReimsGraphics.rom").is_file() {
            Some(reims_dir)
        } else {
            None
        };
        let reims_rom = active_reims
            .as_ref()
            .map(|d| d.join("firmware").join("ReimsGraphics.rom"))
            .filter(|p| p.is_file());
        let reims_qemu = active_reims
            .as_ref()
            .map(|d| {
                d.join("qemu").join("bin").join(if cfg!(target_os = "windows") {
                    "qemu-system-x86_64.exe"
                } else {
                    "qemu-system-x86_64"
                })
            })
            .filter(|p| p.is_file());
        let reims_oc = active_reims.as_ref().and_then(|d| {
            let fw = d.join("firmware");
            for name in ["OpenCore-reims60.qcow2", "OpenCore-reims.qcow2", "OpenCore.qcow2"] {
                let p = fw.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
            None
        });
        let reims_ovmf_code = active_reims
            .as_ref()
            .map(|d| d.join("firmware").join("OVMF_CODE.fd"))
            .filter(|p| p.is_file());
        let reims_ovmf_vars = active_reims
            .as_ref()
            .map(|d| d.join("firmware").join("OVMF_VARS.fd"))
            .filter(|p| p.is_file());

        Self {
            vm: VmConfig {
                name: "wsm-macos-default".to_string(),
                vcpus: vm_vcpus,
                memory_mb: 8192,
                balloon_min_mb: 2048,
                disk_image: base_dir.join("images").join("macos.qcow2"),
                opencore_image: reims_oc.unwrap_or_else(|| fw_dir.join("OpenCore.qcow2")),
                ovmf_code: reims_ovmf_code.unwrap_or_else(|| fw_dir.join("OVMF_CODE.fd")),
                ovmf_vars: reims_ovmf_vars.unwrap_or_else(|| fw_dir.join("OVMF_VARS.fd")),
                qemu_binary: reims_qemu,
                reims_rom,
                display_resolution: default_display_resolution(),
                network_mode: NetworkMode::UserSlirp,
                idle_pause_secs: 300,
                idle_shutdown_secs: 0,
                enable_iothreads: true,
                pin_vcpus: true,
            },
            gpu: GpuConfig {
                backend: GpuBackendKind::Auto,
                shader_worker_threads: (logical_cpus / 2).clamp(2, 8),
                tile_worker_threads: logical_cpus.clamp(2, 16),
                shader_cache_dir: base_dir.join("cache").join("shaders"),
                max_shader_cache_entries: 4096,
                target_fps: 60,
                enable_dirty_tile_compression: true,
                tile_size: 64,
            },
            compositor: CompositorConfig {
                seamless_mode: true,
                high_dpi: true,
                keyboard_remap: KeyboardRemapMode::SwapCmdCtrl,
                remap_exempt_bundles: vec![
                    "com.apple.Terminal".to_string(),
                    "com.googlecode.iterm2".to_string(),
                    "dev.warp.Warp-Stable".to_string(),
                ],
                clipboard_sync: true,
                sync_desktop_shortcuts: true,
                ui_scale: default_ui_scale(),
            },
            audio: AudioConfig {
                enabled: true,
                sample_rate: 48_000,
                channels: 2,
                target_latency_ms: 15,
                enable_microphone: true,
            },
            devices: DevicesConfig::default(),
            shared_folders,
            daemon: DaemonConfig {
                control_addr: "127.0.0.1:47900".to_string(),
                guest_agent_addr: "127.0.0.1:47901".to_string(),
                qmp_addr: "127.0.0.1:47902".to_string(),
                worker_threads: 0,
            },
        }
    }
}

impl WsmConfig {
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if path.exists() {
            let content = std::fs::read_to_string(path)
                .with_context(|| format!("failed to read config file {}", path.display()))?;
            let cfg: Self = toml::from_str(&content)
                .with_context(|| format!("failed to parse TOML config {}", path.display()))?;
            Ok(cfg)
        } else {
            Ok(Self::default())
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let toml_str = toml::to_string_pretty(self)?;
        std::fs::write(path, toml_str)?;
        Ok(())
    }
}

pub fn default_config_path() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("dev", "wsm-rs", "wsm") {
        dirs.config_dir().join("wsm.toml")
    } else {
        PathBuf::from("wsm.toml")
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("dev", "wsm-rs", "wsm") {
        dirs.data_local_dir().to_path_buf()
    } else {
        PathBuf::from(".wsm-data")
    }
}
