#[macro_use]
mod i18n;
mod cli_help;
mod agent_client;
mod airdrop;
mod apple_id;
mod app_check;
mod awake;
mod browser;
#[cfg(any(windows, test))]
mod clip_wait;
#[cfg(any(windows, target_os = "linux", test))]
mod corners;
mod wsl_store;
mod gpu_check;
#[cfg(any(windows, target_os = "linux"))]
mod gpu_install;
mod handoff;
#[cfg(any(windows, test))]
mod helper_bar;
#[cfg(windows)]
mod launch_notice;
mod host_desktop;
mod input_steps;
mod ios;
mod login;
#[cfg(any(windows, test))]
mod mac_keys;
mod macos27;
#[cfg(target_os = "windows")]
mod dcomp;
mod desktop_mode;
mod mcp;
#[cfg(target_os = "windows")]
mod ole_drag;
mod parity;
mod paste;
#[cfg(any(windows, test))]
mod place;
mod provision;
mod setup_text;
mod redact;
mod rfb;
mod selfinstall;
mod shell;
mod update_check;
mod usb;
mod viewer;
mod window_sync;
#[cfg(target_os = "linux")]
mod viewer_linux;
mod webdriver;
mod wsl;

use std::path::{Path, PathBuf};
use std::time::Instant;

use agent_client::{Probe, ReadyGuest};
use anyhow::Result;
use bytes::BytesMut;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;
use wsm_core::locale::messages;
use wsm_core::{WsmConfig, default_config_path, detect_host_capabilities};
use wsm_daemon::{DaemonRequest, DaemonResponse, WsmDaemon, send_daemon_request};
use wsm_gpu::{ShaderCache, TileCompositorEngine, vulkan_probe::probe_vulkan_with};
use wsm_hypervisor::{VmStatusReport, build_macos_qemu_command};
use wsm_integration::{
    MacOsRelease, PathTranslator, download_recovery_assets, inspect_apple_package,
    resolve_apple_recovery_image, sync_app_shortcuts,
};
use wsm_proto::{
    CompositorMessage, PixelFormat, ShaderStage, WsmMessage, encode_message,
};

