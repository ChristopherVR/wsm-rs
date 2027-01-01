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
    /// Mouse and touchpad behaviour inside macOS (`[input]`).
    #[serde(default)]
    pub input: InputConfig,
    /// macOS settings the host keeps in step with itself (`[guest]`).
    #[serde(default)]
    pub guest: GuestConfig,
    /// AirDrop through a Wi-Fi radio on the host (`[airdrop]`).
    #[serde(default)]
    pub airdrop: AirDropConfig,
    /// The Apple Account `wsm apple-id` signs macOS in with (`[apple_id]`).
    #[serde(default)]
    pub apple_id: AppleIdConfig,
    /// Looking for newer Orchard releases (`[updates]`).
    #[serde(default)]
    pub updates: UpdatesConfig,
}

/// `[updates]` in wsm.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdatesConfig {
    /// Let `wsm status` ask GitHub, at most once a day, for the latest Orchard release, and say
    /// when it is newer (on by default). `WSM_NO_UPDATE_CHECK=1` turns it off for every instance.
    #[serde(default = "default_true")]
    pub check: bool,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self { check: true }
    }
}

/// AirDrop settings (`[airdrop]` in wsm.toml).
///
/// macOS in the VM has no Wi-Fi radio, so AirDrop runs on the host through Owly
/// (<https://github.com/t4t5/owly>), an open AWDL and AirDrop implementation for Linux. Files
/// an iPhone sends arrive in macOS `~/Downloads`; `orchard-airdrop` in macOS and
/// `wsm airdrop send` on the host send files. On Windows, Owly runs inside WSL2 with a USB
/// Wi-Fi adapter that usbipd-win forwards into WSL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AirDropConfig {
    /// Run the AirDrop bridge (off by default: it needs a supported Wi-Fi card).
    #[serde(default)]
    pub enabled: bool,
    /// How to run Owly. Empty means `owly` on Linux and `wsl.exe -- owly` on Windows (the
    /// default WSL distro). Paths are translated to `/mnt/<drive>/...` when the first word
    /// is `wsl` or `wsl.exe`.
    #[serde(default)]
    pub command: Vec<String>,
    /// USB Wi-Fi adapter (`vid:pid`) to forward into WSL with usbipd-win (Windows only). It
    /// stays with WSL while AirDrop runs and never goes to macOS.
    #[serde(default)]
    pub adapter_usb: Option<String>,
    /// The name iPhones and Macs see (default: Owly's, the host name).
    #[serde(default)]
    pub name: Option<String>,
    /// What to do with incoming transfers: `ask` shows Accept and Decline in macOS (the
    /// default), `always` accepts everything.
    #[serde(default)]
    pub accept: AirDropAccept,
}

impl Default for AirDropConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            command: Vec::new(),
            adapter_usb: None,
            name: None,
            accept: AirDropAccept::Ask,
        }
    }
}

/// `[airdrop] accept` values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AirDropAccept {
    #[default]
    Ask,
    Always,
}

/// `[apple_id]` in wsm.toml: the Apple Account `wsm apple-id sign-in` uses. The password is
/// never stored here: `wsm apple-id sign-in` reads `WSM_APPLE_ID_PASSWORD` when it is set,
/// and otherwise leaves the password field for you to type in the macOS window.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppleIdConfig {
    /// Apple Account email or phone number (`WSM_APPLE_ID` overrides it).
    #[serde(default)]
    pub account: Option<String>,
}

/// Input settings applied inside macOS (`[input]` in wsm.toml).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputConfig {
    /// macOS "natural" scrolling. Off by default so the wheel scrolls the same way as on
    /// Windows and Linux. Applied when the value changes; a choice made in macOS System
    /// Settings afterwards is kept until this value changes again.
    #[serde(default)]
    pub natural_scrolling: bool,
}

/// macOS settings synced from the host (`[guest]` in wsm.toml).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuestConfig {
    /// Give macOS the host's time zone when macOS starts and whenever the host zone changes
    /// (on by default). Setting the zone needs administrator rights in macOS (`sudo -n`, or
    /// `wsm trim --password`).
    #[serde(default = "default_true")]
    pub sync_time_zone: bool,
}

impl Default for GuestConfig {
    fn default() -> Self {
        Self { sync_time_zone: true }
    }
}

/// WSL-style automount settings (`[automount]` in wsm.toml).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomountConfig {
    /// Mount the host drives at /Volumes/Host whenever macOS starts (on by default).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Give macOS every host drive (`/` on Linux). With `false`, /Volumes/Host holds only the
    /// `[[shared_folders]]`.
    #[serde(default = "default_true")]
    pub drives: bool,
    /// Refuse every write from macOS to the host drives (off by default). A `[[shared_folders]]`
    /// entry keeps its own `read_only`, also inside a read-only drive.
    #[serde(default)]
    pub read_only: bool,
}

