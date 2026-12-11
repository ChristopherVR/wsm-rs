use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

/// Top-level WSM-RS configuration persisted as `wsm.toml`. A section left out of the file
/// (including `[[shared_folders]]`) takes its default value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WsmConfig {
    pub vm: VmConfig,
    pub gpu: GpuConfig,
    pub compositor: CompositorConfig,
    pub audio: AudioConfig,
    #[serde(default)]
    pub devices: DevicesConfig,
    pub shared_folders: Vec<SharedFolderConfig>,
    pub daemon: DaemonConfig,
    /// Running host programs from inside macOS (like WSL interop).
    #[serde(default)]
    pub interop: InteropConfig,
    /// Mounting the host drives in macOS at /Volumes/Host (like WSL automount).
    #[serde(default)]
    pub automount: AutomountConfig,
}

/// WSL-style automount settings (`[automount]` in wsm.toml).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomountConfig {
    /// Mount the host drives at /Volumes/Host whenever macOS starts (on by default).
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for AutomountConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// WSL-style interop settings (`[interop]` in wsm.toml).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteropConfig {
    /// Let macOS run host programs (`wsmhost notepad.exe file.txt`, or just `notepad.exe` in
    /// zsh). On by default, as in WSL. Any software inside macOS can then run programs on the
    /// host as you; set `enabled = false` to turn it off.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for InteropConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmConfig {
    pub name: String,
    pub vcpus: u32,
    pub memory_mb: u64,
    pub disk_image: PathBuf,
    /// macOS installer or recovery image (`.dmg`, `.iso`, or raw `.img`) to boot from while
    /// the disk is still empty. Ignored once macOS is installed.
    #[serde(default)]
    pub install_media: Option<PathBuf>,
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
    /// Make TCP servers listening inside macOS reachable at the same port on host localhost
    /// (like WSL's `localhostForwarding`). Ports already in use on the host are skipped.
    #[serde(default = "default_true")]
    pub localhost_forwarding: bool,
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
    /// Guest graphics: `auto` (reims-vgpu when installed and the host GPU passes the check,
    /// else basic), `reims` (always reims-vgpu when installed), or `basic` (VMware SVGA /
    /// standard VGA, no host GPU use).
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
    /// reims-vgpu when it is installed, the host GPU passes the Vulkan check, and no automatic
    /// fallback is recorded; basic graphics otherwise.
    Auto,
    /// Always reims-vgpu (Metal to Vulkan on the host GPU) when it is installed.
    #[serde(alias = "vulkan", alias = "reims-vgpu")]
    Reims,
    /// Basic graphics without the host GPU: VMware SVGA (standard VGA framebuffer).
    #[serde(alias = "software", alias = "vmware-svga")]
    Basic,
}

impl GpuBackendKind {
    /// The value as written in wsm.toml.
    pub fn as_str(self) -> &'static str {
        match self {
            GpuBackendKind::Auto => "auto",
            GpuBackendKind::Reims => "reims",
            GpuBackendKind::Basic => "basic",
        }
    }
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
    /// Loopback VNC endpoint QEMU serves the macOS display on (port 5900 + display number).
    #[serde(default = "default_vnc_addr")]
    pub vnc_addr: String,
    /// Host loopback port forwarded to `safaridriver` (guest port 4444).
    #[serde(default = "default_webdriver_port")]
    pub webdriver_port: u16,
    /// Host bridge file-drop server port (macOS reaches it at 10.0.2.2:<port>).
    #[serde(default = "default_bridge_drops_port")]
    pub bridge_drops_port: u16,
    /// Host bridge WebDAV port that macOS mounts as /Volumes/Host.
    #[serde(default = "default_bridge_webdav_port")]
    pub bridge_webdav_port: u16,
}

fn default_vnc_addr() -> String {
    "127.0.0.1:5900".into()
}
fn default_webdriver_port() -> u16 {
    4444
}
fn default_bridge_drops_port() -> u16 {
    47905
}
fn default_bridge_webdav_port() -> u16 {
    47906
}