#[derive(Parser, Debug)]
#[command(
    name = "wsm",
    version,
    about = "Orchard (wsm-rs) - macOS Subsystem for Windows and Linux"
)]
struct Cli {
    /// Optional path to wsm.toml config file.
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// macOS instance to use (WSL's `-d <distro>`; default: see `wsm --list`).
    #[arg(long, global = true, value_name = "NAME")]
    instance: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum SelfCommands {
    /// Copy this wsm (and wsmd) to the per-user install folder, add it to PATH, and install
    /// QEMU for Windows with winget when it is missing. Double-clicking wsm.exe does the same.
    Install {
        /// Install folder (default: %LOCALAPPDATA%\wsm-rs\bin on Windows, ~/.local/bin on Linux).
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Do not install QEMU.
        #[arg(long)]
        no_qemu: bool,
    },
    /// Remove wsm from the install folder and PATH. macOS instances and settings are kept.
    Uninstall {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum AgentCommands {
    /// Install and restart the macOS agent for this version of `wsm`.
    Install,
    /// Show the agent's version and what is keeping macOS busy.
    Status,
    /// Print the orchard-agent source and installer paths for a manual first install.
    Bootstrap,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run the background subsystem host daemon directly (auto-invoked by wsm when needed).
    Daemon {
        /// Force headless compositor (used in Docker / CI).
        #[arg(long, default_value_t = false)]
        headless: bool,
        /// Internal test-only simulator backend (hidden from end users).
        #[arg(long, default_value_t = false, hide = true)]
        simulator: bool,
    },
    /// Diagnose Windows (WHPX/DWM/WASAPI) or Linux (KVM/Wayland/PipeWire) host readiness.
    Doctor,
    /// Install macOS unattended (like `wsl --install`): fetches Apple's Recovery, installs macOS,
    /// creates the `orchard` account and orchard-agent. Run it again to resume after a failure.
    InstallOs {
        /// Target macOS release (tahoe, sequoia, sonoma, ventura, monterey).
        #[arg(long, default_value = "tahoe")]
        macos: String,
        /// Virtual disk size in GiB (minimum 64 GiB recommended; default 80 GiB for macOS + Xcode).
        #[arg(long, default_value_t = 80)]
        disk_gb: u32,
        /// Stay 100% in terminal without opening the display window.
        #[arg(long, default_value_t = false)]
        headless: bool,
        /// Continue even when the preflight (disk space, memory, hypervisor) finds a problem.
        #[arg(long, default_value_t = false)]
        force: bool,
        /// Click through Disk Utility, the installer and Setup Assistant yourself in a window
        /// (the guided install from before the unattended one).
        #[arg(long, default_value_t = false)]
        manual: bool,
        /// Accept Apple's macOS software licence agreement without asking (for scripts). The
        /// unattended install runs Apple's installer with `--agreetolicense` on your behalf.
        #[arg(long, default_value_t = false)]
        accept_macos_license: bool,
        /// Let Recovery download macOS through the VM instead of downloading Apple's full
        /// installer on the host first (about 15 GB, kept for later installs and instances).
        #[arg(long, default_value_t = false)]
        no_installer_cache: bool,
        /// Use a local InstallAssistant.pkg in place. Checks Apple's online catalog and hashes.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["manual", "no_installer_cache"])]
        installer: Option<PathBuf>,
        /// Windows, WSL2 backend: keep the macOS disk on the Windows drive and run QEMU in the
        /// default WSL distribution, instead of Orchard's own distribution (`wsm wsl`).
        #[arg(long, default_value_t = false)]
        no_wsl_distro: bool,
    },
    /// Re-run only the first-boot setup on an installed disk: the `orchard` account and its
    /// automatic login, Setup Assistant skipped, orchard-agent.
    Repair,
    /// One-step zero-config setup (or power-user custom runtime overrides).
    Setup {
        /// Target macOS release to provision (tahoe, sequoia, sonoma, ventura, monterey).
        #[arg(long, default_value = "tahoe")]
        macos: String,
        /// Download the official macOS BaseSystem.dmg directly from Apple's recovery servers.
        #[arg(long, default_value_t = false)]
        download: bool,
        /// Only download Apple's full installer for `--macos` (about 15 GB) into the shared
        /// cache, so a later `wsm install-os` needs no macOS download.
        #[arg(long, default_value_t = false)]
        download_installer: bool,
        /// Resolve and verify the live Apple Recovery CDN URL without downloading the full image.
        #[arg(long, default_value_t = false)]
        check_only: bool,
        /// Power-user override: bring your own macOS recovery or installer .dmg/.iso path.
        #[arg(long)]
        recovery_dmg: Option<PathBuf>,
        /// Power-user override: path to an existing or target macOS .qcow2 virtual disk.
        #[arg(long)]
        disk_image: Option<PathBuf>,
        /// Power-user override: path to a custom QEMU x86_64 binary.
        #[arg(long)]
        qemu: Option<PathBuf>,
        /// Power-user override: path to a custom bootloader/OpenCore image.
        #[arg(long)]
        opencore: Option<PathBuf>,
        /// Power-user override: path to custom OVMF_CODE.fd UEFI firmware.
        #[arg(long)]
        ovmf_code: Option<PathBuf>,
        /// Rebuild the OpenCore boot image from the pinned OpenCorePkg release (keeps the
        /// machine's SMBIOS UUID, ROM, serial and MLB; replaces a placeholder serial). Without
        /// it, the image is built only when missing.
        #[arg(long, default_value_t = false)]
        rebuild_opencore: bool,
    },
    /// Initialize wsm.toml and inspect the internal VM runtime configuration.
    Init {
        /// Write internal bootloader profile automatically into managed runtime dir.
        #[arg(long, default_value_t = true)]
        write_opencore: bool,
    },
    /// Start the background macOS VM via wsm daemon (use --gui to show the native macOS look window).
    Start {
        /// Open the borderless native macOS display window attached to the live runtime.
        #[arg(long, default_value_t = false)]
        gui: bool,
        /// Optional: wrap the display in a standard Windows 11 title bar instead of pure macOS chrome.
        #[arg(long, default_value_t = false)]
        win_frame: bool,
    },
    /// Open the native macOS display window for an already-running macOS runtime.
    View {
        /// VNC/RFB address of the running QEMU display (default: `daemon.vnc_addr` from config).
        #[arg(long)]
        addr: Option<String>,
        /// Optional: wrap the display in a standard Windows 11 title bar instead of pure macOS chrome.
        #[arg(long, default_value_t = false)]
        win_frame: bool,
        /// Show the whole macOS desktop, Dock and desktop icons included (seamless mode keeps
        /// them hidden). They are hidden again when the window closes.
        #[arg(long, default_value_t = false)]
        desktop: bool,
        /// Open the window at once, without waiting for macOS to sign in (used while
        /// `wsm install-os` drives macOS Recovery).
        #[arg(long, default_value_t = false, hide = true)]
        no_wait: bool,
    },
    /// Stop the background macOS VM.
    Stop {
        /// Power off immediately instead of asking macOS to shut down (unsaved work is lost).
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Pause the macOS VM (stops its vCPUs so it uses no host CPU while idle).
    Pause,
    /// Resume a paused macOS VM.
    Resume,
    /// Show the macOS VM's state, resources and integration settings (like `wsl --status`).
    Status {
        /// Print the raw daemon status and telemetry as JSON.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// List installed macOS apps and optionally sync Start Menu / .desktop shortcuts.
    Apps {
        /// Create a Start Menu shortcut (Windows) or .desktop entry (Linux) with its icon for
        /// every installed app, and remove ones for apps that are gone.
        #[arg(long, default_value_t = false)]
        sync_shortcuts: bool,
    },
    /// Launch a macOS app seamlessly in its own app-only native window (or inline in PowerShell for Terminal).
    Run {
        target: String,
        /// Force launching a separate graphical macOS window (e.g. `wsm run Terminal --gui`).
        #[arg(long, default_value_t = false)]
        gui: bool,
        /// Optional: wrap the app in a standard Windows 11 title bar instead of pure macOS chrome.
        #[arg(long, default_value_t = false)]
        win_frame: bool,
        /// Attach strictly to a specific macOS CGWindowID (auto-used for popped-out child windows).
        #[arg(long)]
        window_id: Option<u32>,
        // A different application owns this window and any sheets it opens.
        #[arg(long, hide = true, requires = "window_id")]
        handoff: bool,
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
    },
    /// Open an interactive macOS zsh shell inline inside this terminal (use --gui to open Terminal.app).
    #[command(alias = "terminal", alias = "term")]
    Shell {
        /// Start in this directory (host paths such as C:\src are translated to macOS paths).
        #[arg(long)]
        cd: Option<String>,
        /// Launch the graphical macOS Terminal.app window instead of replacing this terminal view.
        #[arg(long, default_value_t = false)]
        gui: bool,
        /// Optional: wrap Terminal.app in a standard Windows 11 title bar (only with --gui).
        #[arg(long, default_value_t = false)]
        win_frame: bool,
    },
    /// Create a Windows Desktop / Start Menu shortcut that launches ONLY the target macOS app.
    Shortcut {
        /// macOS app name (e.g. Safari, Terminal, Notes, OrchardHello).
        app: String,
        /// Also put a shortcut on the Desktop (the Start Menu one is always made).
        #[arg(long)]
        desktop: bool,
    },
    /// List live macOS application windows reported by orchard-agent.
    Windows,
    /// Unlock macOS with the saved account or sign in with a supplied password.
    Login(login::Login),
    /// Show or change the browser for ChatGPT and Codex sign-in.
    Browser {
        /// Use `macos` for the Mac browser, `copy` for copied sign-in links or `windows` for automatic handoff.
        #[arg(value_enum)]
        mode: Option<browser::Choice>,
    },
    /// Show the host desktop in macOS Screen Sharing so Mac apps can operate host windows.
    HostDesktop {
        /// Stop sharing the host desktop with macOS.
        #[arg(long)]
        stop: bool,
        /// Share every display instead of only the main one.
        #[arg(long, conflicts_with = "stop")]
        all_displays: bool,
    },
    /// Mount all Windows host drives (/Volumes/Host/C, D, ...) and sync WSL-style network config inside macOS.
    MountHost,
    /// AirDrop with iPhones, iPads and Macs through the host's Wi-Fi radio (Owly).
    Airdrop {
        #[command(subcommand)]
        action: airdrop::AirDropCommands,
    },
    /// Orchard's own WSL distribution (Windows): a current QEMU, and the macOS disk on a Linux
    /// file system, which is several times faster than the Windows drive.
    Wsl {
        #[command(subcommand)]
        action: wsl_store::WslCommands,
    },
    /// Sign macOS in to your Apple Account (iCloud, Messages, FaceTime, App Store).
    AppleId {
        #[command(subcommand)]
        action: apple_id::AppleIdCommands,
    },
    /// Configure host PC hardware passthrough (audio output, microphone, Bluetooth, webcam, USB).
    Devices {
        #[command(subcommand)]
        action: DeviceCommands,
    },
    /// Inspect and install a .dmg, .pkg, .zip, .xip, or .app bundle into macOS.
    Install {
        path: PathBuf,
        /// Only inspect the package locally without installing into macOS.
        #[arg(long, default_value_t = false)]
        inspect_only: bool,
        /// Accept the Xcode license and install first-launch components for this installation.
        #[arg(long, conflicts_with = "inspect_only")]
        accept_xcode_license: bool,
    },
    /// Print the exact configured QEMU WHPX/KVM + reims-vgpu command line.
    VmCmd,
    /// View or configure guest vCPUs, memory, display resolution, and UI scale.
    Resources {
        /// Guest vCPU core count (2..16).
        #[arg(long)]
        cpus: Option<u32>,
        /// Guest RAM in MiB (4096..host limit).
        #[arg(long)]
        memory: Option<u64>,
        /// Virtual display resolution (e.g. 1920x1080 or 2560x1440), or native for the size of this PC's main screen.
        #[arg(long)]
        resolution: Option<String>,
        /// UI scale ("auto" or 100..300 in steps of 25).
        #[arg(long)]
        ui_scale: Option<String>,
        /// Make the macOS disk larger: its new size in GiB. macOS must be shut down.
        #[arg(long)]
        disk_gb: Option<u64>,
    },
    /// Apply the Orchard guest performance profile inside macOS (trims PerfPowerServices, Spotlight, Siri, tips, widgets).
    Trim {
        /// Optional macOS sudo password for disabling system-level daemons (e.g. PerfPowerServices).
        #[arg(long)]
        password: Option<String>,
        /// Re-apply all profile rules even if already trimmed.
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Tune booted iOS Simulator devices for low CPU usage (disables bezel chrome and heavy background indexing).
    SimTune,
    /// Run Apple's iOS Simulator (needs full Xcode): boot a device as a native window, open URLs in Mobile Safari, install apps.
    Ios {
        #[command(subcommand)]
        action: IosCommands,
    },
    /// Register Windows Explorer double-click handlers (HKCU) for .dmg, .pkg, and .app files.
    RegisterShell,
    /// Compact macos.qcow2 with zstd compression while the VM is stopped to reclaim host disk space.
    Compact {
        /// Instead delete Apple's full macOS installers (about 15 GB each) that `wsm install-os`
        /// keeps for later installs. macOS can keep running.
        #[arg(long)]
        installers: bool,
        /// Instead free the space of files you deleted in macOS. This takes seconds while macOS
        /// runs, and the image gets smaller by the next time macOS stops.
        #[arg(long, conflicts_with = "installers")]
        free_space: bool,
    },
    /// Export a redacted diagnostic report (host capabilities, wsm.toml, QEMU/serial logs) to Desktop.
    Diagnostics,
    /// Enable or disable hands-free macOS automatic login (/etc/kcpassword + autoLoginUser).
    Autologin {
        /// macOS username (default: orchard).
        #[arg(long, default_value = "orchard")]
        user: String,
        /// macOS account password (omit to type interactively with hidden echo).
        #[arg(long)]
        password: Option<String>,
        /// Disable automatic login instead of enabling it.
        #[arg(long, default_value_t = false)]
        disable: bool,
    },
    /// Upgrade macOS in the VM to the newest macOS 26 Tahoe (needed for current App Store apps and Xcode 26).
    UpgradeMacos {
        /// macOS version to install (default: the newest macOS 26 Apple offers).
        #[arg(long)]
        version: Option<String>,
        /// Only download Apple's full installer into macOS (about 17.5 GB); do not start the upgrade.
        #[arg(long, default_value_t = false)]
        fetch: bool,
        /// Only list the full macOS installers Apple offers.
        #[arg(long, default_value_t = false)]
        list: bool,
        /// Accept Apple's macOS software licence agreement without asking.
        #[arg(long, default_value_t = false)]
        accept_macos_license: bool,
    },
    /// Execute a command inside the macOS guest (also: `wsm <program> [args]`, `wsm -- ...`).
    Exec {
        /// Run as this macOS user (via sudo; WSL's `-u`).
        #[arg(long, short = 'u')]
        user: Option<String>,
        /// Working directory; host paths are translated (WSL's `--cd`).
        #[arg(long, alias = "cd")]
        cwd: Option<String>,
        /// Seconds before the command is killed (default 7200).
        #[arg(long, default_value_t = 7200)]
        timeout: u64,
        /// WSL-style invocation: start in the current host directory when it is shared.
        #[arg(long, hide = true, default_value_t = false)]
        wsl: bool,
        // Start trailing arguments at the guest program itself, so even its first
        // flag (e.g. --help or --timeout) belongs to that program.
        #[arg(required = true, num_args = 1.., trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// List macOS instances (WSL's `--list`).
    List {
        #[arg(long, short = 'v')]
        verbose: bool,
        #[arg(long)]
        running: bool,
        #[arg(long, short = 'q')]
        quiet: bool,
        /// List the macOS releases that can be installed.
        #[arg(long, short = 'o')]
        online: bool,
        #[arg(long, hide = true)]
        all: bool,
    },
    /// Gracefully stop every running macOS instance (WSL's `--shutdown`).
    Shutdown,
    /// Export an instance to a .tar archive (or just its disk, if FILE ends in .qcow2).
    Export { name: String, file: PathBuf },
    /// Import an instance exported with `wsm --export` (or a .qcow2 disk).
    Import {
        name: String,
        install_dir: PathBuf,
        file: PathBuf,
        /// Register a .qcow2 disk where it is instead of copying it.
        #[arg(long)]
        in_place: bool,
    },
    /// Delete an instance and its disk (WSL's `--unregister`).
    Unregister {
        name: String,
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Make an instance the default (WSL's `--set-default`).
    SetDefault { name: String },
    /// Update orchard-agent inside macOS to the version that ships with this `wsm`.
    Update,
    /// Install or uninstall this `wsm` itself (like `rustup self`): `wsm self install`.
    #[command(name = "self")]
    SelfCmd {
        #[command(subcommand)]
        action: SelfCommands,
    },
    /// Manage orchard-agent, the helper that runs inside macOS.
    Agent {
        #[command(subcommand)]
        action: AgentCommands,
    },
    /// Translate paths between Windows/Linux host and macOS guest (wslpath-style).
    Path {
        input: String,
        /// Translate macOS guest path -> host path instead of host -> guest.
        #[arg(long, default_value_t = false)]
        to_host: bool,
    },
    /// Inspect Vulkan vGPU status or run multi-threaded shader & tile-compositor benchmarks.
    Gpu {
        #[command(subcommand)]
        action: GpuCommands,
    },
    /// Launch Safari seamlessly for WebKit testing on Windows or Linux (with optional safaridriver).
    Safari {
        /// URL to open in Safari (e.g. http://localhost:3000 or https://webkit.org).
        #[arg(default_value = "https://webkit.org")]
        url: String,
        /// Start `safaridriver` on port 4444 inside macOS for Selenium/WebDriver automation.
        #[arg(long, default_value_t = false)]
        webdriver: bool,
        /// Optional: wrap Safari in a standard Windows 11 title bar instead of pure macOS chrome.
        #[arg(long, default_value_t = false)]
        win_frame: bool,
    },
    /// Start a Playwright-MCP-compatible stdio MCP server driving real macOS Safari via safaridriver.
    Mcp {
        /// WebDriver endpoint URL (default: http://127.0.0.1:<daemon.webdriver_port>, forwarded to macOS safaridriver).
        #[arg(long)]
        webdriver_url: Option<String>,
        /// Directory where screenshots, PDFs, and snapshots requested by the MCP client are saved.
        /// Requested file names are confined to this directory (default: <temp>/wsm-mcp-output).
        #[arg(long)]
        output_dir: Option<PathBuf>,
    },
    /// [experimental] Build macOS 27 from a working macOS 26 runtime with the third-party
    /// Liberator kit (Windows + reims-vgpu only; noncommercial license; lowers SIP).
    #[command(name = "macos27")]
    Macos27 {
        #[command(subcommand)]
        action: macos27::Macos27Command,
    },
    /// Benchmark package inspection and the frame pipeline (real .dmg/.pkg/.app files are
    /// inspected; launches and frames run on the in-process simulator, not real macOS).
    BenchApps {
        /// Directory containing .dmg, .pkg, or .app packages.
        #[arg(default_value = "bench-apps")]
        dir: PathBuf,
        /// Number of composited frames per window to stress-test.
        #[arg(long, default_value_t = 60)]
        frames: u32,
    },
}

#[derive(Subcommand, Debug)]
enum DeviceCommands {
    /// List current macOS device passthrough config and detect host PC audio, Bluetooth, webcam, and USB devices.
    List,
    /// Enable host device passthrough (audio, mic, bluetooth, webcam).
    Enable {
        /// Device kind: audio, mic, bluetooth, webcam.
        kind: String,
        /// Optional USB VID:PID (e.g. 8087:0033) for bluetooth or webcam passthrough.
        #[arg(long)]
        usb: Option<String>,
    },
    /// Disable host device passthrough (audio, mic, bluetooth, webcam).
    Disable {
        /// Device kind: audio, mic, bluetooth, webcam.
        kind: String,
    },
    /// Attach a host USB device by VID:PID (e.g. 05ac:12a8) to macOS: right away if macOS is
    /// running, and saved in wsm.toml for the next start.
    Attach {
        vid_pid: String,
        /// Attach to the running VM only; do not save it in wsm.toml.
        #[arg(long)]
        no_save: bool,
    },
    /// Detach a host USB device by VID:PID: removes it from the running VM (it stays with the
    /// host until unplugged) and from wsm.toml.
    Detach {
        vid_pid: String,
        /// Never attach this device automatically again (adds it to [devices] keep_on_host).
        #[arg(long)]
        keep_on_host: bool,
    },
    /// Print the Linux udev rule that lets QEMU open iPhones and iPads.
    UdevRule,
}

#[derive(Subcommand, Debug)]
enum IosCommands {
    /// Check Xcode and download the iOS Simulator runtime if it is missing.
    Setup,
    /// List available simulator devices.
    List,
    /// Boot a simulator (default: an iPhone on the newest iOS) and show it as a native window.
    Boot {
        /// Device name or UDID from `wsm ios list` (partial names work, e.g. "iPad").
        device: Option<String>,
        /// Boot only; do not open the Simulator window.
        #[arg(long)]
        headless: bool,
    },
    /// Open a URL in Mobile Safari on the booted simulator (host localhost URLs work).
    Open { url: String },
    /// Install a simulator build (.app) from a host path.
    Install { app: PathBuf },
    /// Launch an installed app by bundle identifier.
    Launch { bundle_id: String },
    /// Save a PNG screenshot of the booted simulator to a host file.
    Screenshot {
        #[arg(default_value = "simulator.png")]
        file: PathBuf,
    },
    /// Shut down every simulator and quit Simulator.app.
    Shutdown,
}

#[derive(Subcommand, Debug)]
enum GpuCommands {
    /// Check the host GPUs (Vulkan 1.3 device check for reims-vgpu) and show which graphics
    /// macOS will start with.
    Info,
    /// Check real-time H.264 encoder availability in an already-running macOS guest.
    Encoder,
    /// Forget the automatic switch to basic graphics, so the next start tries the GPU again.
    Reset,
    /// Give macOS a Metal GPU on the host's graphics card (any Vulkan 1.3 GPU) with reims-vgpu:
    /// copy its QEMU, ROM and macOS drivers from its install and rebuild the boot image.
    Install {
        /// reims-vgpu's source folder (default: reims-vgpu in your home folder).
        #[arg(long, value_name = "DIR")]
        from: Option<PathBuf>,
        /// reims-vgpu's installed QEMU folder, the one holding bin (default: reims-ctl/qemu/current in your data folder).
        #[arg(long, value_name = "DIR")]
        qemu: Option<PathBuf>,
        /// Download a ready-built reims-vgpu release from GitHub instead of using an installed one.
        #[arg(long, conflicts_with_all = ["from", "qemu", "remove"])]
        download: bool,
        /// With --download: take the newest nightly build, which has newer fixes and less testing than the weekly release.
        #[arg(long, requires = "download")]
        nightly: bool,
        /// Undo the install: basic graphics and the boot image without reims-vgpu's drivers.
        #[arg(long)]
        remove: bool,
    },
    /// Benchmark multi-threaded MSL->SPIR-V compilation and 1080p/4K dirty-tile diffing + LZ4 framing.
    Bench {
        #[arg(long, default_value_t = 256)]
        shaders: usize,
        #[arg(long, default_value_t = 1920)]
        width: u32,
        #[arg(long, default_value_t = 1080)]
        height: u32,
    },
}

/// Translate a host directory (`C:\\src`, `/home/me/src`, `~`) to the macOS path it is shared
/// at. Paths that are already macOS paths pass through unchanged.
fn translate_host_dir(config: &WsmConfig, dir: &str) -> String {
    if dir == "~" || dir.starts_with('/') && !cfg!(unix) {
        return dir.to_string();
    }
    // Relative host paths are relative to the host's current folder, as in `wsl --cd`.
    let absolute = std::path::Path::new(dir);
    let dir = if absolute.is_relative() && !dir.starts_with('~') {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(absolute).to_string_lossy().into_owned(),
            Err(_) => dir.to_string(),
        }
    } else {
        dir.to_string()
    };
    let caps = detect_host_capabilities();
    PathTranslator::new(caps.os, config.shared_folders.clone()).host_to_guest(&dir)
}

/// An argument for a macOS app: an existing host file or folder becomes its macOS path,
/// anything else (URLs, macOS paths, options) is passed through.
fn host_arg_to_guest(config: &WsmConfig, arg: &str) -> String {
    if arg.contains("://") || arg.starts_with('-') || arg.starts_with("/Volumes/") {
        return arg.to_string();
    }
    let path = std::path::Path::new(arg);
    if !path.exists() {
        return arg.to_string();
    }
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let caps = detect_host_capabilities();
    PathTranslator::new(caps.os, config.shared_folders.clone())
        .host_to_guest(&absolute.to_string_lossy())
}

/// The `--instance` (`-d`) this invocation targets, for messages.
static INSTANCE_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Config file this invocation uses, so an auto-started daemon uses the same one.
static CONFIG_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Keeps idle auto-pause away while a long-running guest command (shell, exec, install, ...)
/// is in progress: sends a `Heartbeat` to wsmd every 15 s until dropped.
struct HeartbeatGuard {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl HeartbeatGuard {
    fn start(control_addr: &str) -> Self {
        use std::io::Write as _;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = std::sync::Arc::clone(&stop);
        let addr = control_addr.to_string();
        std::thread::spawn(move || {
            let mut ticks = 15u32;
            while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                if ticks >= 15 {
                    ticks = 0;
                    if let Ok(sock) = addr.parse()
                        && let Ok(line) =
                            wsm_daemon::request_line(&wsm_daemon::DaemonRequest::Heartbeat)
                        && let Ok(mut s) = std::net::TcpStream::connect_timeout(
                            &sock,
                            std::time::Duration::from_millis(400),
                        )
                    {
                        let _ = s.write_all(line.as_bytes());
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
                ticks += 1;
            }
        });
        Self { stop }
    }
}

impl Drop for HeartbeatGuard {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

async fn send_or_autostart(config: &WsmConfig, req: &DaemonRequest) -> Result<DaemonResponse> {
    if matches!(req, DaemonRequest::StartVm { .. } | DaemonRequest::ResumeVm) {
        // Retry the readiness probe, not the state change: a lost reply may mean it ran.
        guest_status(config).await?;
        return await_vm_transition(send_daemon_request(&config.daemon.control_addr, req)).await;
    }
    send_with_startup_retries(config, req).await
}

async fn await_vm_transition(
    reply: impl Future<Output = Result<DaemonResponse>>,
) -> Result<DaemonResponse> {
    match tokio::time::timeout(std::time::Duration::from_secs(60), reply).await?? {
        ok @ DaemonResponse::Ok { .. } => Ok(ok),
        DaemonResponse::Error { message } => anyhow::bail!("{}", tr!("Could not start macOS: {}", message)),
        _ => anyhow::bail!("{}", tr!("Unexpected response to VM start request")),
    }
}

async fn send_with_startup_retries(config: &WsmConfig, req: &DaemonRequest) -> Result<DaemonResponse> {
    if let Ok(resp) = send_daemon_request(&config.daemon.control_addr, req).await {
        return Ok(resp);
    }

    // Single-binary auto-start: spawn `wsm daemon` in the background automatically
    let self_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("wsm"));
    let mut cmd = std::process::Command::new(&self_exe);
    cmd.arg("daemon");
    if let Some(path) = CONFIG_PATH.get() {
        cmd.arg("--config").arg(path);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // The daemon outlives this command. In the terminal's own console or process group, closing
    // the terminal or a later Ctrl+C there would end it.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let _ = cmd.spawn();

    // Wait briefly for the daemon control plane to come online
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if let Ok(resp) = send_daemon_request(&config.daemon.control_addr, req).await {
            return Ok(resp);
        }
    }

    send_daemon_request(&config.daemon.control_addr, req).await.map_err(|e| {
        match control_port_problem(&config.daemon.control_addr) {
            Some(why) => e.context(why),
            None => e,
        }
    })
}

/// Why wsmd cannot use its control port, when that is the reason it does not answer.
fn control_port_problem(addr: &str) -> Option<String> {
    // Binding fails while another program has the port, and for ports Windows reserved.
    let e = std::net::TcpListener::bind(addr).err()?;
    Some(tr!("wsmd cannot use its control port {}: {}. Close the program that uses it, or set another `control_addr` under `[daemon]` in wsm.toml.", addr, e))
}

// Cold macOS 27 boots can take half an hour. A paused guest has already booted.
// Joining a boot started elsewhere spends only the remaining part of its budget.
fn guest_wait_secs(macos27: bool, state: wsm_hypervisor::VmState, uptime: u64) -> u64 {
    use wsm_hypervisor::VmState;
    const NORMAL: u64 = 180;
    const COLD: u64 = 35 * 60;
    match state {
        VmState::Stopped | VmState::Starting if macos27 => COLD,
        VmState::Running if macos27 => COLD.saturating_sub(uptime).max(NORMAL),
        _ => NORMAL,
    }
}

async fn guest_status(config: &WsmConfig) -> Result<VmStatusReport> {
    read_guest_status(send_with_startup_retries(config, &DaemonRequest::Status)).await
}

async fn read_guest_status(
    request: impl Future<Output = Result<DaemonResponse>>,
) -> Result<VmStatusReport> {
    match tokio::time::timeout(std::time::Duration::from_secs(10), request).await?? {
        DaemonResponse::Status(st) => Ok(st),
        DaemonResponse::Error { message } => anyhow::bail!("{message}"),
        _ => anyhow::bail!("{}", tr!("Unexpected response to VM status request")),
    }
}

fn check_boot_state(state: wsm_hypervisor::VmState, last_exit: Option<&str>) -> Result<()> {
    use wsm_hypervisor::VmState;
    match state {
        VmState::Starting | VmState::Running => Ok(()),
        _ => anyhow::bail!("{}", tr!("macOS is {}. {}", format_args!("{:?}", state), last_exit.unwrap_or(tr!("Check `wsm status`.")))),
    }
}

/// Why macOS stands still, and what to do.
fn disk_full_text(disk_image: &Path) -> String {
    tr!("macOS stands still because the drive with {} is full. Free some space there: macOS goes on where it was within a minute or so.", disk_image.display())
}

fn hypervisor_failed_text() -> &'static str {
    tr!("macOS stands still because this PC's hypervisor could not go on with it. Run `wsm stop`, then `wsm start`. If it happens again, run `wsm diagnostics`.")
}

fn gpu_driver_updated_text() -> &'static str {
    tr!("The graphics driver of this PC was updated while macOS ran, so heavy GPU work in Mac apps can fail. Run `wsm stop`, then `wsm start`.")
}

/// Tell the user of this PC something from the daemon, which has no console: macOS's app windows
/// only show a picture that stands still.
fn tell_user(message: &str) {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            MB_ICONWARNING, MB_SETFOREGROUND, MB_TOPMOST, MessageBoxW,
        };
        let text = windows::core::HSTRING::from(message);
        // The message waits for the user, and the daemon goes on.
        std::thread::spawn(move || unsafe {
            MessageBoxW(None, &text, windows::core::w!("Orchard"), MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST);
        });
    }
    #[cfg(not(windows))]
    {
        let args = ["--urgency=critical", "--app-name=Orchard", "Orchard", message];
        if let Ok(mut child) = std::process::Command::new("notify-send").args(args).spawn() {
            std::thread::spawn(move || child.wait());
        }
    }
}

/// Before macOS starts: say when it leaves the PC little memory. The start goes on.
fn note_short_memory(config: &WsmConfig) {
    use wsm_core::preflight::{SHARED_GRAPHICS_MB, memory_now, memory_short_at_start};
    let (guest, free) = (config.vm.memory_mb, memory_now().0);
    // Asking for the GPU starts its driver, so only where the answer matters.
    if !memory_short_at_start(guest, SHARED_GRAPHICS_MB, free) {
        return;
    }
    let caps = detect_host_capabilities();
    // WSL has memory of its own.
    if caps.hypervisor == wsm_core::HypervisorKind::WslKvm {
        return;
    }
    if memory_short_at_start(guest, 0, free) {
        eprintln!("{}", tr!("Note: macOS takes {} MB of memory, and only {} MB are free. Your PC may get slow. Close some programs, or give macOS less with `wsm resources --memory`.", guest, free));
    } else if config.gpu.backend != wsm_core::config::GpuBackendKind::Basic
        && wsm_hypervisor::reims_runtime_installed(config, caps.hypervisor)
        && starts_on_integrated_gpu(config)
    {
        eprintln!("{}", tr!("Note: macOS takes {} MB of memory and up to {} MB more for its graphics, and only {} MB are free. Your PC may get slow. Close some programs, or give macOS less with `wsm resources --memory`.", guest, SHARED_GRAPHICS_MB, free));
    }
}

/// Whether macOS will use reims-vgpu on a GPU that shares the PC's memory.
fn starts_on_integrated_gpu(config: &WsmConfig) -> bool {
    use wsm_core::gpu_fallback::{GpuFallbackState, GraphicsChoice, choose_graphics_with};
    let vk = probe_vulkan_with(i18n::format_message);
    let state = GpuFallbackState::load(&config.gpu_state_path());
    vk.selected().is_some_and(|gpu| gpu.device_type == "integrated")
        && choose_graphics_with(config.gpu.backend, true, &vk.floor(), &state, i18n::format_message).choice
            == GraphicsChoice::Reims
}

/// Exit code of a `wsm stop` that had to cut macOS's power.
const EXIT_CUT_OFF: i32 = 3;

/// Returns None only for the in-process simulator, which launches apps via wsmd.
/// A failed real boot must never fall through to a second launch via the daemon.
async fn wait_for_guest_reply(
    config: &WsmConfig,
    purpose: Probe,
    initial_status: Option<VmStatusReport>,
) -> Result<Option<ReadyGuest>> {
    use std::time::Duration;
    use tokio::time::timeout;
    use wsm_hypervisor::{VmBackendKind, VmState};
    let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
    // A paused guest cannot answer until resumed. Otherwise keep the fast path
    // even when a freshly started daemon has yet to discover a running guest.
    if initial_status.as_ref().is_none_or(|st| st.state != VmState::Paused)
        && let Some(reply) = ReadyGuest::probe(&agent, purpose).await
    {
        return Ok(Some(reply));
    }

    let addr = &config.daemon.control_addr;
    let st = match initial_status {
        Some(st) => st,
        None => guest_status(config).await?,
    };
    let request = match st.state {
        VmState::Paused => {
            eprintln!("{}", messages().resume);
            Some(DaemonRequest::ResumeVm)
        }
        VmState::Stopped => {
            eprintln!("{}", messages().start);
            if st.backend != VmBackendKind::InProcessSimulator {
                note_short_memory(config);
            }
            Some(DaemonRequest::StartVm { gui: false })
        }
        VmState::Running | VmState::Starting => None,
        VmState::Stopping => anyhow::bail!("{}", tr!("macOS is shutting down.")),
        VmState::Error => anyhow::bail!("{}", tr!("macOS failed. Check `wsm status` before restarting.")),
    };
    if let Some(req) = request {
        // Only status probes may autostart wsmd. Never retry a start on a lost reply.
        await_vm_transition(send_daemon_request(addr, &req)).await?;
    }
    if st.backend == VmBackendKind::InProcessSimulator {
        return Ok(None);
    }

    let limit = guest_wait_secs(config.uses_macos27(), st.state, st.uptime_secs);
    let started = Instant::now();
    let mut next_status = 5;
    let mut next_report = 60;
    eprintln!("{}", messages().waiting);
    let signed_out_probe = agent.clone();
    let mut probes = agent_client::BootProbes::new(agent, purpose);
    let wait = async {
        loop {
            let elapsed = started.elapsed().as_secs();
            if elapsed >= next_status {
                let status = timeout(Duration::from_secs(5), send_daemon_request(addr, &DaemonRequest::Status)).await??;
                match status {
                    DaemonResponse::Status(st) => {
                        check_boot_state(st.state, st.last_exit.as_deref())?;
                        if st.disk_full {
                            anyhow::bail!("{}", disk_full_text(&config.vm.disk_image));
                        }
                        if st.hypervisor_failed {
                            anyhow::bail!("{}", hypervisor_failed_text());
                        }
                    }
                    DaemonResponse::Error { message } => anyhow::bail!("{message}"),
                    _ => anyhow::bail!("{}", tr!("Unexpected response to VM status request")),
                }
                next_status = elapsed + 5;
            }
            if elapsed >= next_report {
                eprintln!("{} ({}/{} min)", messages().waiting, elapsed / 60, limit.div_ceil(60));
                next_report = (elapsed / 60 + 1) * 60;
            }
            if let Some(reply) = probes.next().await {
                return Ok(Some(reply));
            }
        }
    };
    if let Ok(result) = timeout(Duration::from_secs(limit), wait).await {
        return result;
    }
    if tokio::task::spawn_blocking(move || agent_client::agent_port_closed(&signed_out_probe)).await? {
        anyhow::bail!("{}", tr!("macOS is running, but orchard-agent did not answer within {} seconds. Usually nobody is signed in: macOS is at the login window. Sign in with `wsm login` or in `wsm view`, then run `wsm autologin --user <name>` so that macOS signs in by itself at the next start. If you are already signed in, run `wsm agent bootstrap`.", limit));
    }
    anyhow::bail!("{}", tr!("orchard-agent did not answer within {} seconds. Check `wsm status` or `wsm view --no-wait`.", limit))
}

async fn ensure_guest_reply(config: &WsmConfig, status: Option<VmStatusReport>) -> Option<ReadyGuest> {
    wait_for_guest_reply(config, Probe::Agent, status).await.unwrap_or_else(|e| {
        eprintln!("{}", tr!("wsm: {}", e));
        None
    })
}

async fn ensure_guest_ready(config: &WsmConfig) -> bool {
    ensure_guest_reply(config, None).await.is_some()
}

/// [`ensure_guest_ready`] plus waking the macOS display from standby, for commands that show
/// macOS windows.
async fn ensure_guest_display_ready(config: &WsmConfig) -> bool {
    prepare_app_launch(config, None).await.unwrap_or_else(|e| {
        eprintln!("{}", tr!("wsm: {}", e));
        false
    })
}

async fn prepare_app_launch(config: &WsmConfig, status: Option<VmStatusReport>) -> Result<bool> {
    let Some(reply) = wait_for_guest_reply(config, Probe::Window, status).await? else {
        return Ok(false);
    };
    reply.wake_display_if_needed().await?;
    Ok(true)
}

/// Whether orchard-agent answers. When it does not, make sure macOS runs and report false
/// without waiting: the agent starts at sign-in, and signing in needs the `wsm view` window.
async fn guest_signed_in(config: &WsmConfig) -> Result<bool> {
    use wsm_hypervisor::VmState;
    let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
    if ReadyGuest::probe(&agent, Probe::Agent).await.is_some() {
        return Ok(true);
    }
    let state = guest_status(config).await?.state;
    match state {
        VmState::Paused => return Ok(true),
        VmState::Stopped => {
            eprintln!("{}", messages().start);
            await_vm_transition(send_daemon_request(&config.daemon.control_addr, &DaemonRequest::StartVm { gui: false }))
                .await?;
        }
        _ => check_boot_state(state, None)?,
    }
    println!("{}", tr!("macOS is starting or waiting for you to sign in. Sign in in the window that opens."));
    Ok(false)
}

/// After StartVm was acknowledged, observe that boot without trying to start it again.
async fn wait_for_started_display(config: &WsmConfig) -> Result<()> {
    let status = read_guest_status(send_daemon_request(
        &config.daemon.control_addr,
        &DaemonRequest::Status,
    ))
    .await?;
    check_boot_state(status.state, status.last_exit.as_deref())?;
    let Some(reply) = wait_for_guest_reply(config, Probe::Window, Some(status)).await? else {
        anyhow::bail!("{}", tr!("Could not confirm a running macOS guest."));
    };
    reply.wake_display_if_needed().await
}

/// Commands that can start wsmd or the VM for this instance (and so need its ports).
fn may_start_vm(cmd: &Commands) -> bool {
    matches!(
        cmd,
        Commands::Start { .. }
            | Commands::View { .. }
            | Commands::Run { .. }
            | Commands::Apps { .. }
            | Commands::Shortcut { .. }
            | Commands::Shell { .. }
            | Commands::Exec { .. }
            | Commands::Install { .. }
            | Commands::Safari { .. }
            | Commands::Mcp { .. }
            | Commands::InstallOs { .. }
            | Commands::Macos27 { action: macos27::Macos27Command::Build { .. } | macos27::Macos27Command::Startup { .. } }
            | Commands::Repair
            | Commands::MountHost
            | Commands::Trim { .. }
            | Commands::SimTune
            | Commands::Ios { .. }
            | Commands::UpgradeMacos { .. }
            | Commands::Update
            | Commands::Autologin { .. }
            | Commands::Compact { .. }
    )
}

/// This instance's QEMU answers on its private QMP socket: the VM process is up, whatever
/// orchard-agent says. On Windows QEMU runs natively or inside WSL 2, so both are tried.
fn instance_qmp_alive(daemon: &wsm_core::DaemonConfig) -> bool {
    let mut endpoints = vec![daemon.qmp_endpoint(false)];
    if cfg!(windows) && !matches!(endpoints[0], wsm_core::QmpEndpoint::Tcp(_)) {
        endpoints.push(daemon.qmp_endpoint(true));
    }
    endpoints.iter().any(|ep| wsm_hypervisor::BlockingQmp::connect(ep).is_ok())
}

/// Check the selected instance without starting a daemon or changing its ports.
async fn current_vm_status(config: &WsmConfig) -> Option<VmStatusReport> {
    let request = send_daemon_request(&config.daemon.control_addr, &DaemonRequest::Status);
    match tokio::time::timeout(std::time::Duration::from_secs(2), request).await {
        Ok(Ok(DaemonResponse::Status(st))) => Some(st),
        _ => None,
    }
}

/// Port preflight (like WSM's SSH port move, PR #118): every loopback port this instance uses
/// (wsmd control, orchard-agent, QMP, VNC, WebDriver, host bridge) must be free and outside the
/// ranges Windows reserved for Hyper-V / WSL2 / WinNAT. A taken default moves to a free port
/// 100 (or a multiple) higher; the new ports are saved in this instance's wsm.toml and printed.
/// Return an existing VM's status for the first readiness check only. After port changes
/// or a daemon restart any earlier status would be stale.
async fn preflight_ports(config: &mut WsmConfig, cfg_path: &Path) -> Result<Option<VmStatusReport>> {
    use anyhow::Context as _;
    use std::collections::BTreeSet;
    use wsm_core::ports::{PortProblem, PortRole, excluded_port_ranges, host_port_free, instance_ports, plan_port_moves};

    // A running wsmd of this instance already holds its own ports; with the VM up, QEMU holds
    // the rest. Nothing to check then.
    let daemon_up = match current_vm_status(config).await {
        Some(st) => {
            if !matches!(st.state, wsm_hypervisor::VmState::Stopped | wsm_hypervisor::VmState::Error) {
                return Ok(Some(st));
            }
            true
        }
        None => {
            // A VM left running without its wsmd (or started by another tool) answers here.
            let addr = config.daemon.guest_agent_addr.clone();
            if tokio::task::spawn_blocking(move || agent_client::AgentClient::new(&addr).ping())
                .await
                .unwrap_or(false)
            {
                return Ok(None);
            }
            false
        }
    };
    let ours: BTreeSet<u16> = if daemon_up {
        instance_ports(&config.daemon)
            .into_iter()
            .filter(|(r, _)| matches!(r, PortRole::Control | PortRole::BridgeDrops | PortRole::BridgeWebdav))
            .map(|(_, p)| p)
            .collect()
    } else {
        BTreeSet::new()
    };
    let excluded = tokio::task::spawn_blocking(excluded_port_ranges).await.unwrap_or_default();
    let avoid = wsl::other_instance_ports(cfg_path);
    let old_control = config.daemon.control_addr.clone();
    let mut daemon = config.daemon.clone();
    let plan = plan_port_moves(&mut daemon, &excluded, &avoid, &ours, host_port_free);
    // Before moving anything, make sure the "taken" ports are not this instance's own VM: QEMU
    // holds the agent, VNC and WebDriver forwards while macOS boots (agent not answering yet),
    // while it is paused, and while no wsmd is watching it. Moving them then points every
    // command at ports nothing listens on.
    if !matches!(&plan, Ok(m) if m.is_empty()) {
        let ours = config.daemon.clone();
        let alive = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::task::spawn_blocking(move || instance_qmp_alive(&ours)),
        )
        .await;
        if matches!(alive, Ok(Ok(true))) {
            return Ok(None);
        }
    }
    match plan {
        Ok(moves) if moves.is_empty() => Ok(None),
        Ok(moves) => {
            for m in &moves {
                let reason = match m.reason {
                    PortProblem::InUse => tr!("in use by another program"),
                    PortProblem::Excluded => tr!("reserved by Windows (excluded port range)"),
                };
                let change = tr!(
                    "{} port {} is {}; using {} ({})",
                    i18n::translate(m.role.label()), m.from, reason, m.to, m.role.config_key(),
                );
                eprintln!("{}", tr!("wsm: {}", change));
            }
            config.daemon = daemon;
            config
                .save(cfg_path)
                .with_context(|| tr!("could not save the new ports in {}", cfg_path.display()))?;
            eprintln!("{}", tr!("wsm: saved the new ports in {}", cfg_path.display()));
            if daemon_up {
                // The idle wsmd still has the old ports; stop it and wait until it is gone, so
                // the next request starts a fresh one with the new ports.
                let _ = send_daemon_request(&old_control, &DaemonRequest::Shutdown).await;
                for _ in 0..50 {
                    if send_daemon_request(&old_control, &DaemonRequest::Status).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
            Ok(None)
        }
        Err(failures) => {
            let list: Vec<String> = failures
                .iter()
                .map(|f| tr!("{} port {} ({})", i18n::translate(f.role.label()), f.port, f.role.config_key()))
                .collect();
            anyhow::bail!(
                "{}", tr!("no free port found for: {}. Free those ports, or set other ones in {}{}", list.join(", "), cfg_path.display(), if cfg!(windows) {
                    tr!(" (see `netsh int ipv4 show excludedportrange protocol=tcp` for ports Windows reserved)")
                } else {
                    ""
                }))
        }
    }
}

/// `wsm ... | head` closes the pipe early, and `println!` then panics with "failed printing to
/// stdout". Exit quietly instead, as other command-line tools do; other panics keep the default
/// report.
fn quiet_on_closed_output() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("");
        if is_closed_output_panic(message) {
            std::process::exit(0);
        }
        default(info);
    }));
}

/// A panic from printing to a pipe the reader closed: EPIPE (32) on Unix, ERROR_NO_DATA (232) or
/// ERROR_BROKEN_PIPE (109) on Windows.
fn is_closed_output_panic(message: &str) -> bool {
    message.starts_with("failed printing to std")
        && ["(os error 32)", "(os error 232)", "(os error 109)"].iter().any(|code| message.ends_with(code))
}

fn main() -> std::process::ExitCode {
    quiet_on_closed_output();
    match run_cli() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            cli_help::print_runtime_error(&error);
            #[cfg(windows)]
            launch_notice::failed(&error);
            std::process::ExitCode::FAILURE
        }
    }
}

fn run_cli() -> Result<()> {
    // QEMU starts this for each connection macOS makes to the host bridge on the WSL2 backend.
    if let Some(port) = wsm_core::wsl::relay_port(std::env::args()) {
        return Ok(wsm_core::wsl::run_tcp_relay(port)?);
    }
    // Argument parsing and the command dispatcher need more stack than the 1 MiB main thread
    // Windows gives unoptimized builds, so run them on a thread with a larger stack there.
    // Linux keeps the main thread (8 MiB by default): winit's event loop must run on it.
    if !cfg!(windows) {
        return dispatch();
    }
    std::thread::Builder::new()
        .name("wsm-main".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(dispatch)?
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn dispatch() -> Result<()> {
    // Double-clicking wsm.exe in Explorer installs it (there is no terminal to type into).
    if std::env::args_os().len() == 1 && selfinstall::launched_from_explorer() {
        return selfinstall::double_click_install();
    }
    // Logs go to stderr: stdout carries command output and, for `wsm mcp`, the JSON-RPC stream.
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("warn".parse()?))
        .with_writer(std::io::stderr)
        .init();

    // Help, version and parse errors need neither a worker pool nor a guest.
    let cli = cli_help::parse_from(std::env::args_os().collect());
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(Box::pin(run(cli)))
}

async fn run(cli: Cli) -> Result<()> {
    let cfg_path = match cli.config {
        Some(p) => p,
        None => wsl::resolve_config_path(cli.instance.as_deref())?,
    };
    let _ = default_config_path;
    let mut config = WsmConfig::load_or_default(&cfg_path)?;
    let _ = CONFIG_PATH.set(cfg_path.clone());
    let _ = INSTANCE_NAME.set(cli.instance.clone().unwrap_or_else(wsl::default_instance));

    // Before anything can start wsmd or QEMU, make sure the instance's ports can be opened.
    let mut initial_status = if may_start_vm(&cli.command) {
        preflight_ports(&mut config, &cfg_path).await?
    } else {
        None
    };

    // Commands that keep macOS busy for a while must hold off idle auto-pause.
    let _heartbeat = matches!(
        cli.command,
        Commands::Run { .. }
            | Commands::Apps { .. }
            | Commands::Shortcut { .. }
            | Commands::Shell { .. }
            | Commands::Exec { .. }
            | Commands::Install { .. }
            | Commands::Trim { .. }
            | Commands::SimTune
            | Commands::Ios { .. }
            | Commands::UpgradeMacos { .. }
            | Commands::Safari { .. }
            | Commands::View { .. }
            | Commands::Start { gui: true, .. }
            | Commands::Autologin { .. }
            | Commands::Login(_)
            | Commands::Browser { mode: Some(_) }
            | Commands::Compact { .. }
            | Commands::Macos27 { action: macos27::Macos27Command::Build { .. } | macos27::Macos27Command::Startup { .. } }
    )
    .then(|| HeartbeatGuard::start(&config.daemon.control_addr));

    match cli.command {
        Commands::Daemon {
            headless,
            simulator,
        } => {
            let disk_image = config.vm.disk_image.clone();
            let daemon = WsmDaemon::new(config, simulator, headless);
            daemon.set_notices(wsm_daemon::UserNotices {
                ending: tr!("Shutting macOS down safely").to_string(),
                stands_still: Box::new(move |why| {
                    tell_user(&match why {
                        wsm_daemon::StandsStill::DiskFull => disk_full_text(&disk_image),
                        wsm_daemon::StandsStill::HypervisorFailed => hypervisor_failed_text().to_string(),
                    })
                }),
            });
            if simulator {
                daemon.vm.start().await?;
                daemon.connect_guest().await?;
            }
            daemon.serve_control_plane().await
        }
        Commands::Doctor => cmd_doctor(&config),
        Commands::InstallOs {
            macos,
            disk_gb,
            headless,
            force,
            manual,
            accept_macos_license,
            no_installer_cache,
            installer,
            no_wsl_distro,
        } => {
            let opts = InstallOsOptions { headless, force, manual, accept_macos_license, no_installer_cache, installer, no_wsl_distro };
            cmd_install_os(config, &cfg_path, &macos, disk_gb, opts).await
        }
        Commands::Repair => cmd_repair(config, &cfg_path).await,
        Commands::Setup { macos, download_installer: true, .. } => {
            let release = MacOsRelease::parse(&macos)?;
            match prepare_full_installer(release).await {
                Some((p, _)) => {
                    println!("{}", tr!("Ready: {}", p.display()));
                    Ok(())
                }
                None => anyhow::bail!("{}", tr!("the full installer was not downloaded")),
            }
        }
        Commands::Setup {
            macos,
            download,
            check_only,
            recovery_dmg,
            disk_image,
            qemu,
            opencore,
            ovmf_code,
            rebuild_opencore,
            download_installer: _,
        } => {
            cmd_setup(
                config,
                &cfg_path,
                &macos,
                download,
                check_only,
                recovery_dmg,
                disk_image,
                qemu,
                opencore,
                ovmf_code,
                rebuild_opencore,
            )
            .await
        }
        Commands::Init { write_opencore } => cmd_init(&config, &cfg_path, write_opencore).await,
        Commands::Start { gui, win_frame } => {
            if guest_status(&config).await.is_ok_and(|st| {
                st.state == wsm_hypervisor::VmState::Stopped
                    && st.backend != wsm_hypervisor::VmBackendKind::InProcessSimulator
            }) {
                note_short_memory(&config);
            }
            let resp = send_or_autostart(&config, &DaemonRequest::StartVm { gui }).await?;
            print_response(resp);
            if gui {
                wait_for_started_display(&config).await?;
                let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
                let _ = agent.exec_command(
                    "osascript",
                    &["-e".into(), "tell application \"Finder\" to activate".into()],
                );
                println!("{}", tr!("Opening borderless native macOS display window ({})...", config.daemon.vnc_addr));
                viewer::run_native_vnc_viewer(
                    &config.daemon.vnc_addr,
                    &config.daemon.guest_agent_addr,
                    "Orchard - macOS",
                    win_frame,
                )?;
            }
            Ok(())
        }
        Commands::View { addr, win_frame, desktop, no_wait } => {
            let addr = addr.unwrap_or_else(|| config.daemon.vnc_addr.clone());
            let local = !no_wait && (addr.starts_with("127.0.0.1:") || addr.starts_with("localhost:"));
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            let mut desktop_shown = false;
            if local && guest_signed_in(&config).await? {
                let _ = ensure_guest_display_ready(&config).await;
                if desktop {
                    desktop_shown = desktop_mode::show(&agent);
                    if !desktop_shown {
                        eprintln!("{}", tr!("wsm: could not show the Dock and desktop icons (is orchard-agent running? see `wsm agent status`)"));
                    }
                } else {
                    // A desktop session that ended without cleaning up: hide them again.
                    desktop_mode::restore(&agent);
                }
                let _ = agent.exec_command(
                    "osascript",
                    &["-e".into(), "tell application \"Finder\" to activate".into()],
                );
            }
            let title = if desktop { "Orchard - macOS Desktop" } else { "Orchard - macOS" };
            let result = viewer::run_native_vnc_viewer(
                &addr,
                &config.daemon.guest_agent_addr,
                title,
                win_frame,
            );
            if desktop_shown {
                desktop_mode::restore(&agent);
            }
            result
        }
        Commands::Stop { force } => {
            let request = DaemonRequest::StopVm { force, reads_cut_off: true };
            match send_daemon_request(&config.daemon.control_addr, &request).await? {
                DaemonResponse::Error { message } => anyhow::bail!("{message}"),
                DaemonResponse::CutOff { message } => {
                    eprintln!("{}", tr!("wsm: {}", message));
                    std::process::exit(EXIT_CUT_OFF);
                }
                resp => print_response(resp),
            }
            Ok(())
        }
        Commands::Pause => {
            let resp = send_daemon_request(&config.daemon.control_addr, &DaemonRequest::PauseVm).await?;
            print_response(resp);
            Ok(())
        }
        Commands::Resume => {
            let resp = send_daemon_request(&config.daemon.control_addr, &DaemonRequest::ResumeVm).await?;
            print_response(resp);
            Ok(())
        }
        Commands::Status { json } => {
            let _notice = update_check::ReleaseNotice::start(&config, json);
            if !json
                && let Ok(Some(setup)) = wsm_core::setup_state::load(&config.data_dir())
                && !setup.is_ready()
            {
                print_setup_status(&setup);
            }
            let Ok(status) =
                send_daemon_request(&config.daemon.control_addr, &DaemonRequest::Status).await
            else {
                if json {
                    println!("{}", serde_json::json!({"Status": {"state": "Unknown", "daemon_available": false}}));
                    return Ok(());
                }
                println!(
                    "{}", tr!("{} is not running (wsmd is not listening on {}). Start it with `wsm start`.", config.vm.name, config.daemon.control_addr));
                return Ok(());
            };
            if json {
                print_response(status);
                if let Ok(tel) =
                    send_daemon_request(&config.daemon.control_addr, &DaemonRequest::Telemetry)
                        .await
                {
                    print_response(tel);
                }
                return Ok(());
            }
            let v = serde_json::to_value(&status).unwrap_or_default();
            let st = v.get("Status").cloned().unwrap_or(v);
            let field = |k: &str| st.get(k).cloned().unwrap_or(serde_json::Value::Null);
            let state = field("state").as_str().unwrap_or("Unknown").to_string();
            let instance = INSTANCE_NAME.get().map(String::as_str).unwrap_or(wsl::DEFAULT_INSTANCE);
            println!("{instance}: {}", crate::i18n::translate(&state));
            println!(
                "{}", tr!("  Backend: {}   CPUs: {}   Memory: {} GiB   Uptime: {}", field("backend").as_str().unwrap_or("-"), field("vcpus").as_u64().unwrap_or(0), field("memory_mb").as_u64().unwrap_or(0) / 1024, human_duration(field("uptime_secs").as_u64().unwrap_or(0))));
            if let Some(exit) = field("last_exit").as_str() {
                println!("{}", tr!("  Last exit: {}", exit));
            }
            if field("disk_full") == true {
                println!("  {}", disk_full_text(&config.vm.disk_image));
            }
            if field("hypervisor_failed") == true {
                println!("  {}", hypervisor_failed_text());
            }
            if field("gpu_driver_updated") == true {
                println!("  {}", gpu_driver_updated_text());
            }
            let on_off = |b: bool| if b { tr!("on") } else { tr!("off") };
            println!(
                "{}", tr!("  Host drives: {} at /Volumes/Host   Interop: {}   Localhost forwarding: {}", if config.automount.enabled { tr!("mounted automatically") } else { tr!("manual (`wsm mount-host`)") }, on_off(config.interop.enabled), on_off(config.vm.localhost_forwarding)));
            // QEMU can accept connections while paused, but the agent cannot respond.
            if matches!(state.as_str(), "Running" | "Starting") {
                let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
                match agent.version() {
                    Ok(v) => println!(
                        "{}", tr!("  orchard-agent: {} (protocol {})", v.get("version").and_then(serde_json::Value::as_str).unwrap_or("?"), v.get("protocol").and_then(serde_json::Value::as_u64).unwrap_or(0))),
                    Err(_) if state == "Running" => {
                        println!("{}", tr!("  orchard-agent: not answering yet (macOS booting or signed out)"))
                    }
                    Err(_) => {}
                }
            }
            println!(
                "{}", tr!("  Control: {}   VNC: {}   WebDriver: {}", config.daemon.control_addr, config.daemon.vnc_addr, config.daemon.webdriver_url()));
            Ok(())
        }
        Commands::Apps { sync_shortcuts } => {
            // Resume an idle-paused VM (or start a stopped one) like `wsm exec` does.
            if let Some(reply) = ensure_guest_reply(&config, initial_status).await
                && let Ok(mut guest_apps) = reply.agent.list_installed_apps()
                && !guest_apps.is_empty()
            {
                let arm_only = wsm_integration::shortcuts::apple_silicon_only(&reply.agent, &guest_apps);
                // With --sync-shortcuts only the sync summary is printed.
                if !sync_shortcuts {
                    println!("{}", tr!("Installed macOS applications ({}):", guest_apps.len()));
                    for app in &guest_apps {
                        let note = if arm_only.contains(&app.path) {
                            format!("  [{}]", tr!("Apple silicon only: cannot run on this macOS"))
                        } else {
                            String::new()
                        };
                        println!(
                            "  - {:<24} {:<36} v{:<10} {}{note}",
                            app.name, app.bundle_id, app.version, app.path
                        );
                    }
                } else if !arm_only.is_empty() {
                    // No launchers for apps that cannot start; the sync removes those an earlier one wrote.
                    let names: Vec<&str> = guest_apps.iter().filter(|a| arm_only.contains(&a.path)).map(|a| a.name.as_str()).collect();
                    println!("{}", tr!("Left out {} apps built only for Apple silicon, which this macOS cannot run: {}", names.len(), names.join(", ")));
                    guest_apps.retain(|a| !arm_only.contains(&a.path));
                }
                #[cfg(target_os = "linux")]
                if sync_shortcuts {
                    // Linux: .desktop entries with real icons and a StartupWMClass that matches
                    // the viewer's window class.
                    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("wsm"));
                    let report = wsm_integration::linux_launchers::sync_linux_launchers(
                        &guest_apps,
                        &reply.agent,
                        &exe,
                        &launcher_instance(),
                    )?;
                    println!(
                        "{}", tr!("Synced {} launchers into {}", report.created_or_updated, report.target_dir.display()));
                    return Ok(());
                }
                #[cfg(target_os = "windows")]
                if sync_shortcuts {
                    let names: Vec<String> = guest_apps.iter().map(|a| a.name.clone()).collect();
                    return sync_windows_shortcuts(&names, &config.daemon.guest_agent_addr);
                }
                if sync_shortcuts {
                    let converted: Vec<wsm_proto::MacAppInfo> = guest_apps
                        .iter()
                        .map(|a| wsm_proto::MacAppInfo {
                            name: a.name.clone(),
                            display_name: Some(a.display_name.clone()),
                            bundle_id: a.bundle_id.clone(),
                            version: a.version.clone(),
                            bundle_path: a.path.clone(),
                            executable: Some(a.name.clone()),
                            icon_png: None,
                            document_extensions: vec![],
                            is_background_only: false,
                        })
                        .collect();
                    let report = sync_app_shortcuts(&converted, "wsm", None)?;
                    println!(
                        "{}", tr!("Synced {} native shortcuts into {}", report.created_or_updated, report.target_dir.display()));
                }
                return Ok(());
            }
            let resp = send_or_autostart(&config, &DaemonRequest::ListApps).await?;
            if let DaemonResponse::Apps(apps) = resp {
                println!("{}", tr!("Installed macOS applications ({}):", apps.len()));
                for app in &apps {
                    println!(
                        "  - {:<24} {:<30} v{}",
                        app.display_name.as_deref().unwrap_or(&app.name),
                        app.bundle_id,
                        app.version
                    );
                }
                #[cfg(target_os = "windows")]
                if sync_shortcuts {
                    let names: Vec<String> = apps.iter().map(|a| a.name.clone()).collect();
                    return sync_windows_shortcuts(&names, &config.daemon.guest_agent_addr);
                }
                if sync_shortcuts {
                    let report = sync_app_shortcuts(&apps, "wsm", None)?;
                    println!(
                        "{}", tr!("Synced {} native shortcuts into {}", report.created_or_updated, report.target_dir.display()));
                }
            } else {
                print_response(resp);
            }
            Ok(())
        }
        Commands::Run {
            target,
            gui,
            win_frame,
            window_id,
            handoff,
            args,
        } => {
            // Terminal / zsh / bash replaces the current PowerShell view inline by default (WSL-style),
            // unless `--gui` is explicitly passed to launch macOS Terminal.app.
            let is_terminal = matches!(
                target.to_ascii_lowercase().as_str(),
                "terminal" | "terminal.app" | "com.apple.terminal" | "zsh" | "bash" | "sh" | "shell"
            );
            if is_terminal && !gui {
                if wait_for_guest_reply(&config, Probe::Agent, initial_status).await?.is_none() {
                    anyhow::bail!("{}", tr!("A macOS shell needs a running macOS guest."));
                }
                return shell::run_inline_macos_shell(&config.daemon.guest_agent_addr, None);
            }
            #[cfg(target_os = "windows")]
            if release_private_console() && window_id.is_none() {
                launch_notice::begin(&target);
            }
            let candidate = PathBuf::from(&target);
            let ext = candidate
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            let launch_target = if window_id.is_none() && candidate.exists() && matches!(ext.as_str(), "dmg" | "pkg" | "app") {
                let abs = std::fs::canonicalize(&candidate).unwrap_or(candidate);
                let inspection = inspect_apple_package(&abs)?;
                println!(
                    "{}", tr!("Detected {} ({}) - {} [{}]", format_args!("{:?}", inspection.kind), abs.file_name().and_then(|n| n.to_str()).unwrap_or(&target), inspection.details, if inspection.valid_signature { tr!("VALID") } else { tr!("UNVERIFIED") }));
                if ensure_guest_reply(&config, initial_status.take()).await.is_none() {
                    anyhow::bail!(
                        "{}", tr!("macOS is not ready to install {}. Check `wsm status` and sign in with `wsm login`.", abs.display()));
                }
                parity::cmd_install_live(&config, &abs, false)?;

                if let Some(app_info) = inspection.app_info {
                    app_info.name
                } else {
                    abs.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&target)
                        .split('-')
                        .next()
                        .unwrap_or(&target)
                        .to_string()
                }
            } else {
                target
            };

            // Host files and folders (`D:\src\app`, `./notes.txt`) become their macOS paths under
            // /Volumes/Host, like `wsl` does; URLs and macOS paths pass through unchanged.
            let args: Vec<String> = args.into_iter().map(|a| host_arg_to_guest(&config, &a)).collect();
            let first_arg = args.first().map(|s| s.as_str());
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            if prepare_app_launch(&config, initial_status).await? {
                if let Some(u) = first_arg
                    && let Some(port) = extract_localhost_port(u)
                {
                    let _ = agent.forward_localhost_port(port);
                }
                if window_id.is_none() && parity::is_xcode_target(&launch_target) {
                    parity::prepare_xcode_launch(&config);
                }
                println!(
                    "{}", tr!("Launching '{}' in Seamless App-Only Mode (zero macOS desktop chrome)...", launch_target));
                viewer::run_seamless_app_viewer(
                    &config.daemon.vnc_addr,
                    &config.daemon.guest_agent_addr,
                    &launch_target,
                    first_arg,
                    win_frame,
                    window_id.map(|id| viewer::BoundWindow { id, handoff }),
                )?;
                return Ok(());
            }

            let resp = send_daemon_request(
                &config.daemon.control_addr,
                &DaemonRequest::LaunchApp {
                    target: launch_target,
                    args,
                },
            )
            .await?;
            print_response(resp);
            Ok(())
        }
        Commands::Shell { gui, win_frame, cd } => {
            let cd = cd.map(|d| translate_host_dir(&config, &d));
            let ready = if gui {
                prepare_app_launch(&config, initial_status).await?
            } else {
                wait_for_guest_reply(&config, Probe::Agent, initial_status).await?.is_some()
            };
            if !ready {
                anyhow::bail!("{}", tr!("A macOS shell needs a running macOS guest."));
            }
            if gui {
                viewer::run_seamless_app_viewer(
                    &config.daemon.vnc_addr,
                    &config.daemon.guest_agent_addr,
                    "Terminal",
                    None,
                    win_frame,
                    None,
                )?;
                Ok(())
            } else {
                shell::run_inline_macos_shell(&config.daemon.guest_agent_addr, cd.as_deref())
            }
        }
        Commands::Shortcut { app, desktop } => {
            // The app's icon comes from macOS: wake the VM if it is paused.
            let _ = ensure_guest_reply(&config, initial_status).await;
            create_windows_app_shortcut(&app, desktop, &config.daemon.guest_agent_addr)?;
            Ok(())
        }
        Commands::Windows => {
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            let wins = agent.list_windows()?;
            println!("{}", tr!("Live macOS application windows ({}):", wins.len()));
            for w in wins {
                println!(
                    "  [id={}] {:<18} ({}x{} at {},{})  \"{}\"",
                    w.id, w.owner, w.w, w.h, w.x, w.y, w.title
                );
            }
            Ok(())
        }
        Commands::Browser { mode } => browser::configure(&config, mode).await,
        Commands::HostDesktop { stop, all_displays } => host_desktop::run(&config, stop, all_displays).await,
        Commands::Login(login) => {
            let instance = INSTANCE_NAME.get().map(String::as_str).unwrap_or(wsl::DEFAULT_INSTANCE);
            let registered = cfg_path == wsl::instance_config_path(instance);
            login.run(config, registered).await
        }
        Commands::MountHost => {
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            let res = agent.setup_host_integration(config.daemon.bridge_webdav_port)?;
            if res.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                anyhow::bail!(
                    "{}", tr!("macOS could not mount the host share: {}. Is wsmd running (`wsm status`)?", res.get("error").and_then(serde_json::Value::as_str).unwrap_or_else(|| tr!("unknown error"))));
            }
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        Commands::Devices { action } => cmd_devices(config, &cfg_path, action).await,
        Commands::Airdrop { action } => airdrop::cmd_airdrop(&config, action).await,
        Commands::AppleId { action } => apple_id::cmd_apple_id(&config, action).await,
        Commands::Wsl { action } => wsl_store::cmd_wsl(config, &cfg_path, action).await,
        Commands::Install { path, inspect_only, accept_xcode_license } => {
            if let Ok(inspection) = inspect_apple_package(&path) {
                println!("{}", tr!("Package Inspection:"));
                println!("{}", tr!("  Path:      {}", inspection.path));
                println!("{}", tr!("  Kind:      {}", format_args!("{:?}", inspection.kind)));
                println!("{}", tr!("  Size:      {} bytes", inspection.size_bytes));
                println!("{}", tr!("  Signature: {}", if inspection.valid_signature { tr!("VALID") } else { tr!("UNVERIFIED") }));
                println!("{}", tr!("  Details:   {}", inspection.details));
            }
            if !inspect_only {
                if ensure_guest_reply(&config, initial_status).await.is_none() {
                    anyhow::bail!(
                        "{}", tr!("macOS is not ready. Check `wsm status` and sign in with `wsm login`, then retry."));
                }
                parity::cmd_install_live(&config, &path, accept_xcode_license)?;
            }
            Ok(())
        }
        Commands::VmCmd => parity::cmd_vm_cmd(&config),
        Commands::Resources {
            cpus,
            memory,
            resolution,
            ui_scale,
            disk_gb,
        } => {
            let others = cpus.is_some() || memory.is_some() || resolution.is_some() || ui_scale.is_some();
            if let Some(gb) = disk_gb {
                parity::cmd_grow_disk(&config, gb).await?;
                if !others {
                    return Ok(());
                }
            }
            parity::cmd_resources(config, &cfg_path, cpus, memory, resolution, ui_scale)
        }
        Commands::Trim { password, force } => parity::cmd_trim(&config, password, force),
        Commands::SimTune => parity::cmd_sim_tune(&config),
        Commands::Ios { action } => {
            let Some(reply) = ensure_guest_reply(&config, initial_status).await else {
                anyhow::bail!("{}", tr!("macOS is not ready. Check `wsm status` and sign in with `wsm login`."));
            };
            let agent = &reply.agent;
            match action {
                IosCommands::Setup => ios::setup(agent),
                IosCommands::List => ios::list(agent),
                IosCommands::Boot { device, headless } => {
                    let d = ios::boot(agent, device.as_deref())?;
                    println!("{}", tr!("{} is running.", d.name));
                    if headless || !ensure_guest_display_ready(&config).await {
                        return Ok(());
                    }
                    viewer::run_seamless_app_viewer(
                        &config.daemon.vnc_addr,
                        &config.daemon.guest_agent_addr,
                        "Simulator",
                        None,
                        false,
                        None,
                    )
                }
                IosCommands::Open { url } => {
                    // The simulator shares macOS's network: forward host localhost dev servers.
                    if let Some(port) = extract_localhost_port(&url) {
                        let _ = agent.forward_localhost_port(port);
                    }
                    ios::open_url(agent, &url)
                }
                IosCommands::Install { app } => {
                    let abs = std::fs::canonicalize(&app)
                        .map_err(|e| anyhow::anyhow!("{}: {e}", app.display()))?;
                    // host_to_guest strips the verbatim prefix canonicalize() adds on Windows.
                    let guest = translate_host_dir(&config, &abs.to_string_lossy());
                    ios::install(agent, &guest)
                }
                IosCommands::Launch { bundle_id } => ios::launch(agent, &bundle_id),
                IosCommands::Screenshot { file } => ios::screenshot(agent, &file),
                IosCommands::Shutdown => ios::shutdown(agent),
            }
        }
        Commands::RegisterShell => parity::cmd_register_shell(),
        Commands::Compact { installers: true, .. } => parity::cmd_delete_installers(&config),
        Commands::Compact { free_space: true, .. } => parity::cmd_free_space(&config),
        Commands::Compact { .. } => parity::cmd_compact(&config),
        Commands::Diagnostics => parity::cmd_diagnostics(&config, &cfg_path),
        Commands::Autologin {
            user,
            password,
            disable,
        } => {
            // Wake a paused macOS first.
            let _ = ensure_guest_reply(&config, initial_status).await;
            let saved = || provision::load_account(&config.data_dir()).filter(|a| a.user == user).map(|a| a.password);
            let pw = match password.or_else(saved) {
                Some(p) => p,
                None => read_password_masked(tr!("macOS password: "))?,
            };
            parity::cmd_autologin(&config, &user, &pw, disable)
        }
        Commands::Macos27 { action } => macos27::run(config, &cfg_path, action, initial_status).await,
        Commands::UpgradeMacos { version, fetch, list, accept_macos_license } => {
            // Wake a paused VM (or start a stopped one) and wait for orchard-agent.
            if ensure_guest_reply(&config, initial_status).await.is_none() {
                anyhow::bail!(
                    "{}", tr!("orchard-agent is not reachable at {}. Sign in to macOS (`wsm view`) and try again.", config.daemon.guest_agent_addr));
            }
            parity::cmd_upgrade_macos(&config, version, fetch, list, accept_macos_license).await
        }
        Commands::Exec {
            user,
            cwd,
            timeout,
            wsl,
            command,
        } => {
            let Some(reply) = ensure_guest_reply(&config, initial_status).await else {
                anyhow::bail!("{}", tr!("macOS is not ready. Check `wsm status` and sign in with `wsm login`."));
            };
            // Like WSL: with --cd use that directory, otherwise (for `wsm <program>`) start in
            // the current host directory when it is reachable from macOS.
            let explicit_cwd = cwd.clone();
            let cwd = match cwd {
                Some(d) => Some(translate_host_dir(&config, &d)),
                None if wsl => std::env::current_dir()
                    .ok()
                    .map(|d| translate_host_dir(&config, &d.display().to_string()))
                    .filter(|d| d.starts_with("/Volumes/")),
                None => None,
            };
            let (program, argv, shell) = match user {
                Some(u) => {
                    let mut a = vec!["-n".to_string(), "-H".into(), "-u".into(), u, "--".into()];
                    a.extend(command);
                    ("sudo".to_string(), a, false)
                }
                // `wsm exec "a | b"` (one argument) runs through zsh; more arguments are an argv.
                None => {
                    let mut args = command.into_iter();
                    let program = args.next().expect("Clap requires a guest command");
                    let shell = args.len() == 0 && !wsl;
                    (program, args.collect(), shell)
                }
            };
            let agent = reply.agent;
            let implicit_cwd = explicit_cwd.is_none();
            let run = |cwd: Option<&str>| {
                agent.exec_with(
                    &program,
                    &argv,
                    shell,
                    cwd,
                    &[],
                    std::time::Duration::from_secs(timeout),
                )
            };
            let r = match run(cwd.as_deref()) {
                // The current host folder is not mounted in macOS right now: like WSL with an
                // unreachable folder, fall back to the home directory.
                Err(e) if implicit_cwd && cwd.is_some() && e.to_string().contains("cwd") => run(None)?,
                other => other?,
            };
            use std::io::Write as _;
            std::io::stdout().write_all(r.stdout.as_bytes())?;
            std::io::stderr().write_all(r.stderr.as_bytes())?;
            if r.timed_out {
                eprintln!("{}", tr!("wsm: command timed out after {}s", timeout));
            }
            if r.exit_code != 0 {
                std::process::exit(r.exit_code);
            }
            Ok(())
        }
        Commands::List {
            verbose,
            running,
            quiet,
            online,
            all: _,
        } => wsl::cmd_list(verbose, running, quiet, online).await,
        Commands::Shutdown => wsl::cmd_shutdown().await,
        Commands::Export { name, file } => wsl::cmd_export(&name, &file).await,
        Commands::Import {
            name,
            install_dir,
            file,
            in_place,
        } => wsl::cmd_import(&name, &install_dir, &file, in_place).await,
        Commands::Unregister { name, yes } => wsl::cmd_unregister(&name, yes).await,
        Commands::SetDefault { name } => wsl::cmd_set_default(&name),
        Commands::Agent { action } => match action {
            AgentCommands::Install => parity::cmd_agent_install(&config).await,
            AgentCommands::Status => {
                let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
                let v = agent.version()?;
                println!("{}", tr!("orchard-agent at {}: {}", config.daemon.guest_agent_addr, v));
                match agent.activity() {
                    Ok(a) => println!(
                        "{}", tr!("activity: {} app windows, {} shells, {} commands, {} WebDriver sessions", a.app_windows, a.shell_sessions, a.running_execs, a.webdriver_sessions)),
                    Err(e) => println!("{}", tr!("activity: unavailable ({})", e)),
                }
                Ok(())
            }
            AgentCommands::Bootstrap => parity::cmd_agent_bootstrap(&config),
        },
        Commands::SelfCmd { action } => match action {
            SelfCommands::Install { dir, no_qemu } => selfinstall::install(dir, no_qemu),
            SelfCommands::Uninstall { dir } => selfinstall::uninstall(dir),
        },
        Commands::Update => {
            if ensure_guest_reply(&config, initial_status).await.is_none() {
                anyhow::bail!("{}", tr!("macOS is not ready. Check `wsm status` and sign in with `wsm login`."));
            }
            parity::cmd_agent_install(&config).await
        }
        Commands::Path { input, to_host } => {
            let caps = detect_host_capabilities();
            let translator = PathTranslator::new(caps.os, config.shared_folders.clone());
            if to_host {
                println!("{}", translator.guest_to_host(&input).display());
            } else {
                println!("{}", translator.host_to_guest(&input));
            }
            Ok(())
        }
        Commands::Gpu { action } => match action {
            GpuCommands::Info => {
                let info = probe_vulkan_with(i18n::format_message);
                let caps = detect_host_capabilities();
                println!("{}", tr!("=== Orchard host GPU check ==="));
                println!("{}", tr!("  Vulkan loader:     {} [{}]", info.library_name, if info.loader_found { tr!("found") } else { tr!("MISSING") }));
                println!(
                    "{}", tr!("  Instance API:      {}", info.instance_api_version.as_deref().unwrap_or("N/A")));
                if info.devices.is_empty() {
                    println!("{}", tr!("  GPUs:              none reported"));
                }
                for (i, d) in info.devices.iter().enumerate() {
                    println!(
                        "{}", tr!("  GPU {}{}:            {} ({}, {}, id {}:{})", i, if info.selected_device == Some(i) { "*" } else { " " }, d.name, d.vendor, i18n::translate(&d.device_type), format_args!("{:04x}", d.vendor_id), format_args!("{:04x}", d.device_id)));
                    println!(
                        "{}", tr!("                     Vulkan {}, driver {}, shaderInt64 {}, reims-vgpu floor {}", d.api_version, d.driver_version, if d.shader_int64 { tr!("yes") } else { tr!("no") }, if d.meets_reims_floor { "OK" } else { tr!("BELOW") }));
                }
                println!(
                    "{}", tr!("  GPU check:         {}", match &info.problem {
                        None => tr!("PASS (Vulkan 1.3 + shaderInt64)").to_string(),
                        Some(p) => tr!("FAIL: {}", p),
                    }));
                print_graphics_choice(&config, &caps, &info);
                if current_vm_status(&config).await.is_some_and(|s| s.gpu_driver_updated) {
                    println!("  {}", gpu_driver_updated_text());
                }
                if let Some((_, status)) = gpu_install::low_latency_status(&config, info.selected().map(|d| d.vendor_id)) {
                    println!("{}", tr!("  Low-latency video:  {}", status));
                }
                Ok(())
            }
            GpuCommands::Encoder => {
                let result = probe_guest_encoder(&config).await;
                if result.is_err() {
                    let vendor = wsm_gpu::probe_vulkan().selected().map(|d| d.vendor_id);
                    match gpu_install::low_latency_status(&config, vendor) {
                        Some((false, why)) => eprintln!("{}", tr!("  Low-latency video:  {}", why)),
                        Some((true, _)) => {}
                        None => eprintln!("{}", tr!("Low-latency video needs reims-vgpu graphics: see `wsm gpu info`.")),
                    }
                }
                result
            }
            GpuCommands::Reset => {
                use wsm_core::gpu_fallback::GpuFallbackState;
                let path = config.gpu_state_path();
                let mut st = GpuFallbackState::load(&path);
                let had = st.fallback.take();
                st.clear();
                st.save(&path)?;
                match had {
                    Some(fb) => println!(
                        "{}", tr!("Cleared the automatic switch to basic graphics (it happened after {}). The next start of macOS uses the GPU again (`wsm stop` then start to apply now).", fb.reason)),
                    None => println!("{}", tr!("No automatic graphics fallback was recorded.")),
                }
                Ok(())
            }
            GpuCommands::Install { from, qemu, download, nightly, remove } => {
                let running = current_vm_status(&config).await.is_some_and(|s| s.pid.is_some());
                if remove {
                    gpu_install::remove(&mut config, &cfg_path, running).await
                } else {
                    gpu_install::install(&mut config, &cfg_path, from, qemu, download.then_some(nightly), running).await
                }
            }
            GpuCommands::Bench {
                shaders,
                width,
                height,
            } => cmd_gpu_bench(&config, shaders, width, height),
        },
        Commands::Safari {
            url,
            webdriver,
            win_frame,
        } => {
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            let ready = prepare_app_launch(&config, initial_status).await?;
            if webdriver {
                if !ready {
                    anyhow::bail!("{}", tr!("macOS is not ready, so safaridriver cannot start. Check `wsm status`."));
                }
                let wd = webdriver::SafariWebDriverClient::new(config.daemon.webdriver_url());
                wd.ensure_guest_safaridriver(&agent).await?;
                if !wd.status_ready().await {
                    anyhow::bail!(
                        "{}", tr!("safaridriver did not become ready. In macOS enable Safari > Settings > Developer > Allow remote automation."));
                }
                println!("{}", tr!("Safari WebDriver ready at {}", config.daemon.webdriver_url()));
            }
            if ready {
                if let Some(port) = extract_localhost_port(&url) {
                    let _ = agent.forward_localhost_port(port);
                }
                println!("{}", tr!("Opening Safari ({}) in Seamless App-Only Mode...", url));
                viewer::run_seamless_app_viewer(
                    &config.daemon.vnc_addr,
                    &config.daemon.guest_agent_addr,
                    "Safari",
                    Some(&url),
                    win_frame,
                    None,
                )?;
                return Ok(());
            }
            let resp = send_daemon_request(
                &config.daemon.control_addr,
                &DaemonRequest::LaunchApp {
                    target: "com.apple.Safari".into(),
                    args: vec![url],
                },
            )
            .await?;
            print_response(resp);
            Ok(())
        }
        Commands::Mcp {
            webdriver_url,
            output_dir,
        } => {
            let output_dir = output_dir.unwrap_or_else(mcp::default_mcp_output_dir);
            let webdriver_url = webdriver_url.unwrap_or_else(|| config.daemon.webdriver_url());
            mcp::run_mcp_server(config, webdriver_url, output_dir).await
        }
        Commands::BenchApps { dir, frames } => cmd_bench_apps(config, &dir, frames).await,
    }
}