impl Default for AutomountConfig {
    fn default() -> Self {
        Self { enabled: true, drives: true, read_only: false }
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
    /// Windows: Mac apps that bring a helper which operates the screen, as `App = "Helper"`.
    /// While the app is open in its own window (`wsm run` or its shortcut) and the helper runs,
    /// the main display is shared with macOS, so the helper can work on Windows. Needs
    /// `enabled`. Empty turns it off; `wsm host-desktop` shares by hand.
    #[serde(default = "default_screen_helpers")]
    pub share_desktop_with: std::collections::BTreeMap<String, String>,
}

impl InteropConfig {
    /// The helper process that comes with the Mac app `app`.
    pub fn screen_helper(&self, app: &str) -> Option<&str> {
        let name = |s: &str| s.trim().to_lowercase().trim_end_matches(".app").to_string();
        let app = name(app);
        self.share_desktop_with
            .iter()
            .find(|(a, helper)| name(a) == app && !helper.trim().is_empty())
            .map(|(_, helper)| helper.trim())
    }
}

fn default_screen_helpers() -> std::collections::BTreeMap<String, String> {
    [("ChatGPT", "Skydive"), ("Codex", "Skydive")].map(|(a, h)| (a.into(), h.into())).into()
}

#[cfg(test)]
#[test]
fn screen_helpers_are_a_setting() {
    let read = |s: &str| toml::from_str::<InteropConfig>(s).unwrap();
    let c = read("");
    assert_eq!(c.screen_helper("chatgpt.app"), Some("Skydive"));
    assert_eq!((c.screen_helper("Safari"), c.screen_helper("ChatGPT Atlas")), (None, None));
    let c = read("[share_desktop_with]\n\"My App\" = \"Its Helper\"");
    assert_eq!((c.screen_helper("my app"), c.screen_helper("ChatGPT")), (Some("Its Helper"), None));
    assert!(read("share_desktop_with = {}").share_desktop_with.is_empty());
    let saved = toml::to_string(&InteropConfig::default()).unwrap();
    assert_eq!(read(&saved).share_desktop_with, InteropConfig::default().share_desktop_with);
}

impl Default for InteropConfig {
    fn default() -> Self {
        Self { enabled: true, share_desktop_with: default_screen_helpers() }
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
    /// Temporary qcow2 work disk attached as an extra VirtIO disk (`wsm macos27 build` sets it
    /// while it builds macOS 27 and removes it when it is done). Not attached when the file is
    /// missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_disk: Option<PathBuf>,
    /// Folder for this instance's install-time files (`runtime/recovery`, the setup state, the
    /// setup stick, the account file, `logs/provision.log`). Unset means the shared data folder,
    /// which only the built-in `macOS` instance should use; `wsm --import` sets it for every
    /// other instance so a second install never shares state with the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<PathBuf>,
    pub opencore_image: PathBuf,
    pub ovmf_code: PathBuf,
    pub ovmf_vars: PathBuf,
    pub qemu_binary: Option<PathBuf>,
    /// Optional `ReimsGraphics.rom` path for hardware Metal2Vulkan `reims-graphics-pci` vGPU.
    #[serde(default)]
    pub reims_rom: Option<PathBuf>,
    /// The network card's address, the same as the Mac's SMBIOS ROM. Setup records it for a new
    /// Mac only: macOS takes a card with another address for another card. Unset leaves QEMU's
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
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
    /// Make `kern.hv_vmm_present` read 0 in macOS, through a kernel patch in the OpenCore image.
    /// macOS 14 and later refuse Apple Account sign-in (iCloud, Messages, FaceTime, the App
    /// Store) on a machine that reports a hypervisor. Takes effect after
    /// `wsm setup --rebuild-opencore`.
    #[serde(default = "default_true")]
    pub hide_hypervisor: bool,
    /// How the installed macOS disk is attached.
    #[serde(default)]
    pub disk_bus: DiskBus,
    /// Give a VirtIO macOS disk its own QEMU I/O thread (QEMU on Linux and in WSL2 only).
    pub enable_iothreads: bool,
    /// Pin vCPU threads to host physical cores when supported.
    pub pin_vcpus: bool,
    /// Windows: let the host take back RAM that macOS has touched but does not use.
    #[serde(default = "default_true")]
    pub release_memory: bool,
}

/// How QEMU attaches the installed macOS disk. While Apple's installer runs, it is always SATA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum DiskBus {
    /// VirtIO: about twice the small reads per second of the emulated SATA controller.
    #[default]
    Virtio,
    /// The emulated SATA controller, for a macOS that does not start from a VirtIO disk.
    Sata,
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
    /// The Windows monitor that macOS windows open on.
    #[serde(default)]
    pub open_on: OpenOn,
}

/// Which monitor a macOS window opens on (Windows; a Linux desktop decides by itself).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OpenOn {
    /// The one with the mouse pointer.
    #[default]
    Pointer,
    /// The main one.
    Main,
    /// The one the app's window was on when it was last closed.
    Last,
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
    /// Give iPhones and iPads (Apple `05ac:1290`-`05ac:12bf`) to macOS automatically while it
    /// runs, for Xcode and Finder. `wsm devices detach` keeps one on the host until unplugged.
    #[serde(default = "default_true")]
    pub auto_attach_ios: bool,
    /// Also follow Apple devices into recovery and DFU mode (restores from Finder in macOS).
    /// Off by default so a restore started on the host is not taken over by macOS.
    #[serde(default)]
    pub auto_attach_ios_recovery: bool,
    /// USB devices (`vid:pid`) never attached automatically.
    #[serde(default)]
    pub keep_on_host: Vec<String>,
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
            auto_attach_ios: true,
            auto_attach_ios_recovery: false,
            keep_on_host: Vec::new(),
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