impl DaemonConfig {
    /// Ports for the `index`-th instance (0 = the default instance). Each instance gets its own
    /// block so several macOS instances can run side by side, like WSL distributions.
    pub fn for_instance(index: u16) -> Self {
        let base = 47900 + index * 10;
        Self {
            control_addr: format!("127.0.0.1:{base}"),
            guest_agent_addr: format!("127.0.0.1:{}", base + 1),
            qmp_addr: format!("127.0.0.1:{}", base + 2),
            worker_threads: 0,
            vnc_addr: format!("127.0.0.1:{}", 5900 + index),
            webdriver_port: if index == 0 { 4444 } else { 44440 + index },
            bridge_drops_port: base + 5,
            bridge_webdav_port: base + 6,
        }
    }

    /// The VNC port parsed from `vnc_addr`.
    pub fn vnc_port(&self) -> u16 {
        self.vnc_addr
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse().ok())
            .unwrap_or(5900)
    }

    /// `http://127.0.0.1:<webdriver_port>`.
    pub fn webdriver_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.webdriver_port)
    }
}

/// UEFI firmware installed with QEMU, as (code, variable-store template).
/// Windows: the firmware that ships with the official QEMU for Windows build
/// (`<QEMU dir>\share\edk2-x86_64-code.fd` and `edk2-i386-vars.fd`).
/// Linux: Debian/Ubuntu `ovmf`, Fedora `edk2-ovmf` and Arch `edk2-ovmf` paths, newest layouts
/// first. Code and variable store must come from the same pair (4 MB and 2 MB layouts differ).
pub fn system_ovmf() -> Option<(PathBuf, PathBuf)> {
    if cfg!(target_os = "windows") {
        let mut qemu_dirs: Vec<PathBuf> = Vec::new();
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            qemu_dirs.push(PathBuf::from(pf).join("qemu"));
        }
        if let Some(path) = std::env::var_os("PATH") {
            qemu_dirs.extend(
                std::env::split_paths(&path).filter(|d| d.join("qemu-system-x86_64.exe").is_file()),
            );
        }
        return qemu_dirs
            .into_iter()
            .map(|d| {
                let share = d.join("share");
                (share.join("edk2-x86_64-code.fd"), share.join("edk2-i386-vars.fd"))
            })
            .find(|(c, v)| c.is_file() && v.is_file());
    }
    if !cfg!(target_os = "linux") {
        return None;
    }
    const PAIRS: &[(&str, &str)] = &[
        ("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd"),
        ("/usr/share/OVMF/OVMF_CODE.fd", "/usr/share/OVMF/OVMF_VARS.fd"),
        ("/usr/share/edk2/ovmf/OVMF_CODE.fd", "/usr/share/edk2/ovmf/OVMF_VARS.fd"),
        ("/usr/share/edk2/x64/OVMF_CODE.4m.fd", "/usr/share/edk2/x64/OVMF_VARS.4m.fd"),
        ("/usr/share/edk2-ovmf/x64/OVMF_CODE.fd", "/usr/share/edk2-ovmf/x64/OVMF_VARS.fd"),
        // openSUSE `qemu-ovmf-x86_64`
        ("/usr/share/qemu/ovmf-x86_64-4m-code.bin", "/usr/share/qemu/ovmf-x86_64-4m-vars.bin"),
        ("/usr/share/qemu/ovmf-x86_64-code.bin", "/usr/share/qemu/ovmf-x86_64-vars.bin"),
    ];
    PAIRS
        .iter()
        .map(|(c, v)| (PathBuf::from(c), PathBuf::from(v)))
        .find(|(c, v)| c.is_file() && v.is_file())
}