async fn probe_guest_encoder(config: &WsmConfig) -> Result<()> {
    use anyhow::Context as _;
    let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
    let reply = tokio::task::spawn_blocking(move || {
        agent.request(serde_json::json!({"cmd": "probe_video_encoder", "verify_frame": true}))
    })
    .await?
    .context("Could not query the running orchard-agent for video encoder support")?;

    if reply["ok"] != true {
        let reason = reply["error"].as_str().unwrap_or("invalid guest reply");
        if reason == "unknown cmd: probe_video_encoder" {
            anyhow::bail!("The running orchard-agent is too old to check video encoder support.");
        }
        anyhow::bail!("Video encoder probe failed: {reason}");
    }
    match (reply["stage"].as_str(), reply["status"].as_i64()) {
        (Some("prepare"), Some(0)) => {
            println!("Low-latency hardware H.264 session prepared; frames not verified.");
            Ok(())
        }
        (Some("frame"), Some(0)) if reply["bytes"].as_u64().is_some_and(|bytes| bytes > 0) => {
            println!("Low-latency hardware H.264 encoded one synthetic frame in the macOS guest. Skydive not tested.");
            Ok(())
        }
        (Some(stage @ ("create" | "prepare")), Some(status)) if status != 0 => {
            anyhow::bail!("Low-latency hardware H.264 is unavailable in the macOS guest ({stage}: OSStatus {status}).");
        }
        (Some(stage @ ("configure" | "buffer" | "submit" | "callback")), Some(status)) if status != 0 => {
            anyhow::bail!("Low-latency hardware H.264 frame check failed ({stage}: OSStatus {status}).");
        }
        (Some("timeout"), None) => anyhow::bail!("Timed out checking a low-latency H.264 frame in the macOS guest."),
        (Some("invalid_frame"), None) => anyhow::bail!("The encoder did not return a valid nonempty H.264 sample."),
        (Some("busy"), None) => anyhow::bail!("A video encoder check is already running in the macOS guest."),
        _ => anyhow::bail!("Invalid video encoder probe reply from orchard-agent."),
    }
}