    /// Port of the host-desktop server macOS Screen Sharing connects to (`wsm host-desktop`):
    /// the one after the WebDAV bridge, so each instance keeps its own block.
    pub fn host_desktop_port(&self) -> u16 {
        self.bridge_webdav_port.wrapping_add(1)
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

    /// Private WSL run directory, relative to the distribution user's home.
    pub fn wsl_pid_file(&self) -> String {
        format!("{WSL_QMP_DIR}/qemu-{}.pid", self.vnc_port())
    }

    /// Where QEMU serves QMP for this instance and where clients reach it.
    ///
    /// QMP has no authentication and its JSON parser skips over garbage, so a TCP monitor on
    /// loopback can be driven by any local user and even by a web page (`fetch` with an HTTP
    /// body full of QMP commands). QMP therefore runs on an AF_UNIX socket in a directory only
    /// the current user can open. `qmp_addr` selects it:
    ///
    /// - `unix:<path>`: that socket path.
    /// - `tcp:<host>:<port>`: the old unauthenticated TCP monitor (explicit opt-in only).
    /// - anything else (the default `127.0.0.1:<port>` written by older versions): a private
    ///   socket named after the port, see [`qmp_socket_path`].
    ///
    /// `wsl_backend` is the WSL 2 KVM backend, where QEMU runs inside WSL and the socket lives
    /// in the WSL user's home (see [`QmpEndpoint::WslUnix`]).
    pub fn qmp_endpoint(&self, wsl_backend: bool) -> QmpEndpoint {
        let addr = self.qmp_addr.trim();
        if let Some(tcp) = addr.strip_prefix("tcp:") {
            return QmpEndpoint::Tcp(tcp.to_string());
        }
        if let Some(path) = addr.strip_prefix("unix:") {
            return if wsl_backend {
                QmpEndpoint::WslUnix(path.to_string())
            } else {
                QmpEndpoint::Unix(PathBuf::from(path))
            };
        }
        let name = qmp_socket_name(addr);
        if wsl_backend {
            QmpEndpoint::WslUnix(format!("{WSL_QMP_DIR}/{name}"))
        } else {
            QmpEndpoint::Unix(qmp_socket_path(&default_data_dir(), &name))
        }
    }
}

/// How QEMU's QMP monitor is reached. See [`DaemonConfig::qmp_endpoint`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QmpEndpoint {
    /// AF_UNIX socket on this host (Linux, and Windows 10 1803+ with QEMU 7.2+).
    Unix(PathBuf),
    /// AF_UNIX socket inside the WSL 2 distribution, relative to the WSL user's home unless
    /// absolute. WSL 2 does not let Windows programs connect to Linux AF_UNIX sockets, and a
    /// TCP monitor inside WSL would be forwarded to Windows loopback (reachable by every local
    /// user and by web pages). Clients instead run `wsl.exe --cd ~ -e <relay> <socket>` and
    /// talk QMP over the relay's stdin/stdout, so the monitor never listens on any network
    /// port. The trade-off: each connection starts a short-lived `wsl.exe` process, and the
    /// relay needs `socat` or `python3` in the distribution.
    WslUnix(String),
    /// Unauthenticated TCP monitor, only when `qmp_addr` starts with `tcp:`.
    Tcp(String),
}

impl QmpEndpoint {
    /// The `-qmp` argument for QEMU.
    pub fn qemu_arg(&self) -> String {
        match self {
            // QEMU option values end at a comma; a literal comma is written twice.
            Self::Unix(p) => format!(
                "unix:{},server=on,wait=off",
                qemu_path(p).display().to_string().replace(',', ",,")
            ),
            Self::WslUnix(p) => format!("unix:{},server=on,wait=off", p.replace(',', ",,")),
            Self::Tcp(a) => format!("tcp:{a},server=on,wait=off"),
        }
    }
}

/// Directory (relative to the WSL user's home) holding QMP sockets for the WSL 2 backend.
pub const WSL_QMP_DIR: &str = ".orchard/run";