/// Make sure the VM's writable UEFI variable store exists. When `ovmf_code` is the firmware
/// installed with QEMU (see [`system_ovmf`]), the store is a private copy of the matching
/// template: the installed file is shared and may be read-only.
pub fn ensure_ovmf_vars(vm: &VmConfig) -> std::io::Result<()> {
    if vm.ovmf_vars.is_file() {
        return Ok(());
    }
    let Some((code, template)) = system_ovmf() else {
        return Ok(());
    };
    if code != vm.ovmf_code {
        return Ok(());
    }
    if let Some(dir) = vm.ovmf_vars.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::copy(template, &vm.ovmf_vars).map(|_| ())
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
                disk_image: base_dir.join("images").join("macos.qcow2"),
                install_media: None,
                opencore_image: reims_oc.unwrap_or_else(|| fw_dir.join("OpenCore.qcow2")),
                ovmf_code: reims_ovmf_code.unwrap_or_else(|| {
                    let bundled = fw_dir.join("OVMF_CODE.fd");
                    if bundled.is_file() {
                        return bundled;
                    }
                    // The firmware installed with QEMU (official Windows build or the Linux
                    // distribution's OVMF); its variable store is copied into `ovmf_vars` on
                    // first start by `ensure_ovmf_vars`.
                    system_ovmf().map(|(code, _)| code).unwrap_or(bundled)
                }),
                ovmf_vars: reims_ovmf_vars.unwrap_or_else(|| fw_dir.join("OVMF_VARS.fd")),
                qemu_binary: reims_qemu,
                reims_rom,
                display_resolution: default_display_resolution(),
                network_mode: NetworkMode::UserSlirp,
                idle_pause_secs: 300,
                idle_shutdown_secs: 0,
                localhost_forwarding: true,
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
            daemon: DaemonConfig::for_instance(0),
            interop: InteropConfig::default(),
            automount: AutomountConfig::default(),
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

    /// Write the config atomically: the TOML goes to a temporary file next to `path`, is
    /// flushed to disk, and then replaces `path` with a rename. A crash or a full disk mid-write
    /// leaves the previous file intact instead of a truncated one.
    pub fn save(&self, path: &Path) -> Result<()> {
        let toml_str = toml::to_string_pretty(self)?;
        write_file_atomically(path, toml_str.as_bytes())
            .with_context(|| format!("failed to write config file {}", path.display()))
    }
}

/// Write `contents` to `path` through a temporary file in the same directory and a rename, so
/// readers see either the old file or the complete new one. On Windows `std::fs::rename`
/// replaces an existing target (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`).
pub fn write_file_atomically(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "wsm.toml".into());
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map_err(Into::into)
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

#[cfg(test)]
mod interop_default_tests {
    use super::*;

    #[test]
    fn sections_left_out_take_defaults() {
        let full = toml::to_string(&WsmConfig::default()).unwrap();
        // Keep only the `[vm]` table.
        let vm_only = full.split("\n[").next().unwrap();
        let cfg: WsmConfig = toml::from_str(vm_only).unwrap();
        assert_eq!(cfg.daemon.control_addr, WsmConfig::default().daemon.control_addr);
    }

    #[test]
    fn save_is_atomic_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("wsm-cfg-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("wsm.toml");
        let mut cfg = WsmConfig::default();
        cfg.save(&path).unwrap();
        cfg.daemon.webdriver_port = 4544;
        cfg.save(&path).unwrap(); // replaces the existing file
        let back = WsmConfig::load_or_default(&path).unwrap();
        assert_eq!(back.daemon.webdriver_port, 4544);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left behind: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gpu_backend_accepts_new_and_old_names() {
        #[derive(Deserialize)]
        struct T {
            b: GpuBackendKind,
        }
        let parse = |v: &str| toml::from_str::<T>(&format!("b = \"{v}\"")).unwrap().b;
        assert_eq!(parse("auto"), GpuBackendKind::Auto);
        assert_eq!(parse("reims"), GpuBackendKind::Reims);
        assert_eq!(parse("basic"), GpuBackendKind::Basic);
        assert_eq!(parse("vulkan"), GpuBackendKind::Reims);
        assert_eq!(parse("software"), GpuBackendKind::Basic);
        assert_eq!(parse("vmware-svga"), GpuBackendKind::Basic);
    }

    #[test]
    fn interop_is_on_by_default_and_can_be_turned_off() {
        assert!(WsmConfig::default().interop.enabled);
        let off: InteropConfig = toml::from_str("enabled = false").unwrap();
        assert!(!off.enabled);
        let empty: InteropConfig = toml::from_str("").unwrap();
        assert!(empty.enabled);
    }
}