fn cmd_doctor(config: &WsmConfig) -> Result<()> {
    let caps = detect_host_capabilities();
    let vk = probe_vulkan_with(i18n::format_message);
    let qemu_spec = build_macos_qemu_command(config, caps.os, caps.hypervisor);

    println!("{}", tr!("=== WSM-RS Host Diagnostics ==="));
    #[cfg(target_os = "linux")]
    if let Err(e) = viewer_linux::check_desktop() {
        println!("{}", tr!("warning: {}", e));
    }
    println!("{}", tr!("  Host OS:            {} ({})", format_args!("{:?}", caps.os), caps.os_version));
    println!("{}", tr!("  Architecture:       {}", caps.arch));
    println!("{}", tr!("  Logical CPUs:       {} (recommended VM vCPUs: {})", caps.logical_cpus, caps.recommended_vcpus));
    println!(
        "{}", tr!("  System Memory:      {} MiB total / {} MiB available (recommended VM RAM: {} MiB)", caps.total_memory_mb, caps.available_memory_mb, caps.recommended_memory_mb));
    println!(
        "{}", tr!("  Hypervisor:         {} [{}]", format_args!("{:?}", caps.hypervisor), if caps.hypervisor_available { tr!("READY") } else { tr!("NOT AVAILABLE") }));
    if caps.os == wsm_core::HostOs::Linux
        && let Some(clock) = wsm_core::preflight::clock_source().filter(|c| wsm_core::preflight::clock_is_untrusted(c))
    {
        println!("  {}", tr!("warning: Linux keeps time by {} instead of the CPU's own clock (TSC), usually because it found that clock unreliable. macOS can then restart over and over with a kernel panic. A BIOS/UEFI update of the PC often helps.", clock));
    }
    if let Some(cpu) = wsm_core::preflight::check_avx2_with(wsm_core::preflight::host_has_avx2(), i18n::format_message) {
        println!("  {}", tr!("warning: {}", cpu.detail));
    }
    println!(
        "{}", tr!("  Apple SMC key:      {}", i18n::translate(&wsm_core::smc_key::smc_key_status())));
    println!(
        "{}", tr!("  Vulkan Loader:      {} [{}] (API: {})", vk.library_name, if vk.loader_found { tr!("READY") } else { tr!("MISSING") }, vk.instance_api_version.as_deref().unwrap_or("N/A")));
    match vk.selected() {
        Some(d) => println!(
            "{}", tr!("  GPU:                {} ({}, {}) Vulkan {}, driver {}", d.name, d.vendor, i18n::translate(&d.device_type), d.api_version, d.driver_version)),
        None => println!("{}", tr!("  GPU:                none reported by Vulkan")),
    }
    println!(
        "{}", tr!("  GPU check:          {}", match &vk.problem {
            None => tr!("PASS (Vulkan 1.3 + shaderInt64)").to_string(),
            Some(p) => tr!("FAIL: {}", p),
        }));
    println!(
        "{}", tr!("  reims-vgpu:         {}", caps.reims_rom_path
            .as_ref()
            .map(|p| tr!("installed ({})", p.display()))
            .unwrap_or_else(|| tr!("not installed (ReimsGraphics.rom missing)").into())));
    print_graphics_choice(config, &caps, &vk);
    println!(
        "{}", tr!("  QEMU Binary:        {}", config
            .vm
            .qemu_binary
            .as_ref()
            .or(caps.qemu_path.as_ref())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| tr!("Not found in PATH (install QEMU for full VM mode)").into())));
    println!("{}", tr!("  Display Server:     {}", caps.display_server));
    println!("{}", tr!("  Audio Backend:      {}", caps.audio_backend));
    println!("{}", tr!("  VirtIO-vsock:       {}", if caps.vsock_supported { tr!("Supported") } else { tr!("TCP Fallback") }));
    println!("{}", tr!("  QEMU Preview Args:  {} args configured", qemu_spec.args.len()));
    usb::print_usb_doctor(config, &caps);
    Ok(())
}