/// Longest AF_UNIX socket path the OS accepts (`sun_path` is 108 bytes on Linux and Windows,
/// including the terminating NUL).
pub const MAX_UNIX_SOCKET_PATH: usize = 107;

/// File name of an instance's QMP socket, derived from its legacy `qmp_addr` so every instance
/// (each with its own port block) gets its own socket.
fn qmp_socket_name(addr: &str) -> String {
    let key: String = addr
        .rsplit_once(':')
        .map(|(_, p)| p)
        .unwrap_or(addr)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    if key.is_empty() {
        "qmp.sock".into()
    } else {
        format!("qmp-{key}.sock")
    }
}

/// Private directory for this user's runtime sockets: `<data dir>/run`.
pub fn runtime_socket_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("run")
}

/// Socket path for `name` under [`runtime_socket_dir`].
pub fn qmp_socket_path(data_dir: &Path, name: &str) -> PathBuf {
    runtime_socket_dir(data_dir).join(name)
}

/// `path` as QEMU's programs on Windows can open it. They read their arguments in Windows' own code
/// page: under a user folder such as `C:\Users\José` QEMU cannot bind its control socket, and
/// letters the page lacks arrive as `?`. The short (8.3) name of such a folder is plain ASCII. A
/// file that does not exist yet keeps its own name behind its folder's short one. The path comes
/// back unchanged when it is ASCII, or when the drive has no short names.
#[cfg(windows)]
pub fn qemu_path(path: &Path) -> PathBuf {
    if path.as_os_str().is_ascii() {
        return path.to_path_buf();
    }
    let short = short_path(path).or_else(|| Some(short_path(path.parent()?)?.join(path.file_name()?)));
    short.unwrap_or_else(|| path.to_path_buf())
}

#[cfg(not(windows))]
pub fn qemu_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// The short name of an existing file or folder.
#[cfg(windows)]
fn short_path(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::core::PCWSTR;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; wide.len() + 260];
    // SAFETY: `wide` ends with a NUL and outlives the call, and the call gets `buf`'s own length.
    let len = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
    // Zero is an error, and more than the buffer means that it was too small.
    (1..=buf.len()).contains(&len).then(|| std::ffi::OsString::from_wide(&buf[..len]).into())
}

/// Create `dir` so only the current user can open it (mode 0700 on Unix; the per-user
/// app data directory is already private on Windows).
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Folders a Windows QEMU install keeps `qemu-system-x86_64.exe` and `qemu-img.exe` in,
/// most likely first: the official QEMU for Windows installer (also what winget and the
/// Chocolatey `qemu` package run), Scoop's `qemu` app (per user and global), then MSYS2.
/// `env` reads an environment variable, so tests can pass a fake environment.
pub fn windows_qemu_dirs(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let program_files = env("ProgramFiles").map(PathBuf::from);
    dirs.push(
        program_files
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
            .join("qemu"),
    );
    let scoop_app = |root: PathBuf| root.join("apps").join("qemu").join("current");
    if let Some(root) = env("SCOOP") {
        dirs.push(scoop_app(PathBuf::from(root)));
    }
    if let Some(home) = env("USERPROFILE") {
        dirs.push(scoop_app(PathBuf::from(home).join("scoop")));
    }
    if let Some(root) = env("SCOOP_GLOBAL") {
        dirs.push(scoop_app(PathBuf::from(root)));
    }
    if let Some(data) = env("ProgramData") {
        dirs.push(scoop_app(PathBuf::from(data).join("scoop")));
    }
    dirs.push(PathBuf::from(r"C:\msys64\ucrt64\bin"));
    dirs.push(PathBuf::from(r"C:\msys64\mingw64\bin"));
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

/// UEFI firmware installed with QEMU, as (code, variable-store template).
/// Windows: the firmware that ships with the official QEMU for Windows build
/// (`<QEMU dir>\share\edk2-x86_64-code.fd` and `edk2-i386-vars.fd`; Scoop's `qemu` app has
/// the same layout).
/// Linux: Debian/Ubuntu `ovmf`, Fedora `edk2-ovmf` and Arch `edk2-ovmf` paths, newest layouts
/// first. Code and variable store must come from the same pair (4 MB and 2 MB layouts differ).
pub fn system_ovmf() -> Option<(PathBuf, PathBuf)> {
    if cfg!(target_os = "windows") {
        let mut qemu_dirs = windows_qemu_dirs(|k| std::env::var_os(k));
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
    // Rename a finished copy into place, so an interrupted one is never taken for the real file.
    // Some packages install the template read-only, and QEMU must be able to write its copy.
    let part = vm.ovmf_vars.with_extension("part");
    std::fs::copy(template, &part)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&part, &vm.ovmf_vars)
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
                work_disk: None,
                mac_address: None,
                data_dir: None,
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
                hide_hypervisor: true,
                disk_bus: DiskBus::default(),
                enable_iothreads: true,
                pin_vcpus: true,
                release_memory: true,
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
                open_on: OpenOn::default(),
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
            input: InputConfig::default(),
            guest: GuestConfig::default(),
            airdrop: AirDropConfig::default(),
            apple_id: AppleIdConfig::default(),
            updates: UpdatesConfig::default(),
        }
    }
}

impl VmConfig {
    /// Fall back to `defaults` for runtime files that no longer exist: the UEFI firmware, a
    /// custom QEMU and the reims-vgpu graphics ROM. Without this, removing a runtime the config
    /// points to (such as reims-vgpu's folder) leaves a VM that can never start again. The
    /// firmware's variable store is only replaced together with a missing firmware, because
    /// it holds macOS's NVRAM (boot settings, and the ROM and MLB iMessage reads).
    /// Returns what changed, for logging.
    pub fn forget_missing_runtime(&mut self, defaults: &VmConfig) -> Vec<String> {
        let mut changed = Vec::new();
        if !self.ovmf_code.as_os_str().is_empty() && !self.ovmf_code.is_file() {
            changed.push(format!(
                "UEFI firmware {} is gone; using {}",
                self.ovmf_code.display(),
                defaults.ovmf_code.display()
            ));
            self.ovmf_code = defaults.ovmf_code.clone();
            if !self.ovmf_vars.is_file() {
                self.ovmf_vars = defaults.ovmf_vars.clone();
            }
        }
        if let Some(q) = &self.qemu_binary
            && q.is_absolute()
            && !q.is_file()
        {
            changed.push(format!("QEMU {} is gone; using the default QEMU", q.display()));
            self.qemu_binary = defaults.qemu_binary.clone().filter(|d| d.is_file());
        }
        if let Some(r) = &self.reims_rom
            && !r.is_file()
        {
            changed.push(format!("reims-vgpu ROM {} is gone", r.display()));
            self.reims_rom = None;
        }
        changed
    }
}

impl WsmConfig {
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if path.exists() {
            let content = std::fs::read_to_string(path)
                .with_context(|| format!("failed to read config file {}", path.display()))?;
            let mut cfg = Self::parse(&content)
                .with_context(|| format!("failed to parse TOML config {}", path.display()))?;
            cfg.vm.forget_missing_runtime(&Self::default().vm);
            Ok(cfg)
        } else {
            Ok(Self::default())
        }
    }

    /// Read the TOML. The home folder that is shared when the file has no `[[shared_folders]]` is
    /// not the user's choice, so it follows `[automount] read_only`.
    fn parse(content: &str) -> Result<Self, toml::de::Error> {
        let mut cfg: Self = toml::from_str(content)?;
        if cfg.automount.read_only && !toml::from_str::<toml::Table>(content)?.contains_key("shared_folders") {
            for share in &mut cfg.shared_folders {
                share.read_only = true;
            }
        }
        Ok(cfg)
    }

    /// Write the config atomically: the TOML goes to a temporary file next to `path`, is
    /// flushed to disk, and then replaces `path` with a rename. A crash or a full disk mid-write
    /// leaves the previous file intact instead of a truncated one. A `path` that is a link, as
    /// into a dotfiles repository, stays one: the file it names is replaced.
    pub fn save(&self, path: &Path) -> Result<()> {
        let toml_str = toml::to_string_pretty(self)?;
        write_file_atomically(&link_target(path), toml_str.as_bytes())
            .with_context(|| format!("failed to write config file {}", path.display()))
    }
}

/// The file that `path` names through symbolic links, also one that does not exist yet. `path`
/// itself where it is no link, or its links lead nowhere.
fn link_target(path: &Path) -> PathBuf {
    let mut target = path.to_path_buf();
    for _ in 0..16 {
        let Ok(next) = std::fs::read_link(&target) else {
            return target;
        };
        // A relative link starts from the folder it is in.
        target = target.parent().unwrap_or(Path::new("")).join(next);
    }
    path.to_path_buf()
}

/// `std::fs::rename`, which on Windows waits up to 30 seconds for a program that holds the file
/// open, or one in the folder: a virus scanner reads just-written files for several seconds.
pub fn rename_held(from: &Path, to: &Path) -> std::io::Result<()> {
    // Windows never replaces a folder, and says "access denied" for that too.
    if !cfg!(windows) || to.is_dir() {
        return std::fs::rename(from, to);
    }
    retry_held(|| std::fs::rename(from, to), std::thread::sleep)
}