/// `qemu-img` used to convert the recovery image and create the disk.
fn qemu_img_path() -> PathBuf {
    if cfg!(target_os = "windows") {
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("runtime").join("qemu").join("qemu-img.exe")))
            .filter(|p| p.is_file());
        // Next to wsm, then the QEMU install folders (official installer, Scoop, MSYS2), then
        // PATH; the official installer's folder is the fallback the error message names.
        let path_dirs = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .unwrap_or_default();
        let dirs = wsm_core::config::windows_qemu_dirs(|k| std::env::var_os(k));
        let fallback = dirs[0].join("qemu-img.exe");
        bundled
            .or_else(|| {
                dirs.iter()
                    .chain(path_dirs.iter())
                    .map(|d| d.join("qemu-img.exe"))
                    .find(|p| p.is_file())
            })
            .unwrap_or(fallback)
    } else {
        PathBuf::from("qemu-img")
    }
}

/// Whether `prog` exists as given or, for a bare name, somewhere on PATH.
fn program_available(prog: &Path) -> bool {
    if prog.components().count() > 1 {
        return prog.is_file();
    }
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|d| {
            d.join(prog).is_file() || (cfg!(windows) && d.join(prog).with_extension("exe").is_file())
        })
    })
}

/// `wsm install-os` preflight: disk space on the target drive, memory, hypervisor, and
/// qemu-img. Prints every check; fails on a failed check unless `force`.
fn install_preflight(
    config: &WsmConfig,
    release: MacOsRelease,
    disk_gb: u32,
    recovery_dir: &Path,
    qemu_img: &Path,
    force: bool,
) -> Result<()> {
    use wsm_core::preflight::{CheckStatus, PreflightCheck, has_failures, install_preflight_with};
    let caps = detect_host_capabilities();
    let recovery_cached = recovery_dir.join("BaseSystem.img").is_file()
        || recovery_dir.join("BaseSystem.dmg").is_file();
    let mut checks = install_preflight_with(
        &caps,
        config.vm.memory_mb,
        &config.vm.disk_image,
        disk_gb,
        recovery_dir,
        recovery_cached,
        i18n::format_message,
    );
    if release != MacOsRelease::Monterey {
        checks.extend(wsm_core::preflight::check_avx2_with(
            wsm_core::preflight::host_has_avx2(),
            i18n::format_message,
        ));
    }
    checks.push(if program_available(qemu_img) {
        PreflightCheck {
            name: "qemu-img",
            status: CheckStatus::Ok,
            detail: qemu_img.display().to_string(),
            fix: None,
        }
    } else {
        PreflightCheck {
            name: "qemu-img",
            status: CheckStatus::Fail,
            detail: tr!("{} not found", qemu_img.display()),
            fix: Some(if cfg!(windows) {
                tr!("Install QEMU: `winget install SoftwareFreedomConservancy.QEMU` (or `wsm self install`).").into()
            } else {
                tr!("Install your distribution's QEMU utilities (Debian/Ubuntu: `sudo apt install qemu-utils`).").into()
            }),
        }
    });
    // The VM does not start without the key: say so before the long download, not after it.
    checks.push(match wsm_core::smc_key::load_apple_smc_key() {
        Ok(_) => PreflightCheck {
            name: "SMC key",
            status: CheckStatus::Ok,
            detail: "READY".into(),
            fix: None,
        },
        Err(e) => PreflightCheck {
            name: "SMC key",
            status: CheckStatus::Fail,
            detail: e.to_string().replace('\n', "\n                     "),
            fix: None,
        },
    });
    println!("{}", tr!("Preflight:"));
    for c in &checks {
        let tag = match c.status {
            CheckStatus::Ok => "OK  ",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
        };
        println!("  [{tag}] {:<11} {}", i18n::translate(c.name), c.detail);
        if let Some(fix) = &c.fix {
            println!("         {:<11} {fix}", "");
        }
    }
    if has_failures(&checks) {
        if force {
            println!("{}", tr!("Continuing anyway (--force)."));
        } else {
            anyhow::bail!(
                "{}", tr!("preflight failed; fix the items marked FAIL above, or run `wsm install-os --force` to try anyway"));
        }
    }
    Ok(())
}

/// The graphics macOS starts with on this host, as wsmd would choose it.
fn print_graphics_choice(
    config: &WsmConfig,
    caps: &wsm_core::HostCapabilities,
    vk: &wsm_gpu::VulkanProbeInfo,
) {
    use wsm_core::gpu_fallback::{GpuFallbackState, choose_graphics_with};
    let state = GpuFallbackState::load(&config.gpu_state_path());
    let installed = wsm_hypervisor::reims_runtime_installed(config, caps.hypervisor);
    let d = choose_graphics_with(config.gpu.backend, installed, &vk.floor(), &state, i18n::format_message);
    println!(
        "{}", tr!("  Graphics:           {} ([gpu] backend = \"{}\": {})", i18n::translate(d.choice.label()), config.gpu.backend.as_str(), d.reason));
    if installed && let Some(problem) = wsm_gpu::vulkan_probe::udmabuf_problem_with(i18n::format_message) {
        println!("  {}", tr!("warning: {}", problem));
    }
    if state.device_losses > 0 {
        let policy = if config.uses_macos27() {
            tr!("macOS 27 stops after three GPU retries")
        } else {
            tr!("a second loss switches automatic graphics to basic")
        };
        println!("{}", tr!("  GPU device losses:  {} ({})", state.device_losses, policy));
    }
    if let Some(sel) = vk.selected()
        && (sel.vendor_id == 0x1002 || sel.vendor_id == 0x8086)
        && sel.device_type == "integrated"
        && state.fallback.as_ref().is_some_and(|f| f.reason == "device-lost")
    {
        println!(
            "{}", tr!("  Hint:               integrated {} graphics lost its device. Raise the GPU memory in the BIOS (\"UMA Frame Buffer Size\" 2-4 GB on AMD, \"DVMT Pre-Allocated\" on Intel), then `wsm gpu reset`.", sel.vendor));
    }
}

/// `wsm install-os` switches.
struct InstallOsOptions {
    headless: bool,
    force: bool,
    manual: bool,
    accept_macos_license: bool,
    no_installer_cache: bool,
    installer: Option<PathBuf>,
    no_wsl_distro: bool,
}

/// Where downloaded full installers are kept: shared by every instance.
pub(crate) fn installer_cache_dir() -> PathBuf {
    wsm_core::default_data_dir().join("cache").join("macos-installers")
}

/// Find or download Apple's full installer for `release` on the host, and record it for the
/// install (see `setup_state::installer_link`). Every problem (offline, no space, Apple's
/// servers) is reported and leaves the install to download macOS inside Recovery as before.
pub(crate) async fn prepare_full_installer(release: MacOsRelease) -> Option<(PathBuf, u64)> {
    use wsm_integration::apple_installer;
    let dir = installer_cache_dir();
    println!("{}", tr!("Apple's full {} installer (downloaded once on this PC, then reused)...", release.display_name()));
    let inst = match apple_installer::latest(release).await {
        Ok(i) => i,
        Err(e) => {
            if let Some((p, meta)) = apple_installer::cached(&dir, release).into_iter().next() {
                println!("{}", tr!("      Apple's catalog is not reachable ({}); using the cached {} ({}).", format_args!("{:#}", e), meta.installer.version, meta.installer.build));
                return Some((p, meta.installer.size));
            }
            println!("{}", tr!("      Could not look up the installer ({}); Recovery will download macOS instead.", format_args!("{:#}", e)));
            return None;
        }
    };
    let final_path = dir.join(inst.file_name());
    let have = apple_installer::cached(&dir, release).into_iter().any(|(p, _)| p == final_path);
    if have {
        println!("{}", tr!("      macOS {} ({}) already downloaded: {}", inst.version, inst.build, final_path.display()));
        return Some((final_path, inst.size));
    }
    let _ = std::fs::create_dir_all(&dir);
    let part_len = std::fs::metadata(dir.join(format!("{}.part", inst.file_name()))).map(|m| m.len()).unwrap_or(0);
    let need = inst.size.saturating_sub(part_len.min(inst.size)) + (2 << 30);
    if let Some((vol, free)) = wsm_core::preflight::volume_for(&dir)
        && free < need
    {
        println!(
            "{}", tr!("      Not enough space on {} for the {} GiB installer ({} GiB free); Recovery will download macOS instead.", vol, format_args!("{:.1}", inst.size as f64 / (1u64 << 30) as f64), format_args!("{:.1}", free as f64 / (1u64 << 30) as f64)));
        return None;
    }
    println!(
        "{}", tr!("      Downloading macOS {} ({}), {} GiB, over {} connections to {}", inst.version, inst.build, format_args!("{:.1}", inst.size as f64 / (1u64 << 30) as f64), apple_installer::DEFAULT_CONNECTIONS, dir.display()));
    let started = std::time::Instant::now();
    let last = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let progress = {
        let last = last.clone();
        move |done: u64, total: u64| {
            let pct = done * 100 / total.max(1);
            let step = pct / 5;
            if last.swap(step, std::sync::atomic::Ordering::Relaxed) != step {
                let secs = started.elapsed().as_secs_f64().max(0.1);
                println!("      {:>3}%  {:.1} / {:.1} GiB  {:.0} MiB/s", pct, done as f64 / (1u64 << 30) as f64, total as f64 / (1u64 << 30) as f64, done as f64 / 1048576.0 / secs);
            }
        }
    };
    match apple_installer::download(&inst, release, &dir, apple_installer::DEFAULT_CONNECTIONS, progress).await {
        Ok(p) => {
            println!("{}", tr!("      Downloaded and verified in {}s.", format_args!("{:.0}", started.elapsed().as_secs_f64())));
            Some((p, inst.size))
        }
        Err(e) => {
            println!("{}", tr!("      {}\n      Recovery will download macOS instead.", format_args!("{:#}", e)));
            None
        }
    }
}

async fn cmd_install_os(
    mut config: WsmConfig,
    cfg_path: &Path,
    macos_release: &str,
    disk_gb: u32,
    opts: InstallOsOptions,
) -> Result<()> {
    use wsm_core::setup_state::{self, SetupMode, SetupStage, SetupState};
    let data_dir = config.data_dir();
    let existing = setup_state::load(&data_dir).unwrap_or(None);
    if !opts.manual
        && let Some(st) = existing.as_ref().filter(|s| s.is_ready() && s.mode != SetupMode::Repair)
    {
        println!(
            "{}", tr!("macOS is already installed by `wsm install-os` (finished {}).\nUse `wsm repair` to redo the account and agent setup, or `wsm start` to run it.", provision::utc_stamp(st.updated_at)));
        return Ok(());
    }
    // An unfinished install of another release is not resumed as if it were the one asked for.
    let requested = MacOsRelease::parse(macos_release)?;
    let existing = match existing {
        Some(s)
            if !opts.manual
                && s.mode == SetupMode::Automatic
                && MacOsRelease::parse(&s.macos).ok() != Some(requested) =>
        {
            let previous = MacOsRelease::parse(&s.macos).map_or(s.macos.clone(), |r| r.display_name().to_string());
            if s.installer_launched {
                anyhow::bail!(
                    "{}", tr!("an unfinished install of {} is already on {}.\nFinish it with `wsm install-os --macos {}`, or delete that disk and run `wsm install-os` again to install {}.", previous, config.vm.disk_image.display(), s.macos, requested.display_name()));
            }
            println!("{}", tr!("Starting over: the unfinished install was for {}, not {}.", previous, requested.display_name()));
            None
        }
        other => other,
    };
    let disk_gb = existing
        .as_ref()
        .filter(|s| s.disk_gb >= 64 && !opts.manual)
        .map_or(disk_gb, |s| s.disk_gb);

    println!(
        "{}", tr!("=== Orchard (wsm-rs) macOS install ({}, {}) ===", MacOsRelease::parse(macos_release)?.display_name(), if opts.manual { tr!("guided") } else { tr!("unattended") }));
    // Apple's licence is accepted before anything is downloaded (unattended install only).
    if !opts.manual {
        ensure_macos_license_accepted(&data_dir, macos_release, opts.accept_macos_license)?;
    }
    // The downloads and the installation take an hour or more, with nobody at the PC.
    let awake = awake::hold();

    let release = requested;
    let supplied = if let Some(path) = opts.installer.as_deref() {
        if existing.as_ref().is_some_and(|s| s.installer_launched) {
            anyhow::bail!("{}", tr!("the installer is already running or finished. Resume without --installer"));
        }
        println!("{}", tr!("Verifying {} against Apple's {} catalog...", path.display(), release.display_name()));
        Some(wsm_integration::apple_installer::verify_local(path, release).await?)
    } else {
        None
    };
    let recovery_dir = data_dir.join("runtime").join("recovery");
    let img_dir = data_dir.join("images");
    let disk_gb = disk_gb.max(64);
    let qemu_img = qemu_img_path();

    // Preflight before anything is downloaded: a host that cannot run macOS should find out in
    // seconds, not after a long download.
    install_preflight(&config, release, disk_gb, &recovery_dir, &qemu_img, opts.force)?;

    std::fs::create_dir_all(&recovery_dir)?;
    std::fs::create_dir_all(&img_dir)?;
    // QEMU boots macOS through OpenCore: build the boot image before anything else is fetched.
    provision_opencore(&mut config, false).await?;
    config.save(cfg_path)?;


    // 1. Download Apple BaseSystem.dmg if not already present
    let dmg_path = recovery_dir.join("BaseSystem.dmg");
    let raw_img = recovery_dir.join("BaseSystem.img");
    // A Recovery of another release (or an unrecorded one) would install that release when the
    // full installer cannot be copied in, so only the requested release's Recovery is reused.
    if dmg_path.is_file() && wsm_integration::apple_recovery::cached_recovery_release(&recovery_dir) != Some(release) {
        println!("{}", tr!("[1/4] The cached Recovery is not {}; downloading the right one.", release.display_name()));
        let _ = std::fs::remove_file(&dmg_path);
        let _ = std::fs::remove_file(&raw_img);
    }
    if dmg_path.is_file() {
        let dir = recovery_dir.clone();
        let verified = tokio::task::spawn_blocking(move || {
            wsm_integration::apple_recovery::verify_cached_recovery(&dir)
        })
        .await??;
        if !verified {
            println!("{}", tr!("[1/4] Cached BaseSystem.dmg failed Apple chunklist verification; downloading a fresh copy."));
            let _ = std::fs::remove_file(&dmg_path);
            let _ = std::fs::remove_file(&raw_img);
        }
    }
    if !dmg_path.is_file() {
        // A new image invalidates any raw image converted from an older download.
        let _ = std::fs::remove_file(&raw_img);
        println!("{}", tr!("[1/4] Fetching official {} recovery from Apple...", release.display_name()));
        let manifest = resolve_apple_recovery_image(release).await?;
        let mut last_pct = 0u64;
        download_recovery_assets(&manifest, &recovery_dir, |done, total| {
            if let Some(t) = total {
                let pct = (done * 100) / t.max(1);
                if pct >= last_pct + 10 {
                    last_pct = pct;
                    println!("{}", tr!("      Downloading: {}% ({} / {} MiB)", format_args!("{:>3}", pct), format_args!("{:.1}", done as f64 / 1048576.0), format_args!("{:.1}", t as f64 / 1048576.0)));
                }
            }
        })
        .await?;
        wsm_integration::apple_recovery::record_recovery_release(&recovery_dir, release)?;
    } else {
        println!("{}", tr!("[1/4] Apple BaseSystem.dmg already cached (verified against Apple's signed chunklist)."));
    }

    // 2. Convert BaseSystem.dmg -> bootable raw HFS+ BaseSystem.img
    if !raw_img.is_file() {
        println!("{}", tr!("[2/4] Converting BaseSystem.dmg to bootable HFS+ image..."));
        let status = std::process::Command::new(wsm_core::qemu_path(&qemu_img))
            .args(["convert", "-f", "dmg", "-O", "raw"])
            .arg(wsm_core::qemu_path(&dmg_path))
            .arg(wsm_core::qemu_path(&raw_img))
            .status()?;
        if !status.success() {
            anyhow::bail!("{}", tr!("qemu-img convert failed"));
        }
    } else {
        println!("{}", tr!("[2/4] Bootable BaseSystem.img already ready."));
    }

    // Windows, WSL2 backend: a new disk goes into Orchard's WSL distribution, on a Linux file
    // system (several times faster than the Windows drive), with its current QEMU.
    if cfg!(windows)
        && !opts.no_wsl_distro
        && !config.vm.disk_image.is_file()
        && wsm_core::capabilities::detect_host_capabilities().hypervisor == wsm_core::HypervisorKind::WslKvm
    {
        println!("{}", tr!("[3/4] Orchard's WSL distribution (fast Linux disk and a current QEMU)..."));
        match wsl_store::ensure_distro(false).await {
            Ok(_) => {
                let name = config.vm.disk_image.file_name().and_then(|n| n.to_str()).unwrap_or("macos.qcow2").to_string();
                let rel = wsl_store::store_rel(&config, &name);
                config.vm.disk_image = wsl_store::store_path(&rel);
                if !config.vm.disk_image.is_file() {
                    println!("{}", tr!("[3/4] Creating {} GiB sparse macOS disk at {}...", disk_gb, config.vm.disk_image.display()));
                    config.vm.disk_image = wsl_store::create_store_disk(&rel, disk_gb)?;
                }
                let media_rel = wsl_store::store_rel(&config, "BaseSystem.img");
                let media = tokio::task::spawn_blocking({
                    let raw_img = raw_img.clone();
                    move || wsm_integration::wsl_distro::copy_into_store_with(&raw_img, &media_rel, crate::i18n::format_message)
                })
                .await??;
                config.vm.install_media = Some(media);
                config.save(cfg_path)?;
            }
            Err(e) => println!("{}", tr!("      Could not set up Orchard's WSL distribution ({}); the disk stays on the Windows drive.", format_args!("{:#}", e))),
        }
    }

    // 3. Reserve minimum 64+ GiB sparse macos.qcow2 virtual disk
    let disk_path = &config.vm.disk_image;
    if !disk_path.is_file() {
        println!("{}", tr!("[3/4] Creating {} GiB sparse macOS disk at {}...", disk_gb, disk_path.display()));
        let status = std::process::Command::new(wsm_core::qemu_path(&qemu_img))
            .args(["create", "-f", "qcow2"])
            .arg(wsm_core::qemu_path(disk_path))
            .arg(format!("{disk_gb}G"))
            .status()?;
        if !status.success() {
            anyhow::bail!("{}", tr!("qemu-img create failed"));
        }
    } else {
        println!("{}", tr!("[3/4] Virtual disk ready at {} ({} GiB reserved).", disk_path.display(), disk_gb));
    }
    // The installer erases the disk the size of this image: use the image's real size.
    let disk_gb = qemu_img_virtual_gb(&qemu_img, disk_path).unwrap_or(disk_gb);

    if opts.manual {
        // From here on, the user is at the PC.
        drop(awake);
        // The guided path keeps the older rule (recovery attached while the disk is small).
        let _ = std::fs::remove_file(setup_state::setup_state_path(&data_dir));
        let _ = std::fs::remove_file(setup_state::setup_stick_path(&data_dir));
        println!("{}", tr!("[4/4] Starting hardware-accelerated macOS runtime..."));
        let resp = send_or_autostart(&config, &DaemonRequest::StartVm { gui: !opts.headless }).await?;
        print_response(resp);
        if !opts.headless {
            println!("{}", tr!("Opening native macOS display (use Disk Utility to erase the {} GiB APPLE SSD SM1024G as APFS, then Install macOS).", disk_gb));
            viewer::run_native_vnc_viewer(
                &config.daemon.vnc_addr,
                &config.daemon.guest_agent_addr,
                "Orchard - macOS Setup",
                false,
            )?;
        } else {
            println!("{}", tr!("Running headless in background. Use `wsm status` or `wsm view` anytime."));
        }
        return Ok(());
    }

    // Unattended: resume a previous run where it stopped.
    let now = setup_state::unix_now();
    let mut state = match existing {
        Some(s) if s.mode == SetupMode::Automatic => s,
        _ => SetupState::new(SetupMode::Automatic, macos_release, disk_gb, now),
    };
    state.disk_gb = disk_gb;
    let from = state.resume_stage();
    // Never erase a disk that already holds a system this run did not start installing.
    let used = std::fs::metadata(disk_path).map(|m| m.len()).unwrap_or(0);
    let may_erase = from > SetupStage::Preparing && !(state.erase_disk && written_since(disk_path, state.updated_at));
    if !may_erase && used >= INSTALLED_DISK_BYTES {
        anyhow::bail!(
            "{}", tr!("{} already holds data ({} GiB), so `wsm install-os` will not erase it.\n- macOS is installed and only the account or agent is broken: run `wsm repair`.\n- To install from scratch, move or delete that file and run `wsm install-os` again.", disk_path.display(), format_args!("{:.1}", used as f64 / (1u64 << 30) as f64)));
    }
    if from > SetupStage::Preparing {
        println!("{}: {}", messages().setup, messages().stage(from));
    }
    // 4. Apple's full installer on the host, so Recovery copies it instead of downloading
    //    macOS through the VM's slower network.
    if from <= SetupStage::StartingInstaller {
        let own_file = supplied.is_some();
        let pkg = match supplied {
            Some(pkg) => Some(pkg),
            None if opts.no_installer_cache => None,
            None => {
                print!("[4/4] ");
                prepare_full_installer(release).await
            }
        };
        setup_state::set_installer_link(&data_dir, pkg.as_ref().map(|(p, n)| (p.as_path(), *n)), own_file)?;
    }
    state.enter(from.max(SetupStage::CreatingDisk), now);
    setup_state::save(&data_dir, &state)?;
    run_unattended(config, cfg_path, state, from, disk_gb, opts.headless).await
}

/// A disk image this large already holds a system (an empty qcow2 is under 1 MiB; Recovery's
/// erase writes a few MiB).
const INSTALLED_DISK_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Whether `disk` was written more than 5 minutes after `then` (Unix seconds), when setup last had
/// it: somebody may have installed macOS by hand since. Also when that cannot be told.
fn written_since(disk: &Path, then: u64) -> bool {
    let written = std::fs::metadata(disk).and_then(|m| m.modified()).ok();
    let secs = written.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
    secs.is_none_or(|s| s > then + 300)
}

/// The virtual size of a disk image in GiB, from `qemu-img info`.
fn qemu_img_virtual_gb(qemu_img: &Path, image: &Path) -> Option<u32> {
    let out = std::process::Command::new(wsm_core::qemu_path(qemu_img))
        .args(["info", "--output=json", "-U"])
        .arg(wsm_core::qemu_path(image))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_virtual_gb(&out.stdout)
}

fn parse_virtual_gb(json: &[u8]) -> Option<u32> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let bytes = v.get("virtual-size")?.as_u64()?;
    u32::try_from(bytes / (1u64 << 30)).ok().filter(|gb| *gb > 0)
}

/// Run the VM-driven stages of the unattended install (or repair) in a blocking thread.
async fn run_unattended(
    config: WsmConfig,
    cfg_path: &Path,
    state: wsm_core::setup_state::SetupState,
    from: wsm_core::setup_state::SetupStage,
    disk_gb: u32,
    headless: bool,
) -> Result<()> {
    let data_dir = config.data_dir();
    let token = wsm_integration::agent::load_or_create_agent_token()?;
    let agent = prebuilt_agent(&data_dir).await;
    // wsmd must be up: it starts and stops QEMU.
    if let DaemonResponse::Error { message } = send_or_autostart(&config, &DaemonRequest::Status).await? {
        anyhow::bail!("{}", tr!("wsmd is not answering: {}", message));
    }
    let mut state = state;
    state.agent = match &agent {
        Ok(a) => wsm_core::setup_state::AgentSource::Prebuilt {
            version: env!("CARGO_PKG_VERSION").into(),
            sha256: a.sha256.clone(),
        },
        Err(why) => wsm_core::setup_state::AgentSource::Missing { reason: why.clone() },
    };
    let opts = provision::ProvisionOptions {
        data_dir: data_dir.clone(),
        disk_gb,
        agent_token: token.clone(),
        bridge_port: config.daemon.bridge_drops_port,
        agent_binary: agent.as_ref().ok().map(|a| a.bytes.clone()),
        wsmhost: parity::WSMHOST_SHIM.as_bytes().to_vec(),
        recovery_boot: wsm_hypervisor::qemu::find_install_media(&config, &data_dir)
            .map(|_| config.vm.opencore_image.clone())
            .filter(|p| wsm_integration::opencore::is_raw_disk_image(p)),
        verbose: true,
    };
    println!("{}", tr!("Progress is saved in {} and logged to {}.", wsm_core::setup_state::setup_state_path(&data_dir).display(), wsm_core::setup_state::provision_log_path(&data_dir).display()));
    if headless {
        println!("{}", tr!("`wsm status` shows the progress from another terminal; `wsm view` shows the screen."));
    } else {
        println!("{}", tr!("Watch the screen any time with `wsm view` (do not type into it while Orchard is typing)."));
    }
    let rt = tokio::runtime::Handle::current();
    let cfg_path = cfg_path.to_path_buf();
    let result = tokio::task::spawn_blocking(move || {
        let io = provision::LiveGuest::new(config, &cfg_path, rt, token);
        let mut p = provision::Provisioner::new(io, state, opts);
        let r = p.run(from);
        (r, p.state.account_user.clone())
    })
    .await?;
    let (result, user) = result;
    let verified = result?;
    let user = user.unwrap_or_else(|| provision::SETUP_USER.into());
    println!("{}", tr!("\nmacOS is installed and signs in automatically as `{}`.", user));
    println!(
        "{}", tr!("The account password is in {} (readable only by you).", wsm_core::setup_state::account_file_path(&data_dir).display()));
    match agent {
        Ok(_) if verified => println!("{}", tr!("orchard-agent is running: try `wsm run Safari` or `wsm shell`.")),
        Ok(_) => println!("{}", tr!("orchard-agent was installed but has not answered yet; check `wsm agent status`.")),
        Err(why) => println!(
            "{}", tr!("No prebuilt orchard-agent was available ({}).\nTo finish: open Terminal in macOS (`wsm view`), run `xcode-select --install`, then run `wsm agent bootstrap` here and paste the line it prints.", why)),
    }
    parity::print_kept_installers();
    Ok(())
}