/// Repeat `rename` while Windows says that access is denied (5) or the file is in use (32, 33).
fn retry_held(
    mut rename: impl FnMut() -> std::io::Result<()>,
    mut pause: impl FnMut(std::time::Duration),
) -> std::io::Result<()> {
    use std::time::Duration;
    let mut left = Duration::from_secs(30);
    let mut wait = Duration::from_millis(100);
    loop {
        match rename() {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) && !left.is_zero() => {
                pause(wait);
                left = left.saturating_sub(wait);
                wait = (wait * 2).min(Duration::from_secs(1));
            }
            done => return done,
        }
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

impl WsmConfig {
    /// The macOS 27 build and recovery files travel with the instance disk.
    pub fn macos27_dir(&self) -> PathBuf {
        let image = &self.vm.disk_image;
        let stem = image.file_stem().and_then(|s| s.to_str()).unwrap_or("macos");
        image.parent().unwrap_or_else(|| Path::new(".")).join(format!("{stem}-macos27"))
    }

    /// Also covers builds made before the daemon understood macOS 27.
    pub fn uses_macos27(&self) -> bool {
        self.vm.opencore_image.file_stem().and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("OpenCore-macos27"))
    }

    pub fn gpu_state_path(&self) -> PathBuf {
        self.data_dir().join("gpu-fallback.json")
    }

    /// Orchard's copy of reims-vgpu's runtime (`wsm gpu install`): its QEMU in `qemu/bin`, the
    /// device's option ROM in `firmware`, and the guest's kexts in `guest`.
    pub fn reims_runtime_dir(&self) -> PathBuf {
        default_data_dir().join("runtime").join("reims-vgpu")
    }

    /// reims-vgpu's guest kext set, when `wsm gpu install` copied one and the VM runs
    /// reims-vgpu's QEMU (`vm.reims_rom` set). OpenCore images built then load it.
    pub fn reims_guest_kexts(&self) -> Option<PathBuf> {
        self.vm.reims_rom.as_ref()?;
        let dir = self.reims_runtime_dir().join("guest");
        dir.join("set.toml").is_file().then_some(dir)
    }

    /// This instance's data folder: `vm.data_dir`, else the shared [`default_data_dir`].
    pub fn data_dir(&self) -> PathBuf {
        self.vm.data_dir.clone().unwrap_or_else(default_data_dir)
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

    #[cfg(windows)]
    #[test]
    fn qemu_gets_plain_paths_for_folders_with_other_letters() {
        let plain = Path::new(r"C:\Users\Jose\x.sock");
        assert_eq!(qemu_path(plain), plain);
        for name in ["José", "Юзер"] {
            let dir = std::env::temp_dir().join(format!("wsm-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("disk.qcow2");
            std::fs::write(&file, b"x").unwrap();
            let short = qemu_path(&file);
            // A drive can have short names turned off. Then the path stays as it is.
            if short != file {
                assert!(short.as_os_str().is_ascii(), "{}", short.display());
                assert_eq!(std::fs::read(&short).unwrap(), b"x");
                let new = qemu_path(&dir.join("qmp.sock"));
                assert!(new.as_os_str().is_ascii() && new.ends_with("qmp.sock"), "{}", new.display());
                let arg = QmpEndpoint::Unix(dir.join("qmp.sock")).qemu_arg();
                assert!(arg.is_ascii(), "{arg}");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn sections_left_out_take_defaults() {
        let full = toml::to_string(&WsmConfig::default()).unwrap();
        // Keep only the `[vm]` table.
        let vm_only = full.split("\n[").next().unwrap();
        let cfg: WsmConfig = toml::from_str(vm_only).unwrap();
        assert_eq!(cfg.daemon.control_addr, WsmConfig::default().daemon.control_addr);
    }

    #[test]
    fn read_only_drives_are_a_choice_and_shares_keep_theirs() {
        // Files written before the setting existed.
        for old in ["", "[automount]\nenabled = true\ndrives = true\n"] {
            let cfg = WsmConfig::parse(old).unwrap();
            assert!(!cfg.automount.read_only && cfg.automount.drives && cfg.automount.enabled);
            assert!(cfg.shared_folders.iter().all(|s| !s.read_only));
        }
        // The home folder nobody asked to share follows the drives.
        let on = "[automount]\nread_only = true\n";
        let cfg = WsmConfig::parse(on).unwrap();
        assert!(cfg.automount.read_only && cfg.automount.drives && cfg.automount.enabled);
        assert!(cfg.shared_folders.iter().all(|s| s.read_only));
        // An entry in the file keeps its own setting, also after the file is written again.
        let entry = "[[shared_folders]]\ntag = \"p\"\nhost_path = '/p'\nguest_mount = \"/Volumes/Host/P\"\nread_only = false\n";
        let cfg = WsmConfig::parse(&format!("{on}{entry}")).unwrap();
        assert!(!cfg.shared_folders[0].read_only);
        let again = WsmConfig::parse(&toml::to_string(&cfg).unwrap()).unwrap();
        assert!(again.automount.read_only && !again.shared_folders[0].read_only);
    }

    #[test]
    fn qmp_defaults_to_a_private_unix_socket_per_instance() {
        let d0 = DaemonConfig::for_instance(0);
        let d1 = DaemonConfig::for_instance(1);
        let QmpEndpoint::Unix(p0) = d0.qmp_endpoint(false) else { panic!("not unix") };
        let QmpEndpoint::Unix(p1) = d1.qmp_endpoint(false) else { panic!("not unix") };
        assert_ne!(p0, p1);
        assert!(p0.ends_with("qmp-47902.sock"), "{}", p0.display());
        assert_eq!(p0.parent().unwrap(), runtime_socket_dir(&default_data_dir()));
        assert_eq!(
            d0.qmp_endpoint(true),
            QmpEndpoint::WslUnix(".orchard/run/qmp-47902.sock".into())
        );
    }

    #[test]
    fn qmp_addr_prefixes_select_the_transport() {
        let mut d = DaemonConfig::for_instance(0);
        d.qmp_addr = "unix:/run/me/q.sock".into();
        assert_eq!(d.qmp_endpoint(false), QmpEndpoint::Unix("/run/me/q.sock".into()));
        assert_eq!(d.qmp_endpoint(true), QmpEndpoint::WslUnix("/run/me/q.sock".into()));
        d.qmp_addr = "tcp:127.0.0.1:47902".into();
        assert_eq!(d.qmp_endpoint(false), QmpEndpoint::Tcp("127.0.0.1:47902".into()));
        assert_eq!(
            d.qmp_endpoint(false).qemu_arg(),
            "tcp:127.0.0.1:47902,server=on,wait=off"
        );
        d.qmp_addr = "weird value/../x".into();
        let QmpEndpoint::Unix(p) = d.qmp_endpoint(false) else { panic!("not unix") };
        assert!(p.ends_with("qmp-weirdvaluex.sock"), "{}", p.display());
    }

    #[test]
    fn qmp_unix_arg_escapes_commas() {
        let e = QmpEndpoint::Unix(PathBuf::from("/home/a,b/q.sock"));
        assert_eq!(e.qemu_arg(), "unix:/home/a,,b/q.sock,server=on,wait=off");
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
    fn missing_runtime_files_fall_back_to_defaults() {
        let dir = std::env::temp_dir().join(format!("wsm-forget-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let code = dir.join("CODE.fd");
        let vars = dir.join("VARS.fd");
        std::fs::write(&code, b"c").unwrap();
        let mut defaults = WsmConfig::default().vm;
        defaults.ovmf_code = code.clone();
        defaults.ovmf_vars = vars.clone();
        defaults.qemu_binary = None;

        let mut vm = defaults.clone();
        vm.ovmf_code = dir.join("gone/OVMF_CODE.fd");
        vm.ovmf_vars = dir.join("gone/OVMF_VARS.fd");
        vm.qemu_binary = Some(dir.join("gone/qemu-system-x86_64.exe"));
        vm.reims_rom = Some(dir.join("gone/ReimsGraphics.rom"));
        assert_eq!(vm.forget_missing_runtime(&defaults).len(), 3);
        assert_eq!((vm.ovmf_code.clone(), vm.ovmf_vars.clone()), (code.clone(), vars.clone()));
        assert_eq!((vm.qemu_binary.clone(), vm.reims_rom.clone()), (None, None));

        // Existing files are kept; so is a variable store whose firmware still exists.
        let mut kept = defaults.clone();
        kept.ovmf_vars = dir.join("custom-vars.fd");
        kept.qemu_binary = Some("qemu-system-x86_64".into());
        assert!(kept.forget_missing_runtime(&defaults).is_empty());
        assert_eq!(kept.ovmf_vars, dir.join("custom-vars.fd"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interop_is_on_by_default_and_can_be_turned_off() {
        assert!(WsmConfig::default().interop.enabled);
        let off: InteropConfig = toml::from_str("enabled = false").unwrap();
        assert!(!off.enabled);
        let empty: InteropConfig = toml::from_str("").unwrap();
        assert!(empty.enabled);
    }

    #[test]
    fn update_check_is_on_by_default_and_can_be_turned_off() {
        assert!(toml::from_str::<WsmConfig>("").unwrap().updates.check);
        assert!(toml::from_str::<WsmConfig>("[updates]").unwrap().updates.check);
        let off: WsmConfig = toml::from_str("[updates]\ncheck = false").unwrap();
        assert!(!off.updates.check);
    }

    #[test]
    fn input_and_guest_defaults() {
        let cfg = WsmConfig::default();
        assert!(!cfg.input.natural_scrolling);
        assert!(cfg.guest.sync_time_zone);
        // Older config files have neither section.
        let old: WsmConfig = toml::from_str("").unwrap();
        assert!(!old.input.natural_scrolling);
        assert!(old.guest.sync_time_zone);
        let set: WsmConfig =
            toml::from_str("[input]\nnatural_scrolling = true\n[guest]\nsync_time_zone = false\n")
                .unwrap();
        assert!(set.input.natural_scrolling);
        assert!(!set.guest.sync_time_zone);
        let empty: GuestConfig = toml::from_str("").unwrap();
        assert!(empty.sync_time_zone);
    }

    /// `false`: Windows makes links only for administrators or in its developer mode.
    fn link(target: &Path, at: &Path) -> bool {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, at).unwrap();
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_file(target, at) {
            eprintln!("skipped: {e}");
            return false;
        }
        true
    }

    #[test]
    fn saving_through_a_link_keeps_the_link() {
        let dir = std::env::temp_dir().join(format!("wsm-config-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
        let real = dir.join("dotfiles").join("wsm.toml");
        let mut cfg = WsmConfig::default();
        let mut saves = |path: &Path, file: &Path| {
            cfg.vm.vcpus += 2;
            cfg.save(path).unwrap();
            assert_eq!(WsmConfig::load_or_default(file).unwrap().vm.vcpus, cfg.vm.vcpus);
            std::fs::symlink_metadata(path).unwrap().is_symlink()
        };
        let plain = dir.join("plain.toml");
        for _ in 0..2 {
            assert!(!saves(&plain, &plain));
        }
        // The first save finds no file behind the link yet.
        let (direct, relative) = (dir.join("direct.toml"), dir.join("relative.toml"));
        let next = Path::new("direct.toml");
        if link(&real, &direct) && link(next, &relative) {
            for path in [&direct, &direct, &relative] {
                assert!(saves(path, &real), "{path:?}");
            }
            assert!(std::fs::symlink_metadata(&direct).unwrap().is_symlink());
            let round = dir.join("round.toml");
            assert!(link(Path::new("round.toml"), &round));
            assert_eq!(link_target(&round), round);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rename_waits_for_a_file_in_use_but_not_forever() {
        use std::io::Error;
        use std::time::Duration;
        let attempt = |fails: u32, code: i32| {
            let (mut tries, mut waited) = (0, Duration::ZERO);
            let done = retry_held(
                || {
                    tries += 1;
                    if tries > fails { Ok(()) } else { Err(Error::from_raw_os_error(code)) }
                },
                |pause| waited += pause,
            );
            (done.map_err(|e| e.raw_os_error()), tries, waited)
        };
        assert_eq!(attempt(0, 5), (Ok(()), 1, Duration::ZERO));
        assert_eq!(attempt(2, 5), (Ok(()), 3, Duration::from_millis(300)));
        assert_eq!(attempt(9, 2), (Err(Some(2)), 1, Duration::ZERO));
        let (done, tries, waited) = attempt(u32::MAX, 32);
        assert_eq!(done, Err(Some(32)));
        assert!(tries < 40 && (30..32).contains(&waited.as_secs()), "{tries} {waited:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_moves_once_its_file_is_closed() {
        let dir = std::env::temp_dir().join(format!("wsm-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (from, to) = (dir.join("new"), dir.join("now"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("qemu.exe"), b"x").unwrap();
        let held = std::fs::File::open(from.join("qemu.exe")).unwrap();
        assert!(std::fs::rename(&from, &to).is_err());
        let scanner = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            drop(held);
        });
        rename_held(&from, &to).unwrap();
        scanner.join().unwrap();
        assert!(to.join("qemu.exe").is_file());
        // A folder in the way does not go away by waiting.
        std::fs::create_dir_all(&from).unwrap();
        let start = std::time::Instant::now();
        assert!(rename_held(&from, &to).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_qemu_dirs_cover_installer_scoop_and_chocolatey() {
        let env = |k: &str| -> Option<std::ffi::OsString> {
            match k {
                "ProgramFiles" => Some(r"D:\PF".into()),
                "USERPROFILE" => Some(r"C:\Users\me".into()),
                "SCOOP" => Some(r"E:\scoop".into()),
                "ProgramData" => Some(r"C:\ProgramData".into()),
                _ => None,
            }
        };
        let dirs = windows_qemu_dirs(env);
        // Built with join so the test also holds where `\` is not a separator.
        let scoop = |root: PathBuf| root.join("apps").join("qemu").join("current");
        let want = |p: PathBuf| assert!(dirs.contains(&p), "{p:?} missing from {dirs:?}");
        // Official installer, which the winget and Chocolatey `qemu` packages run.
        assert_eq!(dirs[0], PathBuf::from(r"D:\PF").join("qemu"));
        // Scoop: custom root, default per-user root, default global root.
        want(scoop(PathBuf::from(r"E:\scoop")));
        want(scoop(PathBuf::from(r"C:\Users\me").join("scoop")));
        want(scoop(PathBuf::from(r"C:\ProgramData").join("scoop")));

        // With no environment at all the default install folder is still searched.
        let bare = windows_qemu_dirs(|_| None);
        assert_eq!(bare[0], PathBuf::from(r"C:\Program Files").join("qemu"));
        let unique: std::collections::HashSet<_> = bare.iter().collect();
        assert_eq!(unique.len(), bare.len());
    }
}