/// The prebuilt orchard-agent for this version (`WSM_AGENT_BINARY` overrides), or why none.
async fn prebuilt_agent(
    data_dir: &Path,
) -> std::result::Result<wsm_integration::provision::agent_asset::AgentBinary, String> {
    use wsm_integration::provision::agent_asset;
    match agent_asset::agent_from_env() {
        Ok(Some(a)) => {
            println!("{}", tr!("Using orchard-agent from {} (sha256 {}).", a.origin, &a.sha256[..12]));
            return Ok(a);
        }
        Ok(None) => {}
        Err(e) => return Err(format!("{e:#}")),
    }
    let cache = data_dir.join("cache").join("orchard-agent");
    match agent_asset::fetch_release_agent(env!("CARGO_PKG_VERSION"), &cache).await {
        Ok(a) => {
            println!("{}", tr!("Fetched the prebuilt orchard-agent ({}, sha256 verified).", a.origin));
            Ok(a)
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Ask once (or take `--accept-macos-license`) and record the acceptance.
pub(crate) fn ensure_macos_license_accepted(data_dir: &Path, macos: &str, flag: bool) -> Result<()> {
    use std::io::IsTerminal as _;
    use wsm_core::setup_state::{LicenseAcceptance, MACOS_LICENSE_URL, load_license_acceptance, save_license_acceptance};
    if load_license_acceptance(data_dir).is_some_and(|r| r.macos == macos) && !flag {
        return Ok(());
    }
    let method = if flag {
        "flag"
    } else {
        println!(
            "{}", tr!("macOS is licensed by Apple under the macOS Software License Agreement:\n  {}\nThe unattended install runs Apple's installer with --agreetolicense, which accepts that\nagreement on your behalf. Use `wsm install-os --manual` to read and accept it in the installer yourself.", MACOS_LICENSE_URL));
        if !std::io::stdin().is_terminal() {
            anyhow::bail!("{}", tr!("accepting Apple's macOS licence needs an answer: pass --accept-macos-license, or run in a terminal"));
        }
        print!("{}", tr!("Do you accept Apple's macOS software licence agreement? Type yes to continue: "));
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !line.trim().eq_ignore_ascii_case("yes") {
            anyhow::bail!("{}", tr!("the licence was not accepted; nothing was changed"));
        }
        "prompt"
    };
    save_license_acceptance(
        data_dir,
        &LicenseAcceptance {
            accepted_at: wsm_core::setup_state::unix_now(),
            method: method.into(),
            macos: macos.into(),
            wsm_version: env!("CARGO_PKG_VERSION").into(),
            license_url: MACOS_LICENSE_URL.into(),
        },
    )?;
    Ok(())
}

/// `wsm repair`: only the first-boot setup, on a disk that already holds macOS.
async fn cmd_repair(config: WsmConfig, cfg_path: &Path) -> Result<()> {
    use wsm_core::setup_state::{self, SetupMode, SetupStage, SetupState};
    let data_dir = config.data_dir();
    let disk = std::fs::metadata(&config.vm.disk_image).map(|m| m.len()).unwrap_or(0);
    if disk < INSTALLED_DISK_BYTES {
        anyhow::bail!(
            "{}", tr!("{} does not hold an installed macOS yet; run `wsm install-os` first", config.vm.disk_image.display()));
    }
    let _awake = awake::hold();
    let now = setup_state::unix_now();
    let previous = setup_state::load(&data_dir).unwrap_or(None);
    let mut state = SetupState::new(SetupMode::Repair, "", 0, now);
    if let Some(p) = previous.filter(|p| p.mode == SetupMode::Repair && !p.is_ready()) {
        state = p;
    }
    let from = state.resume_stage().max(SetupStage::FirstBootSetup);
    state.enter(from, now);
    setup_state::save(&data_dir, &state)?;
    println!("{}", tr!("Repairing the macOS first-boot setup (account, automatic login, Setup Assistant, orchard-agent)."));
    println!("{}", tr!("macOS restarts into Recovery for a few minutes; save your work in macOS first."));
    run_unattended(config, cfg_path, state, from, 0, true).await
}

/// Setup progress for `wsm status`.
fn print_setup_status(st: &wsm_core::setup_state::SetupState) {
    let now = wsm_core::setup_state::unix_now();
    let m = messages();
    let (what, command) = match st.mode {
        wsm_core::setup_state::SetupMode::Repair => (m.repair, "wsm repair"),
        _ => (m.setup, "wsm install-os"),
    };
    println!("{what}: {}", setup_text::progress(st, now));
    if let Some(e) = &st.error {
        println!("  {}: {}", m.stopped, setup_text::display(e));
        if let Some(p) = &st.error_screen {
            println!("  {}: {}", m.last_screen, p.display());
        }
    }
    if st.error.is_some() || (!st.is_ready() && !st.in_progress(now)) {
        println!("  {} `{command}`", m.retry);
    }
}

#[allow(clippy::too_many_arguments)]
async fn cmd_setup(
    mut config: WsmConfig,
    cfg_path: &Path,
    macos_release: &str,
    download: bool,
    check_only: bool,
    recovery_dmg: Option<PathBuf>,
    disk_image: Option<PathBuf>,
    qemu: Option<PathBuf>,
    opencore: Option<PathBuf>,
    ovmf_code: Option<PathBuf>,
    rebuild_opencore: bool,
) -> Result<()> {
    let release = MacOsRelease::parse(macos_release)?;
    let (board_id, _) = release.recovery_identifiers();
    if let Err(e) = wsm_core::smc_key::load_apple_smc_key() {
        // Setup can continue (download, disk), but the first boot needs the key.
        println!("{}\n", tr!("Note: {}", e));
    }
    let caps = detect_host_capabilities();
    let runtime_dir = config.data_dir().join("runtime");
    let recovery_dir = runtime_dir.join("recovery");
    std::fs::create_dir_all(&recovery_dir)?;

    // Apply any power-user overrides before saving wsm.toml
    if let Some(d) = disk_image {
        config.vm.disk_image = d;
    }
    if let Some(q) = qemu {
        config.vm.qemu_binary = Some(q);
    }
    if let Some(oc) = opencore {
        config.vm.opencore_image = oc;
    }
    if let Some(ovmf) = ovmf_code {
        config.vm.ovmf_code = ovmf;
    }
    // Make sure the OpenCore boot image macOS starts from exists (built locally from the
    // pinned OpenCorePkg release); `--check-only` stays a read-only probe.
    if !check_only || rebuild_opencore {
        provision_opencore(&mut config, rebuild_opencore).await?;
    }
    config.save(cfg_path)?;

    println!("{}", tr!("=== Orchard (wsm-rs) Subsystem Setup ==="));
    println!("{}", tr!("  Host Platform:    {} ({} hypervisor)", format_args!("{:?}", caps.os), format_args!("{:?}", caps.hypervisor)));
    println!("{}", tr!("  Target macOS:     {} (Board ID: {})", release.display_name(), board_id));
    println!("{}", tr!("  Managed Runtime:  {}", runtime_dir.display()));
    println!("{}", tr!("  Config Saved:     {}", cfg_path.display()));

    if let Some(custom_dmg) = recovery_dmg {
        let info = inspect_apple_package(&custom_dmg)?;
        println!(
            "{}", tr!("  Custom Recovery:  {} ({}, sig={})", custom_dmg.display(), format_args!("{:?}", info.kind), if info.valid_signature { tr!("VALID") } else { tr!("UNVERIFIED") }));
    } else if check_only || download {
        println!("{}", tr!("  Contacting Apple osrecovery.apple.com for {}...", release.display_name()));
        let manifest = resolve_apple_recovery_image(release).await?;
        println!("{}", tr!("  Apple CDN Image:  {}", manifest.image_url));
        println!("{}", tr!("  Chunklist URL:    {}", manifest.chunklist_url));
        println!("{}", tr!("  Image Hash:       {}", manifest.image_hash));

        if download {
            println!("{}", tr!("  Downloading BaseSystem.dmg + chunklist into {}...", recovery_dir.display()));
            let mut last_pct = 0u64;
            let assets = download_recovery_assets(&manifest, &recovery_dir, |done, total| {
                if let Some(t) = total {
                    let pct = (done * 100) / t.max(1);
                    if pct >= last_pct + 10 {
                        last_pct = pct;
                        println!(
                            "{}", tr!("    Progress: {}% ({} / {} MiB)", format_args!("{:>3}", pct), format_args!("{:.1}", done as f64 / (1024.0 * 1024.0)), format_args!("{:.1}", t as f64 / (1024.0 * 1024.0))));
                    }
                }
            })
            .await?;
            println!(
                "{}", tr!("  Download Complete: {} ({} MiB)", assets.dmg_path.display(), format_args!("{:.2}", assets.dmg_bytes as f64 / (1024.0 * 1024.0))));
        }
    } else {
        println!("{}", tr!("  Recovery Image:   Run with `--download` to fetch {} from Apple, or `--recovery-dmg <path>` to use your own.", release.display_name()));
    }

    println!("{}", tr!("\nNext steps:"));
    println!("{}", tr!("  1. Drop any .dmg/.pkg/.app directly onto: `wsm run <MyApp.dmg>` (auto-starts wsmd)"));
    println!("{}", tr!("  2. Or test Safari right away:             `wsm safari https://webkit.org`"));
    Ok(())
}

async fn cmd_init(config: &WsmConfig, cfg_path: &Path, write_opencore: bool) -> Result<()> {
    config.save(cfg_path)?;
    println!("{}", tr!("Saved WSM-RS config to {}", cfg_path.display()));

    if write_opencore {
        let oc_path = cfg_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("opencore-config.plist");
        // The config.plist a new boot image would get (SMBIOS identity of the current image
        // when it is one Orchard built). Needs the OpenCorePkg release, so offline is not fatal.
        use wsm_integration::opencore::{opencore_cache_dir, render_config_plist};
        match render_config_plist(&config.vm.opencore_image, &opencore_cache_dir(), config.vm.hide_hypervisor).await {
            Ok(plist_xml) => {
                std::fs::write(&oc_path, plist_xml)?;
                println!("{}", tr!("Generated OpenCore profile at {}", oc_path.display()));
            }
            Err(e) => eprintln!("{}", tr!("warning: could not generate the OpenCore profile: {}", format_args!("{:#}", e))),
        }
    }

    let caps = detect_host_capabilities();
    let spec = build_macos_qemu_command(config, caps.os, caps.hypervisor);
    println!("{}", tr!("\nTuned QEMU Command ({} / {}):\n{}", format_args!("{:?}", spec.host_os), format_args!("{:?}", spec.hypervisor), spec.to_command_line()));
    Ok(())
}

/// Make sure `config.vm.opencore_image` names an existing OpenCore boot image, building one
/// from the pinned OpenCorePkg release when it is missing (or always with `rebuild`). The
/// caller saves the config.
async fn provision_opencore(config: &mut WsmConfig, rebuild: bool) -> Result<()> {
    use anyhow::Context as _;
    use wsm_integration::opencore::{
        OPENCORE_VERSION, ensure_opencore_image, opencore_cache_dir, opencore_image_target,
    };
    let configured = config.vm.opencore_image.clone();
    if config.uses_macos27() || configured == macos27::build_paths(config).recovery_opencore {
        if rebuild || !configured.is_file() {
            anyhow::bail!("{}", tr!("cannot replace the macOS 27 build's boot images with a generic OpenCore image. See 'wsm macos27 status'"));
        }
        return Ok(());
    }
    if rebuild || (!configured.is_file() && !opencore_image_target(&configured).is_file()) {
        println!(
            "{}", tr!("Building the OpenCore boot image from OpenCorePkg {} (acidanthera, BSD-3-Clause)...", OPENCORE_VERSION));
    }
    let new_mac = !rebuild && is_new_machine(&configured, &opencore_image_target(&configured), &config.vm.disk_image);
    let status = ensure_opencore_image(&configured, &opencore_cache_dir(), rebuild, config.vm.hide_hypervisor, config.reims_guest_kexts())
        .await
        .context(tr!("could not provision the OpenCore boot image"))?;
    if status.built {
        println!("{}", tr!("  OpenCore Image:   {} (built)", status.path.display()));
        if new_mac {
            config.vm.mac_address = wsm_integration::MachineIdentity::from_image(&status.path)
                .map(|id| id.rom.map(|b| format!("{b:02x}")).join(":"));
        }
    }
    config.vm.opencore_image = status.path;
    Ok(())
}

/// Whether there is no Mac here yet: no boot image, whose identity a new one would keep, and no
/// disk that macOS is installed on (below 2 GiB, as QEMU's install media rule has it). Only such
/// a machine gets a network address of its own.
fn is_new_machine(configured: &Path, target: &Path, disk: &Path) -> bool {
    !configured.is_file()
        && !target.is_file()
        && std::fs::metadata(disk).map_or_else(
            |e| e.kind() == std::io::ErrorKind::NotFound,
            |m| m.len() < 2 << 30,
        )
}

fn cmd_gpu_bench(config: &WsmConfig, shader_count: usize, width: u32, height: u32) -> Result<()> {
    println!("{}", tr!("=== WSM-RS Multi-Threaded GPU & Compositor Benchmark ==="));
    println!(
        "{}", tr!("  Shader Worker Threads: {} | Tile Worker Threads: {} | Resolution: {}x{}", config.gpu.shader_worker_threads, config.gpu.tile_worker_threads, width, height));

    // 1. Parallel MSL -> SPIR-V compilation benchmark
    let cache = ShaderCache::new(config.gpu.shader_worker_threads, shader_count * 2, None);
    let batch: Vec<(ShaderStage, String, String)> = (0..shader_count)
        .map(|i| {
            let entry = format!("frag_shader_{i}");
            let src = format!(
                "fragment float4 {entry}(float4 p [[position]], constant float4& u [[buffer(0)]], texture2d<float> t [[texture(0)]]) {{ return u * float4({i}.0); }}"
            );
            (ShaderStage::Fragment, entry, src)
        })
        .collect();

    let t0 = Instant::now();
    let results = cache.compile_batch_parallel(&batch);
    let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let ok_count = results.iter().filter(|r| r.is_ok()).count();

    let t1 = Instant::now();
    let _warm = cache.compile_batch_parallel(&batch);
    let warm_ms = t1.elapsed().as_secs_f64() * 1000.0;

    println!(
        "{}", tr!("  [1] MSL -> SPIR-V ({}/{} valid): cold={} ms ({} shaders/sec), warm cache={} ms", ok_count, shader_count, format_args!("{:.2}", cold_ms), format_args!("{:.0}", shader_count as f64 / (cold_ms / 1000.0).max(1e-6)), format_args!("{:.2}", warm_ms)));

    // 2. Parallel 64x64 dirty-tile diffing + LZ4 wire framing benchmark
    let tile_engine = TileCompositorEngine::new(config.gpu.tile_worker_threads, 64);
    let mut frame = vec![0x30u8; (width as usize) * (height as usize) * 4];
    let mut hashes = Vec::new();

    let t_full = Instant::now();
    let (full_tiles, full_stats) =
        tile_engine.diff_dirty_tiles(width, height, &frame, &mut hashes, true);
    let full_ms = t_full.elapsed().as_secs_f64() * 1000.0;

    // Simulate a 5% UI cursor/scroll update
    for y in 100..220 {
        for x in 100..400 {
            let idx = ((y * width + x) * 4) as usize;
            if idx + 3 < frame.len() {
                frame[idx] = 0xEE;
                frame[idx + 1] = 0xAA;
            }
        }
    }

    let t_dirty = Instant::now();
    let (dirty_tiles, dirty_stats) =
        tile_engine.diff_dirty_tiles(width, height, &frame, &mut hashes, false);
    let dirty_ms = t_dirty.elapsed().as_secs_f64() * 1000.0;

    // Wire-encode the dirty frame with LZ4 compression
    let msg = WsmMessage::Compositor(CompositorMessage::SurfaceTilesCommit {
        window_id: 1,
        frame_seq: 2,
        surface_width: width,
        surface_height: height,
        format: PixelFormat::Bgra8Unorm,
        tile_size: 64,
        tiles: dirty_tiles,
        capture_timestamp_ns: 0,
    });
    let t_enc = Instant::now();
    let mut wire = BytesMut::new();
    encode_message(1, &msg, &mut wire)?;
    let enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0;

    println!(
        "{}", tr!("  [2] Full Frame Tile Diff ({} tiles): {} ms ({} MiB raw)", full_tiles.len(), format_args!("{:.2}", full_ms), format_args!("{:.2}", full_stats.raw_frame_bytes as f64 / (1024.0 * 1024.0))));
    println!(
        "{}", tr!("  [3] Dirty UI Update ({}/{} tiles): {} ms | Bandwidth saved: {}% | LZ4 wire size: {} bytes ({} ms)", dirty_stats.dirty_tiles, dirty_stats.total_tiles, format_args!("{:.2}", dirty_ms), format_args!("{:.1}", dirty_stats.bandwidth_reduction_pct), wire.len(), format_args!("{:.2}", enc_ms)));

    Ok(())
}

async fn cmd_bench_apps(config: WsmConfig, dir: &std::path::Path, frames: u32) -> Result<()> {
    println!("{}", tr!("=== Orchard (wsm-rs) Real macOS App Package & Multi-Window Benchmark ==="));
    println!("{}", tr!("  Package Dir: {}", dir.display()));

    let mut packages = Vec::new();
    if dir.is_dir() {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(ext.as_str(), "dmg" | "pkg" | "app") {
                packages.push(path);
            }
        }
    }
    packages.sort();

    if packages.is_empty() {
        println!("{}", tr!("  No .dmg, .pkg, or .app files found in {}", dir.display()));
    }

    // 1. Inspect every real Apple package on disk
    let t_inspect = Instant::now();
    let mut inspected = Vec::new();
    for p in &packages {
        let info = inspect_apple_package(p)?;
        println!(
            "  [Package] {:<24} | {:?} | {:>6.2} MiB | sig={} | {}",
            p.file_name().and_then(|n| n.to_str()).unwrap_or("?"),
            info.kind,
            info.size_bytes as f64 / (1024.0 * 1024.0),
            if info.valid_signature { tr!("VALID") } else { tr!("UNVERIFIED") },
            info.details
        );
        inspected.push((p.clone(), info));
    }
    let inspect_ms = t_inspect.elapsed().as_secs_f64() * 1000.0;
    println!("{}", tr!("  Total package inspection time: {} ms\n", format_args!("{:.2}", inspect_ms)));

    // 2. Boot local subsystem (daemon + guest agent + vGPU + seamless compositor)
    let daemon = WsmDaemon::new(config.clone(), true, true);
    let _ = daemon
        .handle_request(DaemonRequest::StartVm { gui: false })
        .await;

    let t_install = Instant::now();
    let mut launched_targets = vec!["com.apple.Safari".to_string()];
    for (path, _) in &inspected {
        let host_path = path.display().to_string();
        let _ = daemon
            .handle_request(DaemonRequest::InstallPackage { host_path })
            .await;
        let app_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("App")
            .split('-')
            .next()
            .unwrap_or("App")
            .to_string();
        launched_targets.push(app_name);
    }
    let install_ms = t_install.elapsed().as_secs_f64() * 1000.0;

    // 3. Launch Safari + all inspected apps seamlessly
    let t_launch = Instant::now();
    for target in &launched_targets {
        let _ = daemon
            .handle_request(DaemonRequest::LaunchApp {
                target: target.clone(),
                args: vec![],
            })
            .await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let launch_ms = t_launch.elapsed().as_secs_f64() * 1000.0;

    // 4. Multi-window dirty-tile compositing stress test across all active windows
    let tile_engine = TileCompositorEngine::new(config.gpu.tile_worker_threads, 64);
    let w = 1280u32;
    let h = 800u32;
    let mut frame = vec![0x28u8; (w as usize) * (h as usize) * 4];
    let mut hashes = Vec::new();
    let _ = tile_engine.diff_dirty_tiles(w, h, &frame, &mut hashes, true);

    let total_frames = (frames as usize) * launched_targets.len();
    let t_stream = Instant::now();
    let mut total_wire_bytes = 0usize;
    let mut total_raw_bytes = 0usize;
    for f in 0..total_frames {
        // Simulate active UI region redraw (scrolling/typing/hover)
        let y_start = ((f * 13) % 600) as u32;
        for y in y_start..(y_start + 80).min(h) {
            for x in 64..320 {
                let idx = ((y * w + x) * 4) as usize;
                frame[idx] = (f & 0xFF) as u8;
                frame[idx + 1] = ((x + f as u32) & 0xFF) as u8;
            }
        }
        let (tiles, stats) = tile_engine.diff_dirty_tiles(w, h, &frame, &mut hashes, false);
        total_raw_bytes += stats.raw_frame_bytes;
        let msg = WsmMessage::Compositor(CompositorMessage::SurfaceTilesCommit {
            window_id: (f % launched_targets.len()) as u64 + 1,
            frame_seq: f as u64 + 2,
            surface_width: w,
            surface_height: h,
            format: PixelFormat::Bgra8Unorm,
            tile_size: 64,
            tiles,
            capture_timestamp_ns: 0,
        });
        let mut wire = BytesMut::new();
        encode_message(1, &msg, &mut wire)?;
        total_wire_bytes += wire.len();
    }
    let stream_secs = t_stream.elapsed().as_secs_f64();
    let eff_fps = total_frames as f64 / stream_secs.max(1e-6);
    let compression_ratio = total_raw_bytes as f64 / total_wire_bytes.max(1) as f64;

    println!("{}", tr!("=== Subsystem Benchmark Summary ==="));
    println!("{}", tr!("  Apps Installed & Launched: {} (Safari + {} real macOS packages)", launched_targets.len(), inspected.len()));
    println!("{}", tr!("  Install Dispatch Time:     {} ms", format_args!("{:.2}", install_ms)));
    println!("{}", tr!("  Multi-App Launch Time:     {} ms", format_args!("{:.2}", launch_ms)));
    println!("{}", tr!("  Active Seamless Windows:   {}", daemon.compositor.window_count()));
    let vgpu = daemon.vgpu.stats();
    println!(
        "{}", tr!("  Metal->Vulkan vGPU:        {} cmd buffers, {} draws, shader cache hits={} misses={} (Vulkan {})", vgpu.command_buffers_executed, vgpu.draw_calls_executed, vgpu.shader_cache.hits, vgpu.shader_cache.misses, vgpu.vulkan.instance_api_version.as_deref().unwrap_or("N/A")));
    println!(
        "{}", tr!("  Multi-Window Frame Bench:  {} frames ({}x{}) in {} ms -> {} aggregate FPS", total_frames, w, h, format_args!("{:.2}", stream_secs * 1000.0), format_args!("{:.0}", eff_fps)));
    println!(
        "{}", tr!("  Wire Bandwidth Efficiency: {} MiB raw -> {} MiB LZ4+dirty-tile ({}x reduction)", format_args!("{:.2}", total_raw_bytes as f64 / (1024.0 * 1024.0)), format_args!("{:.2}", total_wire_bytes as f64 / (1024.0 * 1024.0)), format_args!("{:.1}", compression_ratio)));

    let _ = daemon.handle_request(DaemonRequest::StopVm { force: false, reads_cut_off: true }).await;
    Ok(())
}

fn print_response(resp: DaemonResponse) {
    match serde_json::to_string_pretty(&resp) {
        Ok(s) => println!("{s}"),
        Err(_) => println!("{resp:?}"),
    }
}

fn create_windows_app_shortcut(app: &str, include_desktop: bool, agent_addr: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("wsm"));
        let agent = agent_client::AgentClient::new(agent_addr);
        for path in wsm_integration::linux_launchers::create_linux_app_shortcut(
            app,
            include_desktop,
            &agent,
            &exe,
            &launcher_instance(),
        )? {
            println!("{}", tr!("Created launcher: {}", path.display()));
        }
        return Ok(());
    }
    #[allow(unreachable_code)]
    {
        for lnk in create_windows_app_shortcuts(&[app.to_string()], include_desktop, agent_addr)? {
            println!("{}", tr!("Created Windows shortcut: {}", lnk.display()));
        }
        Ok(())
    }
}

/// Start Menu folder for the launchers `wsm shortcut` and `wsm apps --sync-shortcuts` create.
#[cfg(target_os = "windows")]
fn windows_start_menu_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| {
        PathBuf::from(a)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Orchard macOS Apps")
    })
}

/// The arguments that make a launcher open this instance, and the name it carries after the app's.
#[cfg(any(target_os = "windows", target_os = "linux"))]
fn shortcut_instance() -> (Vec<String>, String) {
    let name = INSTANCE_NAME.get().cloned().unwrap_or_else(wsl::default_instance);
    let config = CONFIG_PATH.get().cloned().unwrap_or_else(default_config_path);
    shortcut_selection(&name, &config)
}

/// This instance as its `.desktop` launchers know it.
#[cfg(target_os = "linux")]
fn launcher_instance() -> wsm_integration::linux_launchers::LauncherInstance {
    let (select, label) = shortcut_instance();
    let key = match select.first().map(String::as_str) {
        Some("--config") => select[1].clone(),
        _ => label.clone(),
    };
    wsm_integration::linux_launchers::LauncherInstance { key, label, select }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn shortcut_selection(name: &str, config: &Path) -> (Vec<String>, String) {
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
    if config == default_config_path() {
        let default = wsl::default_instance().eq_ignore_ascii_case("macOS");
        (if default { Vec::new() } else { args(&["--instance", "macOS"]) }, "macOS".into())
    } else if config == wsl::instance_config_path(name) {
        (args(&["--instance", name]), name.to_string())
    } else {
        // A launcher does not start in the folder this command runs in.
        let config = std::path::absolute(config).unwrap_or_else(|_| config.to_path_buf());
        (args(&["--config", &config.display().to_string()]), "macOS".into())
    }
}

/// Create `.lnk` launchers, each with the macOS app's own icon, that open the app as a seamless
/// window (`wsm run <app>`). Each carries the app's AppUserModelID, the same one its running
/// windows use, so the shortcut and the windows share one taskbar button.
fn create_windows_app_shortcuts(
    apps: &[String],
    include_desktop: bool,
    agent_addr: &str,
) -> Result<Vec<PathBuf>> {
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (apps, include_desktop, agent_addr);
        anyhow::bail!("{}", tr!("Windows shortcuts can only be created on Windows"));
    }
    #[cfg(target_os = "windows")]
    {
        use anyhow::Context as _;
        use wsm_integration::shortcuts::{app_icon_ico_path, app_shortcut_label, app_user_model_id};
        use wsm_integration::win_shell::{ShellLinkSpec, create_shell_link};
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("wsm.exe"));
        let agent = agent_client::AgentClient::new(agent_addr);
        let start_menu = windows_start_menu_dir().context(tr!("APPDATA is not set"))?;
        std::fs::create_dir_all(&start_menu)?;
        let mut created = Vec::new();
        let (select, suffix) = shortcut_instance();
        let select: String = select.iter().map(|a| if a.contains(' ') { format!("\"{a}\" ") } else { format!("{a} ") }).collect();
        for app in apps {
            let label = app_shortcut_label(app);
            let ico = app_icon_ico_path(app);
            let has_ico = match agent.get_app_icon_bgra(app, 64) {
                Some((sz, bgra)) => agent_client::write_bgra_as_ico(sz, &bgra, &ico).is_ok(),
                None => ico.is_file(),
            };
            // "(macOS)" tells it apart from a Windows app of the same name (Calculator, Maps...).
            let mut targets = vec![start_menu.join(format!("{label} ({suffix}).lnk"))];
            // Older versions named Start Menu launchers without the suffix.
            let _ = std::fs::remove_file(start_menu.join(format!("{label}.lnk")));
            if include_desktop && let Some(profile) = std::env::var_os("USERPROFILE") {
                targets.push(PathBuf::from(profile).join("Desktop").join(format!("{label} ({suffix}).lnk")));
            }
            let app_arg = app.replace('"', "");
            let arguments = format!("{select}run \"{app_arg}\"");
            let description = tr!("Open {} from macOS (Orchard)", app_arg);
            let app_id = app_user_model_id(app);
            for lnk in targets {
                create_shell_link(&ShellLinkSpec {
                    path: &lnk,
                    target: &exe,
                    arguments: &arguments,
                    description: &description,
                    icon: has_ico.then_some(ico.as_path()),
                    app_id: Some(&app_id),
                    start_minimized: true,
                })
                .with_context(|| tr!("could not create the shortcut {}", lnk.display()))?;
                created.push(lnk);
            }
        }
        Ok(created)
    }
}

/// `wsm apps --sync-shortcuts` on Windows: a Start Menu launcher for every installed macOS app.
#[cfg(target_os = "windows")]
fn sync_windows_shortcuts(apps: &[String], agent_addr: &str) -> Result<()> {
    let created = create_windows_app_shortcuts(apps, false, agent_addr)?;
    let suffix = format!("({})", shortcut_instance().1);
    // Drop launchers for apps that are no longer installed in macOS.
    let desktops = wsm_integration::win_shell::LauncherDirs::current().map(|d| d.desktops).unwrap_or_default();
    let removed = windows_start_menu_dir().map_or(0, |dir| {
        wsm_integration::win_shell::remove_stale_shortcuts(&dir, &desktops, &suffix, &created)
    });
    // Versions before 0.1.3 wrote icon-less .cmd launchers into "WSM macOS Apps".
    if let Some(dir) = windows_start_menu_dir()
        && let Some(legacy) = dir.parent().map(|p| p.join("WSM macOS Apps"))
        && legacy.is_dir()
    {
        let _ = std::fs::remove_dir_all(legacy);
    }
    let cleanup = if removed > 0 {
        tr!(" (removed {} for apps no longer installed)", removed)
    } else {
        String::new()
    };
    println!("{}", tr!("Synced {} shortcuts into the Start Menu folder \"Orchard macOS Apps\"{}", created.len(), cleanup));
    Ok(())
}

/// Started from a shortcut or Explorer, `wsm` gets a console of its own (minimized by the
/// shortcut). Release it, so a seamless macOS app has no console window or taskbar button
/// beside it. Started from a terminal the console is shared, and nothing changes.
#[cfg(target_os = "windows")]
fn release_private_console() -> bool {
    use windows::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    let mut pids = [0u32; 4];
    let private = unsafe { GetConsoleProcessList(&mut pids) } == 1;
    if private {
        let _ = unsafe { FreeConsole() };
    }
    private
}

async fn cmd_devices(mut config: WsmConfig, cfg_path: &Path, action: DeviceCommands) -> Result<()> {
    match action {
        DeviceCommands::List => {
            println!("{}", tr!("=== Orchard (wsm-rs) Host Device Passthrough ==="));
            println!(
                "{}", tr!("  Audio Output (Speakers):  {}", if config.audio.enabled && config.devices.audio_output { tr!("ENABLED") } else { tr!("DISABLED") }));
            println!(
                "{}", tr!("  Audio Input (Microphone): {}", if config.audio.enabled && config.audio.enable_microphone && config.devices.audio_input {
                    tr!("ENABLED")
                } else {
                    tr!("DISABLED")
                }));
            println!(
                "{}", tr!("  Bluetooth Passthrough:    {} ({})", if config.devices.bluetooth_passthrough { tr!("ENABLED") } else { tr!("DISABLED") }, config.devices.bluetooth_usb.as_deref().unwrap_or(tr!("not assigned"))));
            println!(
                "{}", tr!("  Webcam Passthrough:       {} ({})", if config.devices.webcam_passthrough { tr!("ENABLED") } else { tr!("DISABLED") }, config.devices.webcam_usb.as_deref().unwrap_or(tr!("not assigned"))));
            println!(
                "{}", tr!("  Extra USB Devices:        {}", if config.devices.usb_passthrough.is_empty() {
                    tr!("none").to_string()
                } else {
                    config.devices.usb_passthrough.join(", ")
                }));
            println!(
                "{}", tr!("  iPhone/iPad Auto-Attach:  {}{}", if config.devices.auto_attach_ios { tr!("ENABLED") } else { tr!("DISABLED") }, if config.devices.keep_on_host.is_empty() {
                    String::new()
                } else {
                    tr!(" (kept on host: {})", config.devices.keep_on_host.join(", "))
                }));
            println!();
            println!("{}", tr!("Detected Host PC Hardware:"));
            usb::print_live_usb(&config).await;
            #[cfg(target_os = "windows")]
            {
                let ps = r#"
                    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
                    Write-Output $env:ORCHARD_HEADER_0
                    Get-PnpDevice -Class AudioEndpoint -Status OK -ErrorAction SilentlyContinue |
                        Select-Object -First 8 |
                        ForEach-Object { Write-Output ("    - " + $_.FriendlyName) }
                    Write-Output $env:ORCHARD_HEADER_1
                    Get-PnpDevice -Class Bluetooth -Status OK -ErrorAction SilentlyContinue |
                        Where-Object { $_.InstanceId -match 'USB\\VID_([0-9A-F]{4})&PID_([0-9A-F]{4})' } |
                        ForEach-Object {
                            $null = $_.InstanceId -match 'VID_([0-9A-F]{4})&PID_([0-9A-F]{4})'
                            Write-Output ("    - " + $_.FriendlyName + "  [USB " + $Matches[1].ToLower() + ":" + $Matches[2].ToLower() + "]")
                        }
                    Write-Output $env:ORCHARD_HEADER_2
                    Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue |
                        Where-Object { $_.InstanceId -match '^USB\\VID_05AC&PID_([0-9A-F]{4})\\' } |
                        ForEach-Object {
                            $null = $_.InstanceId -match 'PID_([0-9A-F]{4})'
                            Write-Output ("    - " + $_.FriendlyName + "  [USB 05ac:" + $Matches[1].ToLower() + "]")
                        }
                    Write-Output $env:ORCHARD_HEADER_3
                    Get-PnpDevice -Class Camera,Image -Status OK -ErrorAction SilentlyContinue |
                        Where-Object { $_.InstanceId -match 'USB\\VID_([0-9A-F]{4})&PID_([0-9A-F]{4})' } |
                        ForEach-Object {
                            $null = $_.InstanceId -match 'VID_([0-9A-F]{4})&PID_([0-9A-F]{4})'
                            Write-Output ("    - " + $_.FriendlyName + "  [USB " + $Matches[1].ToLower() + ":" + $Matches[2].ToLower() + "]")
                        }
                "#;
                if let Ok(out) = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", ps])
                    .env("ORCHARD_HEADER_0", format!("  {}", tr!("[Audio Endpoints]")))
                    .env("ORCHARD_HEADER_1", format!("  {}", tr!("[Bluetooth Adapters]")))
                    .env("ORCHARD_HEADER_2", format!("  {}", tr!("[Apple devices (iPhone, iPad)]")))
                    .env("ORCHARD_HEADER_3", format!("  {}", tr!("[Webcams / Cameras]")))
                    .output()
                {
                    print!("{}", String::from_utf8_lossy(&out.stdout));
                }
                let has_usbipd = std::process::Command::new("usbipd")
                    .arg("--version")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                println!(
                    "{}", tr!("  [UsbDk driver]: {}", if wsm_hypervisor::usb::usbdk_installed() {
                        tr!("installed (QEMU for Windows can open USB devices)")
                    } else {
                        tr!("not installed; QEMU for Windows needs it for USB passthrough (https://github.com/daynix/UsbDk/releases)")
                    }));
                println!(
                    "{}", tr!("  [USB/IP Bridge]: {}", if has_usbipd {
                        tr!("usbipd-win READY (supports USB & Bluetooth passthrough to WSL2 KVM)")
                    } else {
                        tr!("install usbipd-win (`winget install dorssel.usbipd-win`) for USB/Bluetooth passthrough into WSL2 KVM")
                    }));
            }
            #[cfg(not(target_os = "windows"))]
            {
                if let Ok(out) = std::process::Command::new("lsusb").output() {
                    print!("{}", String::from_utf8_lossy(&out.stdout));
                }
            }
            Ok(())
        }
        DeviceCommands::Enable { kind, usb } => {
            match kind.to_ascii_lowercase().as_str() {
                "audio" | "output" | "speakers" => {
                    config.audio.enabled = true;
                    config.devices.audio_output = true;
                    println!("{}", tr!("Enabled host audio output passthrough (CoreAudio ICH9 HDA)."));
                }
                "mic" | "microphone" | "input" => {
                    config.audio.enabled = true;
                    config.audio.enable_microphone = true;
                    config.devices.audio_input = true;
                    println!("{}", tr!("Enabled host microphone / audio input passthrough (hda-duplex)."));
                }
                "bluetooth" | "bt" => {
                    config.devices.bluetooth_passthrough = true;
                    if let Some(id) = usb {
                        config.devices.bluetooth_usb = Some(id);
                    }
                    println!(
                        "{}", tr!("Enabled Bluetooth USB passthrough ({}).", config.devices.bluetooth_usb.as_deref().unwrap_or(tr!("pass --usb <vid:pid> to bind adapter"))));
                }
                "webcam" | "camera" => {
                    config.devices.webcam_passthrough = true;
                    if let Some(id) = usb {
                        config.devices.webcam_usb = Some(id);
                    }
                    println!(
                        "{}", tr!("Enabled Webcam USB passthrough ({}).", config.devices.webcam_usb.as_deref().unwrap_or(tr!("pass --usb <vid:pid> to bind camera"))));
                }
                "ios" | "iphone" | "ipad" => {
                    config.devices.auto_attach_ios = true;
                    println!("{}", tr!("Enabled iPhone / iPad auto-attach."));
                }
                other => anyhow::bail!("{}", tr!("unknown device kind '{}' (use: audio, mic, bluetooth, webcam, ios)", other)),
            }
            config.save(cfg_path)?;
            println!("{}", tr!("Saved configuration to {}. Run `wsm --shutdown` to apply it; the next command starts macOS with the new settings.", cfg_path.display()));
            Ok(())
        }
        DeviceCommands::Disable { kind } => {
            match kind.to_ascii_lowercase().as_str() {
                "audio" | "output" | "speakers" => config.devices.audio_output = false,
                "mic" | "microphone" | "input" => {
                    config.audio.enable_microphone = false;
                    config.devices.audio_input = false;
                }
                "bluetooth" | "bt" => config.devices.bluetooth_passthrough = false,
                "webcam" | "camera" => config.devices.webcam_passthrough = false,
                "ios" | "iphone" | "ipad" => config.devices.auto_attach_ios = false,
                other => anyhow::bail!("{}", tr!("unknown device kind '{}' (use: audio, mic, bluetooth, webcam, ios)", other)),
            }
            config.save(cfg_path)?;
            println!("{}", tr!("Disabled '{}' passthrough in {}.", kind, cfg_path.display()));
            Ok(())
        }
        DeviceCommands::Attach { vid_pid, no_save } => {
            let id = parse_usb_id_arg(&vid_pid)?;
            if !no_save {
                let same = |x: &String| wsm_hypervisor::usb::UsbId::parse(x) == Some(id);
                if !config.devices.usb_passthrough.iter().any(same) {
                    config.devices.usb_passthrough.push(id.to_string());
                }
                config.devices.keep_on_host.retain(|x| !same(x));
                config.save(cfg_path)?;
            }
            match usb::live_attach(&config, id).await {
                Some(Ok(msg)) => println!("{msg}"),
                Some(Err(msg)) if usb::is_not_running(&msg) => {
                    if no_save {
                        anyhow::bail!("{}", tr!("{}; nothing attached (drop --no-save to save it for the next start)", msg));
                    }
                    println!("{}", tr!("Saved {} in {}. macOS is not running; QEMU gets it at the next start.", id, cfg_path.display()));
                }
                Some(Err(msg)) => {
                    if !no_save {
                        println!("{}", tr!("Saved {} in {}.", id, cfg_path.display()));
                    }
                    anyhow::bail!("{msg}");
                }
                None if no_save => anyhow::bail!("{}", tr!("wsmd is not running; nothing attached")),
                None => println!("{}", tr!("Saved {} in {}. QEMU gets it the next time macOS starts.", id, cfg_path.display())),
            }
            Ok(())
        }
        DeviceCommands::Detach { vid_pid, keep_on_host } => {
            let id = parse_usb_id_arg(&vid_pid)?;
            let same = |x: &String| wsm_hypervisor::usb::UsbId::parse(x) == Some(id) || x == &vid_pid;
            config.devices.usb_passthrough.retain(|x| !same(x));
            if keep_on_host && !config.devices.keep_on_host.iter().any(same) {
                config.devices.keep_on_host.push(id.to_string());
            }
            config.save(cfg_path)?;
            match usb::live_detach(&config, id).await {
                Some(Ok(msg)) => println!("{msg}"),
                Some(Err(msg)) if usb::is_not_running(&msg) => {}
                Some(Err(msg)) => anyhow::bail!("{msg}"),
                None => {}
            }
            println!(
                "{}", tr!("Removed {} from {}{}.", id, cfg_path.display(), if keep_on_host { tr!(" and added it to [devices] keep_on_host") } else { "" }));
            Ok(())
        }
        DeviceCommands::UdevRule => {
            print!("{}", wsm_hypervisor::usb::LINUX_UDEV_RULE);
            Ok(())
        }
    }
}

fn parse_usb_id_arg(spec: &str) -> Result<wsm_hypervisor::usb::UsbId> {
    wsm_hypervisor::usb::UsbId::parse(spec).ok_or_else(|| {
        anyhow::anyhow!("{}", tr!("'{}' is not a USB ID: use vid:pid with four hex digits each, for example 05ac:12a8 (`wsm devices list` shows them)", spec))
    })
}

fn read_password_masked(prompt: &str) -> Result<String> {
    use std::io::Write;
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();

    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Console::{
            CONSOLE_MODE, ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE,
            SetConsoleMode,
        };
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE)? };
        let mut orig_mode = CONSOLE_MODE(0);
        let changed = unsafe { GetConsoleMode(handle, &mut orig_mode).is_ok() };
        if changed {
            let masked = CONSOLE_MODE(orig_mode.0 & !ENABLE_ECHO_INPUT.0);
            let _ = unsafe { SetConsoleMode(handle, masked) };
        }
        let mut line = String::new();
        let res = std::io::stdin().read_line(&mut line);
        if changed {
            let _ = unsafe { SetConsoleMode(handle, orig_mode) };
        }
        eprintln!();
        res?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = std::process::Command::new("stty").arg("-echo").status();
        let mut line = String::new();
        let res = std::io::stdin().read_line(&mut line);
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
        res?;
        Ok(line.trim_end_matches(['\r', '\n']).to_string())
    }
}

/// Map a printable ASCII character to `(needs_shift, qemu_qcode)`.
fn char_to_qmp_keys(ch: char) -> Option<(bool, &'static str)> {
    if ch.is_control() {
        return None;
    }
    wsm_hypervisor::keys::char_to_qcode(ch)
}

/// Extract the TCP port when a URL targets host loopback (`127.0.0.1`, `localhost`, or `[::1]`)
/// so `orchard-agent` can mirror it on macOS loopback before Safari navigates.
fn extract_localhost_port(url: &str) -> Option<u16> {
    let trimmed = url.trim();
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (443u16, r)
    } else {
        let r = trimmed.strip_prefix("http://")?;
        (80u16, r)
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let (host, port_str) = if let Some(after_bracket) = host_port.strip_prefix('[') {
        let (h, tail) = after_bracket.split_once(']')?;
        let p = tail.strip_prefix(':');
        (h, p)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        (h, Some(p))
    } else {
        (host_port, None)
    };
    let is_local = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1";
    if !is_local {
        return None;
    }
    match port_str {
        Some(p) => p.parse::<u16>().ok().filter(|&n| n > 0),
        None => Some(default_port),
    }
}

#[cfg(test)]
mod tests {
    use super::{char_to_qmp_keys, extract_localhost_port, parse_virtual_gb};

    #[test]
    fn closed_pipes_are_not_reported_as_crashes() {
        use super::is_closed_output_panic;
        assert!(is_closed_output_panic("failed printing to stdout: Broken pipe (os error 32)"));
        assert!(is_closed_output_panic("failed printing to stdout: The pipe is being closed. (os error 232)"));
        assert!(!is_closed_output_panic("failed printing to stdout: Access is denied. (os error 5)"));
        assert!(!is_closed_output_panic("index out of bounds (os error 32)"));
    }

    #[tokio::test]
    async fn vm_transition_only_accepts_explicit_success() {
        use super::{DaemonResponse, await_vm_transition};
        let accepted = DaemonResponse::Ok { message: "started".into() };
        let reply = await_vm_transition(async { Ok(accepted) }).await.unwrap();
        assert!(matches!(reply, DaemonResponse::Ok { message } if message == "started"));
        let rejected = DaemonResponse::Error { message: "disk unavailable".into() };
        let error = await_vm_transition(async { Ok(rejected) }).await.unwrap_err();
        assert!(error.to_string().contains("disk unavailable"));
        assert!(await_vm_transition(async { Ok(DaemonResponse::Apps(vec![])) }).await.is_err());
    }

    #[tokio::test]
    async fn vm_transition_propagates_a_lost_reply() {
        let error = super::await_vm_transition(async { anyhow::bail!("lost reply") }).await.unwrap_err();
        assert!(error.to_string().contains("lost reply"));
    }

    #[test]
    fn only_a_mac_with_no_boot_image_and_no_installed_disk_is_new() {
        let dir = std::env::temp_dir().join(format!("wsm-new-mac-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (image, disk) = (dir.join("OpenCore.img"), dir.join("macos.qcow2"));
        let new = || super::is_new_machine(&image, &image, &disk);
        assert!(new(), "nothing there yet");
        let file = std::fs::File::create(&disk).unwrap();
        assert!(new(), "an empty disk");
        file.set_len(2 << 30).unwrap();
        assert!(!new(), "macOS is on the disk");
        file.set_len(0).unwrap();
        std::fs::write(&image, b"img").unwrap();
        assert!(!new(), "an existing boot image");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shutdown_or_crash_ends_a_pending_launch() {
        use super::check_boot_state;
        use wsm_hypervisor::VmState::*;
        for state in [Starting, Running] {
            assert!(check_boot_state(state, None).is_ok());
        }
        for state in [Stopped, Stopping, Paused, Error] {
            assert!(check_boot_state(state, None).is_err());
        }
        let reason = check_boot_state(Error, Some("QEMU stopped")).unwrap_err();
        assert!(reason.to_string().contains("QEMU stopped"));
    }

    #[test]
    fn cold_boot_budget_is_specific_to_macos27() {
        use super::guest_wait_secs;
        use wsm_hypervisor::VmState::*;
        assert_eq!(guest_wait_secs(false, Stopped, 0), 180);
        assert_eq!(guest_wait_secs(true, Paused, 30), 180);
        assert_eq!(guest_wait_secs(true, Stopped, 9999), 35 * 60);
        assert_eq!(guest_wait_secs(true, Starting, 0), 35 * 60);
        assert_eq!(guest_wait_secs(true, Running, 181), 35 * 60 - 181);
        assert_eq!(guest_wait_secs(true, Running, 24 * 3600), 180);
    }

    #[test]
    fn xcode_consent_is_explicit_and_incompatible_with_inspection() {
        use clap::Parser;
        for consent in [false, true] {
            let mut args = vec!["wsm", "install", "Xcode.xip"];
            if consent {
                args.push("--accept-xcode-license");
            }
            let cli = super::Cli::try_parse_from(&args).unwrap();
            let super::Commands::Install { accept_xcode_license, .. } = cli.command else {
                panic!("expected install");
            };
            assert_eq!(accept_xcode_license, consent);
            args.push("--inspect-only");
            assert_eq!(super::Cli::try_parse_from(args).is_err(), consent);
        }
    }

    #[test]
    fn installer_file_is_for_unattended_cache_enabled_installs() {
        use clap::Parser;
        for flag in ["--no-installer-cache", "--manual"] {
            assert!(super::Cli::try_parse_from(["wsm", "install-os", "--installer", "local.pkg", flag]).is_err());
        }
        assert!(super::Cli::try_parse_from(["wsm", "install-os", "--installer", "local.pkg"]).is_ok());
    }

    #[test]
    fn a_disk_written_after_setup_stopped_counts_as_used() {
        let disk = std::env::temp_dir().join(format!("wsm-used-disk-{}.qcow2", std::process::id()));
        std::fs::write(&disk, b"x").unwrap();
        let now = wsm_core::setup_state::unix_now();
        assert!(!super::written_since(&disk, now));
        assert!(super::written_since(&disk, now - 3600));
        std::fs::remove_file(&disk).unwrap();
        assert!(super::written_since(&disk, now), "unknown");
    }

    #[test]
    fn reads_the_virtual_size_from_qemu_img_info() {
        let json = br#"{"virtual-size": 85899345920, "filename": "macos.qcow2", "format": "qcow2"}"#;
        assert_eq!(parse_virtual_gb(json), Some(80));
        assert_eq!(parse_virtual_gb(b"{}"), None);
        assert_eq!(parse_virtual_gb(b"not json"), None);
    }

    /// `wsm ios install` passes canonicalize() output, which is `\\?\C:\...` on Windows.
    #[cfg(windows)]
    #[test]
    fn verbatim_windows_paths_translate_to_host_volume() {
        let cfg = wsm_core::WsmConfig::default();
        assert_eq!(
            super::translate_host_dir(&cfg, r"\\?\C:\build\App.app"),
            "/Volumes/Host/C/build/App.app"
        );
    }

    #[test]
    fn run_arguments_map_host_files_to_macos_paths() {
        let cfg = wsm_core::WsmConfig::default();
        // URLs, options, macOS paths and names that are not host files pass through.
        for keep in ["https://webkit.org", "--new-window", "/Volumes/Host/C/x", "no-such-file-xyz"] {
            assert_eq!(super::host_arg_to_guest(&cfg, keep), keep);
        }
        let dir = std::env::current_dir().unwrap();
        let guest = super::host_arg_to_guest(&cfg, &dir.to_string_lossy());
        assert!(guest.starts_with("/Volumes/Host/"), "{guest}");
        assert!(!guest.contains('\\'), "{guest}");
        // A relative path is taken from the current folder.
        assert_eq!(super::host_arg_to_guest(&cfg, "."), guest);
    }

    #[test]
    fn extracts_localhost_ports_for_safari_forwarding() {
        assert_eq!(extract_localhost_port("http://127.0.0.1:8088/"), Some(8088));
        assert_eq!(extract_localhost_port("http://localhost:3000/app?x=1"), Some(3000));
        assert_eq!(extract_localhost_port("https://[::1]:5173/index.html"), Some(5173));
        assert_eq!(extract_localhost_port("http://localhost"), Some(80));
        assert_eq!(extract_localhost_port("https://webkit.org"), None);
    }

    #[test]
    fn maps_ascii_password_chars_to_qmp_qcodes() {
        assert_eq!(char_to_qmp_keys('a'), Some((false, "a")));
        assert_eq!(char_to_qmp_keys('Z'), Some((true, "z")));
        assert_eq!(char_to_qmp_keys('7'), Some((false, "7")));
        assert_eq!(char_to_qmp_keys('!'), Some((true, "1")));
        assert_eq!(char_to_qmp_keys('@'), Some((true, "2")));
        assert_eq!(char_to_qmp_keys(' '), Some((false, "spc")));
        assert_eq!(char_to_qmp_keys('_'), Some((true, "minus")));
    }
}

/// `1h 02m`, `17m 37s`, `42s`.
fn human_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod control_port_tests {
    #[test]
    fn names_a_port_that_is_taken() {
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = other.local_addr().unwrap().to_string();
        assert!(super::control_port_problem(&addr).unwrap().contains(&addr));
        drop(other);
        assert_eq!(super::control_port_problem(&addr), None);
    }
}

#[cfg(test)]
mod human_duration_tests {
    #[test]
    fn formats_like_a_person_would() {
        assert_eq!(super::human_duration(42), "42s");
        assert_eq!(super::human_duration(17 * 60 + 37), "17m 37s");
        assert_eq!(super::human_duration(3600 + 2 * 60 + 5), "1h 02m");
    }
}

#[cfg(all(test, any(target_os = "windows", target_os = "linux")))]
mod shortcut_tests {
    use super::*;

    #[test]
    fn launchers_open_the_instance_they_were_made_for() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(shortcut_selection("macOS", &default_config_path()).1, "macOS");
        assert_eq!(
            shortcut_selection("lab", &wsl::instance_config_path("lab")),
            (args(&["--instance", "lab"]), "lab".to_string())
        );
        let own = std::env::temp_dir().join("my vm").join("wsm.toml");
        assert_eq!(shortcut_selection("macOS", &own).0, args(&["--config", &own.display().to_string()]));
        // Launchers start in another folder.
        assert!(Path::new(&shortcut_selection("macOS", Path::new("wsm.toml")).0[1]).is_absolute());
    }
}
