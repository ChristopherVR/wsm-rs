mod agent_client;
#[cfg(target_os = "windows")]
mod dcomp;
#[cfg(target_os = "windows")]
mod ole_drag;
mod parity;
mod shell;
mod viewer;

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;
use bytes::BytesMut;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;
use wsm_core::{WsmConfig, default_config_path, detect_host_capabilities};
use wsm_daemon::{DaemonRequest, DaemonResponse, WsmDaemon, send_daemon_request};
use wsm_gpu::{ShaderCache, TileCompositorEngine, probe_vulkan};
use wsm_hypervisor::build_macos_qemu_command;
use wsm_integration::{
    MacOsRelease, PathTranslator, download_recovery_assets, generate_opencore_config_plist,
    inspect_apple_package, resolve_apple_recovery_image, sync_app_shortcuts,
};
use wsm_proto::{
    CompositorMessage, PixelFormat, ShaderStage, WsmMessage, encode_message,
};

#[derive(Parser, Debug)]
#[command(
    name = "wsm",
    version,
    about = "Orchard (wsm-rs) - High-performance, multi-threaded macOS Subsystem for Windows & Linux"
)]
struct Cli {
    /// Optional path to wsm.toml config file.
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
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
    /// Terminal-first macOS OS provisioning (similar to `wsl --install`): reserves disk, fetches Apple Recovery, and boots headless.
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
    },
    /// One-step zero-config setup (or power-user custom runtime overrides).
    Setup {
        /// Target macOS release to provision (tahoe, sequoia, sonoma, ventura, monterey).
        #[arg(long, default_value = "tahoe")]
        macos: String,
        /// Download the official macOS BaseSystem.dmg directly from Apple's recovery servers.
        #[arg(long, default_value_t = false)]
        download: bool,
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
        /// VNC/RFB address of the running QEMU display.
        #[arg(long, default_value = "127.0.0.1:5900")]
        addr: String,
        /// Optional: wrap the display in a standard Windows 11 title bar instead of pure macOS chrome.
        #[arg(long, default_value_t = false)]
        win_frame: bool,
    },
    /// Stop the background macOS VM.
    Stop {
        #[arg(long, default_value_t = false)]
        force: bool,
    },
    /// Pause the macOS VM (reclaims memory via VirtIO ballooning).
    Pause,
    /// Resume a paused macOS VM.
    Resume,
    /// Show VM lifecycle status and live performance telemetry.
    Status,
    /// List installed macOS apps and optionally sync Start Menu / .desktop shortcuts.
    Apps {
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
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
    },
    /// Open an interactive macOS zsh shell inline inside this terminal (use --gui to open Terminal.app).
    #[command(alias = "terminal", alias = "term")]
    Shell {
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
        /// Also place shortcut on the Windows Desktop (default: true).
        #[arg(long, default_value_t = true)]
        desktop: bool,
    },
    /// List live macOS application windows reported by orchard-agent.
    Windows,
    /// Sign in to the macOS login screen from the terminal (sends masked password via QEMU QMP and waits for orchard-agent).
    Login {
        /// Optional password (omit to type interactively with hidden echo).
        #[arg(long)]
        password: Option<String>,
        /// Read password from stdin (one line, for scripts/pipelines).
        #[arg(long, default_value_t = false)]
        password_stdin: bool,
        /// QEMU QMP address for sending login keystrokes.
        #[arg(long, default_value = "127.0.0.1:47902")]
        qmp_addr: String,
        /// Maximum seconds to wait for macOS desktop unlock (orchard-agent online).
        #[arg(long, default_value_t = 30)]
        wait_secs: u64,
    },
    /// Mount all Windows host drives (/Volumes/Host/C, D, ...) and sync WSL-style network config inside macOS.
    MountHost,
    /// Configure host PC hardware passthrough (audio output, microphone, Bluetooth, webcam, USB).
    Devices {
        #[command(subcommand)]
        action: DeviceCommands,
    },
    /// Inspect and install a .dmg, .pkg, .zip, .xip, or .app bundle into macOS (with automatic Xcode first-launch setup).
    Install {
        path: PathBuf,
        /// Only inspect the package locally without installing into macOS.
        #[arg(long, default_value_t = false)]
        inspect_only: bool,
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
        /// Virtual display resolution (e.g. 1920x1080 or 2560x1440).
        #[arg(long)]
        resolution: Option<String>,
        /// UI scale ("auto" or 100..300 in steps of 25).
        #[arg(long)]
        ui_scale: Option<String>,
    },
    /// Apply the Orchard / WSM guest performance profile inside macOS (trims PerfPowerServices, Spotlight, Siri, tips, widgets).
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
    /// Register Windows Explorer double-click handlers (HKCU) for .dmg, .pkg, and .app files.
    RegisterShell,
    /// Compact macos.qcow2 with zstd compression while the VM is stopped to reclaim host disk space.
    Compact,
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
    /// List available Apple macOS full installers or fetch macOS 26 Tahoe for Xcode 26 / Apple Developer App.
    UpgradeMacos {
        /// Target macOS version to download (e.g. 26.7.3).
        #[arg(long)]
        version: Option<String>,
        /// Download the full installer from Apple (~17.5 GB) instead of only listing versions.
        #[arg(long, default_value_t = false)]
        fetch: bool,
    },
    /// Execute a command inside the macOS guest.
    Exec {
        command: String,
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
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
    /// Benchmark real downloaded macOS .dmg/.pkg/.app packages + Safari through the full subsystem.
    BenchApps {
        /// Directory containing .dmg, .pkg, or .app packages.
        #[arg(default_value = "bench-apps")]
        dir: PathBuf,
        /// Number of composited frames per window to stress-test.
        #[arg(long, default_value_t = 60)]
        frames: u32,
    },
    /// Run a full end-to-end in-process WSM subsystem demo (daemon + guest + vGPU + compositor).
    Demo {
        /// Open real host OS windows instead of headless compositor.
        #[arg(long, default_value_t = false)]
        native_windows: bool,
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
    /// Attach an arbitrary host USB device by VID:PID (e.g. 05ac:12a8) to macOS.
    Attach {
        vid_pid: String,
    },
    /// Detach a previously attached host USB device by VID:PID.
    Detach {
        vid_pid: String,
    },
}

#[derive(Subcommand, Debug)]
enum GpuCommands {
    /// Probe Vulkan loader and host GPU readiness.
    Info,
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

async fn send_or_autostart(config: &WsmConfig, req: &DaemonRequest) -> Result<DaemonResponse> {
    if let Ok(resp) = send_daemon_request(&config.daemon.control_addr, req).await {
        return Ok(resp);
    }

    // Single-binary auto-start: spawn `wsm daemon` in the background automatically
    let self_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("wsm"));
    let mut cmd = std::process::Command::new(&self_exe);
    cmd.arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let _ = cmd.spawn();

    // Wait briefly for the daemon control plane to come online
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if let Ok(resp) = send_daemon_request(&config.daemon.control_addr, req).await {
            return Ok(resp);
        }
    }

    send_daemon_request(&config.daemon.control_addr, req).await
}

/// Ensure the macOS VM is running (auto-resuming if paused or starting if stopped), wait for
/// `orchard-agent` to come online past boot/login/standby, and wake the macOS display.
async fn ensure_guest_ready(config: &WsmConfig) -> bool {
    let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);

    if let Ok(DaemonResponse::Status(st)) =
        send_or_autostart(config, &DaemonRequest::Status).await
    {
        match st.state {
            wsm_hypervisor::VmState::Paused => {
                println!("Resuming paused macOS subsystem...");
                let _ = send_or_autostart(config, &DaemonRequest::ResumeVm).await;
            }
            wsm_hypervisor::VmState::Stopped | wsm_hypervisor::VmState::Error => {
                println!("Starting macOS subsystem...");
                let _ = send_or_autostart(config, &DaemonRequest::StartVm { gui: false }).await;
            }
            _ => {}
        }
    }

    if !agent.ping() {
        println!("Waiting for macOS session to finish booting (avoiding standby/boot screen)...");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
            if agent.ping() {
                break;
            }
        }
    }

    if agent.ping() {
        // Wake macOS display out of any standby/sleep state before attaching the seamless window
        let _ = agent.exec_command("caffeinate", &["-u".into(), "-t".into(), "2".into()]);
        true
    } else {
        false
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("warn".parse()?))
        .init();

    let cli = Cli::parse();
    let cfg_path = cli.config.unwrap_or_else(default_config_path);
    let config = WsmConfig::load_or_default(&cfg_path)?;

    match cli.command {
        Commands::Daemon {
            headless,
            simulator,
        } => {
            let daemon = WsmDaemon::new(config, simulator, headless);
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
        } => cmd_install_os(config, &cfg_path, &macos, disk_gb, headless).await,
        Commands::Setup {
            macos,
            download,
            check_only,
            recovery_dmg,
            disk_image,
            qemu,
            opencore,
            ovmf_code,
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
            )
            .await
        }
        Commands::Init { write_opencore } => cmd_init(&config, &cfg_path, write_opencore),
        Commands::Start { gui, win_frame } => {
            let resp = send_or_autostart(&config, &DaemonRequest::StartVm { gui }).await?;
            print_response(resp);
            if gui {
                println!("Opening borderless native macOS display window (127.0.0.1:5900)...");
                viewer::run_native_vnc_viewer(
                    "127.0.0.1:5900",
                    "Orchard - macOS 15 Sequoia",
                    win_frame,
                )?;
            }
            Ok(())
        }
        Commands::View { addr, win_frame } => {
            viewer::run_native_vnc_viewer(&addr, "Orchard - macOS 15 Sequoia", win_frame)
        }
        Commands::Stop { force } => {
            let resp = send_daemon_request(&config.daemon.control_addr, &DaemonRequest::StopVm { force }).await?;
            print_response(resp);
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
        Commands::Status => {
            let status = send_daemon_request(&config.daemon.control_addr, &DaemonRequest::Status).await?;
            print_response(status);
            if let Ok(tel) =
                send_daemon_request(&config.daemon.control_addr, &DaemonRequest::Telemetry).await
            {
                print_response(tel);
            }
            Ok(())
        }
        Commands::Apps { sync_shortcuts } => {
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            if agent.ping()
                && let Ok(guest_apps) = agent.list_installed_apps()
                && !guest_apps.is_empty()
            {
                println!("Installed macOS applications ({}):", guest_apps.len());
                for app in &guest_apps {
                    println!(
                        "  - {:<24} {:<36} v{:<10} {}",
                        app.name, app.bundle_id, app.version, app.path
                    );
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
                        "Synced {} native shortcuts into {}",
                        report.created_or_updated,
                        report.target_dir.display()
                    );
                }
                return Ok(());
            }
            let resp = send_or_autostart(&config, &DaemonRequest::ListApps).await?;
            if let DaemonResponse::Apps(apps) = resp {
                println!("Installed macOS applications ({}):", apps.len());
                for app in &apps {
                    println!(
                        "  - {:<24} {:<30} v{}",
                        app.display_name.as_deref().unwrap_or(&app.name),
                        app.bundle_id,
                        app.version
                    );
                }
                if sync_shortcuts {
                    let report = sync_app_shortcuts(&apps, "wsm", None)?;
                    println!(
                        "Synced {} native shortcuts into {}",
                        report.created_or_updated,
                        report.target_dir.display()
                    );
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
            args,
        } => {
            // Terminal / zsh / bash replaces the current PowerShell view inline by default (WSL-style),
            // unless `--gui` is explicitly passed to launch macOS Terminal.app.
            let is_terminal = matches!(
                target.to_ascii_lowercase().as_str(),
                "terminal" | "terminal.app" | "com.apple.terminal" | "zsh" | "bash" | "sh" | "shell"
            );
            if is_terminal && !gui {
                return shell::run_inline_macos_shell(&config.daemon.guest_agent_addr);
            }
            let candidate = PathBuf::from(&target);
            let ext = candidate
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            let launch_target = if candidate.exists() && matches!(ext.as_str(), "dmg" | "pkg" | "app") {
                let abs = std::fs::canonicalize(&candidate).unwrap_or(candidate);
                let inspection = inspect_apple_package(&abs)?;
                println!(
                    "Detected {:?} ({}) - {} [{}]",
                    inspection.kind,
                    abs.file_name().and_then(|n| n.to_str()).unwrap_or(&target),
                    inspection.details,
                    if inspection.valid_signature { "VALID" } else { "UNVERIFIED" }
                );
                let install_resp = send_or_autostart(
                    &config,
                    &DaemonRequest::InstallPackage {
                        host_path: abs.display().to_string(),
                    },
                )
                .await?;
                print_response(install_resp);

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

            let first_arg = args.first().map(|s| s.as_str());
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            if ensure_guest_ready(&config).await {
                if let Some(u) = first_arg
                    && let Some(port) = extract_localhost_port(u)
                {
                    let _ = agent.forward_localhost_port(port);
                }
                println!(
                    "Launching '{}' in Seamless App-Only Mode (zero macOS desktop chrome)...",
                    launch_target
                );
                viewer::run_seamless_app_viewer(
                    "127.0.0.1:5900",
                    &config.daemon.guest_agent_addr,
                    &launch_target,
                    first_arg,
                    win_frame,
                    window_id,
                )?;
                return Ok(());
            }

            let resp = send_or_autostart(
                &config,
                &DaemonRequest::LaunchApp {
                    target: launch_target,
                    args,
                },
            )
            .await?;
            print_response(resp);
            Ok(())
        }
        Commands::Shell { gui, win_frame } => {
            if gui {
                viewer::run_seamless_app_viewer(
                    "127.0.0.1:5900",
                    &config.daemon.guest_agent_addr,
                    "Terminal",
                    None,
                    win_frame,
                    None,
                )?;
                Ok(())
            } else {
                shell::run_inline_macos_shell(&config.daemon.guest_agent_addr)
            }
        }
        Commands::Shortcut { app, desktop } => {
            create_windows_app_shortcut(&app, desktop, &config.daemon.guest_agent_addr)?;
            Ok(())
        }
        Commands::Windows => {
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            let wins = agent.list_windows()?;
            println!("Live macOS application windows ({}):", wins.len());
            for w in wins {
                println!(
                    "  [id={}] {:<18} ({}x{} at {},{})  \"{}\"",
                    w.id, w.owner, w.w, w.h, w.x, w.y, w.title
                );
            }
            Ok(())
        }
        Commands::Login {
            password,
            password_stdin,
            qmp_addr,
            wait_secs,
        } => cmd_login(&config, password, password_stdin, &qmp_addr, wait_secs),
        Commands::MountHost => {
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            let res = agent.setup_host_integration()?;
            println!("{}", serde_json::to_string_pretty(&res)?);
            Ok(())
        }
        Commands::Devices { action } => cmd_devices(config, &cfg_path, action),
        Commands::Install { path, inspect_only } => {
            if let Ok(inspection) = inspect_apple_package(&path) {
                println!("Package Inspection:");
                println!("  Path:      {}", inspection.path);
                println!("  Kind:      {:?}", inspection.kind);
                println!("  Size:      {} bytes", inspection.size_bytes);
                println!("  Signature: {}", if inspection.valid_signature { "VALID" } else { "UNVERIFIED" });
                println!("  Details:   {}", inspection.details);
            }
            if !inspect_only {
                let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
                if agent.ping() {
                    parity::cmd_install_live(&config, &path)?;
                    return Ok(());
                }
                let resp = send_daemon_request(
                    &config.daemon.control_addr,
                    &DaemonRequest::InstallPackage {
                        host_path: path.display().to_string(),
                    },
                )
                .await?;
                print_response(resp);
            }
            Ok(())
        }
        Commands::VmCmd => parity::cmd_vm_cmd(&config),
        Commands::Resources {
            cpus,
            memory,
            resolution,
            ui_scale,
        } => parity::cmd_resources(config, &cfg_path, cpus, memory, resolution, ui_scale),
        Commands::Trim { password, force } => parity::cmd_trim(&config, password, force),
        Commands::SimTune => parity::cmd_sim_tune(&config),
        Commands::RegisterShell => parity::cmd_register_shell(),
        Commands::Compact => parity::cmd_compact(&config),
        Commands::Diagnostics => parity::cmd_diagnostics(&config, &cfg_path),
        Commands::Autologin {
            user,
            password,
            disable,
        } => {
            let pw = match password {
                Some(p) => p,
                None => read_password_masked("macOS password: ")?,
            };
            parity::cmd_autologin(&config, &user, &pw, disable)
        }
        Commands::UpgradeMacos { version, fetch } => {
            parity::cmd_upgrade_macos(&config, version, fetch)
        }
        Commands::Exec { command, args } => {
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            if agent.ping() {
                let (code, stdout, stderr) = agent.exec_command(&command, &args)?;
                if !stdout.is_empty() {
                    print!("{stdout}");
                }
                if !stderr.is_empty() {
                    eprint!("{stderr}");
                }
                if code != 0 {
                    std::process::exit(code);
                }
                return Ok(());
            }
            let resp = send_daemon_request(
                &config.daemon.control_addr,
                &DaemonRequest::ExecCommand { command, args },
            )
            .await?;
            print_response(resp);
            Ok(())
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
                let info = probe_vulkan();
                println!("=== WSM-RS Metal-to-Vulkan vGPU Probe ===");
                println!("  Vulkan Loader:     {}", info.library_name);
                println!("  Loader Found:      {}", info.loader_found);
                println!(
                    "  Instance API Ver:  {}",
                    info.instance_api_version.as_deref().unwrap_or("N/A")
                );
                println!("  HW Accel Ready:    {}", info.hardware_acceleration_ready);
                Ok(())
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
            if webdriver {
                let wd_resp = send_or_autostart(
                    &config,
                    &DaemonRequest::ExecCommand {
                        command: "safaridriver".into(),
                        args: vec!["--port".into(), "4444".into()],
                    },
                )
                .await?;
                println!("Safari WebDriver ready at http://127.0.0.1:4444");
                print_response(wd_resp);
            }
            let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
            if ensure_guest_ready(&config).await {
                if let Some(port) = extract_localhost_port(&url) {
                    let _ = agent.forward_localhost_port(port);
                }
                println!("Opening Safari ({url}) in Seamless App-Only Mode...");
                viewer::run_seamless_app_viewer(
                    "127.0.0.1:5900",
                    &config.daemon.guest_agent_addr,
                    "Safari",
                    Some(&url),
                    win_frame,
                    None,
                )?;
                return Ok(());
            }
            let resp = send_or_autostart(
                &config,
                &DaemonRequest::LaunchApp {
                    target: "com.apple.Safari".into(),
                    args: vec![url],
                },
            )
            .await?;
            print_response(resp);
            Ok(())
        }
        Commands::BenchApps { dir, frames } => cmd_bench_apps(config, &dir, frames).await,
        Commands::Demo { native_windows } => cmd_demo(config, !native_windows).await,
    }
}

fn cmd_doctor(config: &WsmConfig) -> Result<()> {
    let caps = detect_host_capabilities();
    let vk = probe_vulkan();
    let qemu_spec = build_macos_qemu_command(config, caps.os, caps.hypervisor);

    println!("=== WSM-RS Host Diagnostics ===");
    println!("  Host OS:            {:?} ({})", caps.os, caps.os_version);
    println!("  Architecture:       {}", caps.arch);
    println!("  Logical CPUs:       {} (recommended VM vCPUs: {})", caps.logical_cpus, caps.recommended_vcpus);
    println!(
        "  System Memory:      {} MiB total / {} MiB available (recommended VM RAM: {} MiB)",
        caps.total_memory_mb, caps.available_memory_mb, caps.recommended_memory_mb
    );
    println!(
        "  Hypervisor:         {:?} [{}]",
        caps.hypervisor,
        if caps.hypervisor_available { "READY" } else { "NOT AVAILABLE" }
    );
    println!(
        "  Vulkan Loader:      {} [{}] (API: {})",
        vk.library_name,
        if vk.loader_found { "READY" } else { "MISSING" },
        vk.instance_api_version.as_deref().unwrap_or("N/A")
    );
    println!(
        "  reims-vgpu Metal3:  {} ({})",
        if caps.reims_vgpu_available { "READY (60 Hz + Metal2Vulkan)" } else { "FALLBACK (vmware-svga)" },
        caps.reims_rom_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "ReimsGraphics.rom not installed".into())
    );
    println!(
        "  QEMU Binary:        {}",
        config
            .vm
            .qemu_binary
            .as_ref()
            .or(caps.qemu_path.as_ref())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Not found in PATH (install QEMU for full VM mode)".into())
    );
    println!("  Display Server:     {}", caps.display_server);
    println!("  Audio Backend:      {}", caps.audio_backend);
    println!("  VirtIO-vsock:       {}", if caps.vsock_supported { "Supported" } else { "TCP Fallback" });
    println!("  QEMU Preview Args:  {} args configured", qemu_spec.args.len());
    Ok(())
}

async fn cmd_install_os(
    config: WsmConfig,
    cfg_path: &PathBuf,
    macos_release: &str,
    disk_gb: u32,
    headless: bool,
) -> Result<()> {
    let release = MacOsRelease::parse(macos_release)?;
    let data_dir = wsm_core::default_data_dir();
    let recovery_dir = data_dir.join("runtime").join("recovery");
    let img_dir = data_dir.join("images");
    std::fs::create_dir_all(&recovery_dir)?;
    std::fs::create_dir_all(&img_dir)?;
    config.save(cfg_path)?;

    let disk_gb = disk_gb.max(64);
    println!("=== Orchard (wsm-rs) Terminal macOS Provisioning ({}) ===", release.display_name());

    // 1. Download Apple BaseSystem.dmg if not already present
    let dmg_path = recovery_dir.join("BaseSystem.dmg");
    let raw_img = recovery_dir.join("BaseSystem.img");
    if !dmg_path.is_file() {
        println!("[1/4] Fetching official {} recovery from Apple...", release.display_name());
        let manifest = resolve_apple_recovery_image(release).await?;
        let mut last_pct = 0u64;
        let _ = download_recovery_assets(&manifest, &recovery_dir, |done, total| {
            if let Some(t) = total {
                let pct = (done * 100) / t.max(1);
                if pct >= last_pct + 10 {
                    last_pct = pct;
                    println!("      Downloading: {:>3}% ({:.1} / {:.1} MiB)", pct, done as f64 / 1048576.0, t as f64 / 1048576.0);
                }
            }
        })
        .await?;
    } else {
        println!("[1/4] Apple BaseSystem.dmg already cached.");
    }

    // 2. Convert BaseSystem.dmg -> bootable raw HFS+ BaseSystem.img
    let qemu_img = if cfg!(target_os = "windows") {
        let bundled = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("runtime").join("qemu").join("qemu-img.exe")))
            .filter(|p| p.is_file());
        bundled.unwrap_or_else(|| PathBuf::from(r"C:\Program Files\qemu\qemu-img.exe"))
    } else {
        PathBuf::from("qemu-img")
    };

    if !raw_img.is_file() {
        println!("[2/4] Converting BaseSystem.dmg to bootable HFS+ image...");
        let status = std::process::Command::new(&qemu_img)
            .args(["convert", "-f", "dmg", "-O", "raw"])
            .arg(&dmg_path)
            .arg(&raw_img)
            .status()?;
        if !status.success() {
            anyhow::bail!("qemu-img convert failed");
        }
    } else {
        println!("[2/4] Bootable BaseSystem.img already ready.");
    }

    // 3. Reserve minimum 64+ GiB sparse macos.qcow2 virtual disk
    let disk_path = &config.vm.disk_image;
    if !disk_path.is_file() {
        println!("[3/4] Creating {} GiB sparse macOS disk at {}...", disk_gb, disk_path.display());
        let status = std::process::Command::new(&qemu_img)
            .args(["create", "-f", "qcow2"])
            .arg(disk_path)
            .arg(format!("{disk_gb}G"))
            .status()?;
        if !status.success() {
            anyhow::bail!("qemu-img create failed");
        }
    } else {
        println!("[3/4] Virtual disk ready at {} ({} GiB reserved).", disk_path.display(), disk_gb);
    }

    // 4. Boot runtime via daemon
    println!("[4/4] Starting hardware-accelerated macOS runtime...");
    let resp = send_or_autostart(&config, &DaemonRequest::StartVm { gui: !headless }).await?;
    print_response(resp);
    if !headless {
        println!("Opening native macOS display (use Disk Utility to erase the {} GiB QEMU HARDDISK as APFS, then Install macOS).", disk_gb);
        viewer::run_native_vnc_viewer("127.0.0.1:5900", "Orchard - macOS Setup", false)?;
    } else {
        println!("Running headless in background. Use `wsm status` or `wsm view` anytime.");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_setup(
    mut config: WsmConfig,
    cfg_path: &PathBuf,
    macos_release: &str,
    download: bool,
    check_only: bool,
    recovery_dmg: Option<PathBuf>,
    disk_image: Option<PathBuf>,
    qemu: Option<PathBuf>,
    opencore: Option<PathBuf>,
    ovmf_code: Option<PathBuf>,
) -> Result<()> {
    let release = MacOsRelease::parse(macos_release)?;
    let (board_id, _) = release.recovery_identifiers();
    let caps = detect_host_capabilities();
    let runtime_dir = wsm_core::default_data_dir().join("runtime");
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
    config.save(cfg_path)?;

    // Provision internal bootloader metadata silently inside managed runtime dir
    let internal_boot = runtime_dir.join("boot-profile.plist");
    std::fs::write(&internal_boot, generate_opencore_config_plist(&config))?;

    println!("=== Orchard (wsm-rs) Subsystem Setup ===");
    println!("  Host Platform:    {:?} ({:?} hypervisor)", caps.os, caps.hypervisor);
    println!("  Target macOS:     {} (Board ID: {})", release.display_name(), board_id);
    println!("  Managed Runtime:  {}", runtime_dir.display());
    println!("  Config Saved:     {}", cfg_path.display());

    if let Some(custom_dmg) = recovery_dmg {
        let info = inspect_apple_package(&custom_dmg)?;
        println!(
            "  Custom Recovery:  {} ({:?}, sig={})",
            custom_dmg.display(),
            info.kind,
            if info.valid_signature { "VALID" } else { "UNVERIFIED" }
        );
    } else if check_only || download {
        println!("  Contacting Apple osrecovery.apple.com for {}...", release.display_name());
        let manifest = resolve_apple_recovery_image(release).await?;
        println!("  Apple CDN Image:  {}", manifest.image_url);
        println!("  Chunklist URL:    {}", manifest.chunklist_url);
        println!("  Image Hash:       {}", manifest.image_hash);

        if download {
            println!("  Downloading BaseSystem.dmg + chunklist into {}...", recovery_dir.display());
            let mut last_pct = 0u64;
            let assets = download_recovery_assets(&manifest, &recovery_dir, |done, total| {
                if let Some(t) = total {
                    let pct = (done * 100) / t.max(1);
                    if pct >= last_pct + 10 {
                        last_pct = pct;
                        println!(
                            "    Progress: {:>3}% ({:.1} / {:.1} MiB)",
                            pct,
                            done as f64 / (1024.0 * 1024.0),
                            t as f64 / (1024.0 * 1024.0)
                        );
                    }
                }
            })
            .await?;
            println!(
                "  Download Complete: {} ({:.2} MiB)",
                assets.dmg_path.display(),
                assets.dmg_bytes as f64 / (1024.0 * 1024.0)
            );
        }
    } else {
        println!("  Recovery Image:   Run with `--download` to fetch {} from Apple, or `--recovery-dmg <path>` to use your own.", release.display_name());
    }

    println!("\nNext steps:");
    println!("  1. Drop any .dmg/.pkg/.app directly onto: `wsm run <MyApp.dmg>` (auto-starts wsmd)");
    println!("  2. Or test Safari right away:             `wsm safari https://webkit.org`");
    Ok(())
}

fn cmd_init(config: &WsmConfig, cfg_path: &PathBuf, write_opencore: bool) -> Result<()> {
    config.save(cfg_path)?;
    println!("Saved WSM-RS config to {}", cfg_path.display());

    if write_opencore {
        let oc_path = cfg_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("opencore-config.plist");
        let plist_xml = generate_opencore_config_plist(config);
        std::fs::write(&oc_path, plist_xml)?;
        println!("Generated OpenCore profile at {}", oc_path.display());
    }

    let caps = detect_host_capabilities();
    let spec = build_macos_qemu_command(config, caps.os, caps.hypervisor);
    println!("\nTuned QEMU Command ({:?} / {:?}):\n{}", spec.host_os, spec.hypervisor, spec.to_command_line());
    Ok(())
}

fn cmd_gpu_bench(config: &WsmConfig, shader_count: usize, width: u32, height: u32) -> Result<()> {
    println!("=== WSM-RS Multi-Threaded GPU & Compositor Benchmark ===");
    println!(
        "  Shader Worker Threads: {} | Tile Worker Threads: {} | Resolution: {}x{}",
        config.gpu.shader_worker_threads, config.gpu.tile_worker_threads, width, height
    );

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
        "  [1] MSL -> SPIR-V ({ok_count}/{shader_count} valid): cold={cold_ms:.2} ms ({:.0} shaders/sec), warm cache={warm_ms:.2} ms",
        shader_count as f64 / (cold_ms / 1000.0).max(1e-6)
    );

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
        "  [2] Full Frame Tile Diff ({} tiles): {:.2} ms ({:.2} MiB raw)",
        full_tiles.len(),
        full_ms,
        full_stats.raw_frame_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "  [3] Dirty UI Update ({}/{} tiles): {:.2} ms | Bandwidth saved: {:.1}% | LZ4 wire size: {} bytes ({:.2} ms)",
        dirty_stats.dirty_tiles,
        dirty_stats.total_tiles,
        dirty_ms,
        dirty_stats.bandwidth_reduction_pct,
        wire.len(),
        enc_ms
    );

    Ok(())
}

async fn cmd_bench_apps(config: WsmConfig, dir: &std::path::Path, frames: u32) -> Result<()> {
    println!("=== Orchard (wsm-rs) Real macOS App Package & Multi-Window Benchmark ===");
    println!("  Package Dir: {}", dir.display());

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
        println!("  No .dmg, .pkg, or .app files found in {}", dir.display());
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
            if info.valid_signature { "VALID" } else { "UNVERIFIED" },
            info.details
        );
        inspected.push((p.clone(), info));
    }
    let inspect_ms = t_inspect.elapsed().as_secs_f64() * 1000.0;
    println!("  Total package inspection time: {:.2} ms\n", inspect_ms);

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

    println!("=== Subsystem Benchmark Summary ===");
    println!("  Apps Installed & Launched: {} (Safari + {} real macOS packages)", launched_targets.len(), inspected.len());
    println!("  Install Dispatch Time:     {:.2} ms", install_ms);
    println!("  Multi-App Launch Time:     {:.2} ms", launch_ms);
    println!("  Active Seamless Windows:   {}", daemon.compositor.window_count());
    let vgpu = daemon.vgpu.stats();
    println!(
        "  Metal->Vulkan vGPU:        {} cmd buffers, {} draws, shader cache hits={} misses={} (Vulkan {})",
        vgpu.command_buffers_executed,
        vgpu.draw_calls_executed,
        vgpu.shader_cache.hits,
        vgpu.shader_cache.misses,
        vgpu.vulkan.instance_api_version.as_deref().unwrap_or("N/A")
    );
    println!(
        "  Multi-Window Frame Bench:  {} frames ({}x{}) in {:.2} ms -> {:.0} aggregate FPS",
        total_frames,
        w,
        h,
        stream_secs * 1000.0,
        eff_fps
    );
    println!(
        "  Wire Bandwidth Efficiency: {:.2} MiB raw -> {:.2} MiB LZ4+dirty-tile ({:.1}x reduction)",
        total_raw_bytes as f64 / (1024.0 * 1024.0),
        total_wire_bytes as f64 / (1024.0 * 1024.0),
        compression_ratio
    );

    let _ = daemon.handle_request(DaemonRequest::StopVm { force: false }).await;
    Ok(())
}

async fn cmd_demo(config: WsmConfig, headless: bool) -> Result<()> {
    println!("=== WSM-RS End-to-End Subsystem Demo ===");
    let daemon = WsmDaemon::new(config, true, headless);

    // 1. Start simulator VM & connect guest agent
    print_response(
        daemon
            .handle_request(DaemonRequest::StartVm { gui: false })
            .await,
    );

    // 2. Discover macOS apps
    let apps_resp = daemon.handle_request(DaemonRequest::ListApps).await;
    if let DaemonResponse::Apps(ref apps) = apps_resp {
        println!("Discovered {} macOS apps:", apps.len());
        for app in apps {
            println!("  - {} ({})", app.name, app.bundle_id);
        }
    }

    // 3. Launch Safari and Xcode seamlessly
    print_response(
        daemon
            .handle_request(DaemonRequest::LaunchApp {
                target: "com.apple.Safari".into(),
                args: vec!["https://apple.com".into()],
            })
            .await,
    );
    print_response(
        daemon
            .handle_request(DaemonRequest::LaunchApp {
                target: "com.apple.dt.Xcode".into(),
                args: vec![],
            })
            .await,
    );

    // Give async frame/GPU pipeline a brief moment to settle
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // 4. Inspect active seamless windows, vGPU stats, and telemetry
    print_response(daemon.handle_request(DaemonRequest::ListWindows).await);
    print_response(daemon.handle_request(DaemonRequest::VgpuStats).await);
    print_response(daemon.handle_request(DaemonRequest::Telemetry).await);

    // 5. Execute a guest command & cleanly stop
    print_response(
        daemon
            .handle_request(DaemonRequest::ExecCommand {
                command: "sw_vers".into(),
                args: vec![],
            })
            .await,
    );
    print_response(daemon.handle_request(DaemonRequest::StopVm { force: false }).await);
    Ok(())
}

fn print_response(resp: DaemonResponse) {
    match serde_json::to_string_pretty(&resp) {
        Ok(s) => println!("{s}"),
        Err(_) => println!("{resp:?}"),
    }
}

fn create_windows_app_shortcut(app: &str, include_desktop: bool, agent_addr: &str) -> Result<()> {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("wsm.exe"));
    let exe_str = exe.display().to_string();
    let safe_name: String = app
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
        .collect();
    let label = if safe_name.is_empty() { "macOS App" } else { &safe_name };

    // Extract & save the real macOS app icon as a Windows .ico file
    let ico_path = wsm_core::default_data_dir()
        .join("icons")
        .join(format!("{}.ico", label.to_ascii_lowercase().replace(' ', "_")));
    let agent = agent_client::AgentClient::new(agent_addr);
    let has_ico = if let Some((sz, bgra)) = agent.get_app_icon_bgra(app, 64) {
        agent_client::write_bgra_as_ico(sz, &bgra, &ico_path).is_ok()
    } else {
        ico_path.is_file()
    };

    #[cfg(target_os = "windows")]
    {
        let mut targets = Vec::new();
        if let Ok(appdata) = std::env::var("APPDATA") {
            let sm = PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Orchard macOS Apps");
            let _ = std::fs::create_dir_all(&sm);
            targets.push(sm.join(format!("{label}.lnk")));
        }
        if include_desktop {
            if let Ok(profile) = std::env::var("USERPROFILE") {
                targets.push(
                    PathBuf::from(profile)
                        .join("Desktop")
                        .join(format!("{label} (macOS).lnk")),
                );
            }
        }
        let icon_line = if has_ico {
            format!(
                "$s.IconLocation = '{},0'; ",
                ico_path.display().to_string().replace('\'', "''")
            )
        } else {
            String::new()
        };
        for lnk in targets {
            let ps = format!(
                "$s = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); \
                 $s.TargetPath = '{}'; \
                 $s.Arguments = 'run \"{}\"'; \
                 $s.WindowStyle = 7; \
                 {}\
                 $s.Description = 'Launch {} seamlessly via Orchard macOS Subsystem'; \
                 $s.Save()",
                lnk.display().to_string().replace('\'', "''"),
                exe_str.replace('\'', "''"),
                app.replace('"', ""),
                icon_line,
                app.replace('\'', "''"),
            );
            let status = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &ps])
                .status()?;
            if status.success() {
                println!(
                    "Created Windows shortcut: {}{}",
                    lnk.display(),
                    if has_ico { " (with native macOS app icon)" } else { "" }
                );
            }
        }
        Ok(())
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (exe_str, label, include_desktop, has_ico, ico_path);
        println!("Use `wsm apps --sync-shortcuts` on Linux to generate XDG .desktop launchers.");
        Ok(())
    }
}

fn cmd_devices(mut config: WsmConfig, cfg_path: &PathBuf, action: DeviceCommands) -> Result<()> {
    match action {
        DeviceCommands::List => {
            println!("=== Orchard (wsm-rs) Host Device Passthrough ===");
            println!(
                "  Audio Output (Speakers):  {}",
                if config.audio.enabled && config.devices.audio_output { "ENABLED" } else { "DISABLED" }
            );
            println!(
                "  Audio Input (Microphone): {}",
                if config.audio.enabled && config.audio.enable_microphone && config.devices.audio_input {
                    "ENABLED"
                } else {
                    "DISABLED"
                }
            );
            println!(
                "  Bluetooth Passthrough:    {} ({})",
                if config.devices.bluetooth_passthrough { "ENABLED" } else { "DISABLED" },
                config.devices.bluetooth_usb.as_deref().unwrap_or("not assigned")
            );
            println!(
                "  Webcam Passthrough:       {} ({})",
                if config.devices.webcam_passthrough { "ENABLED" } else { "DISABLED" },
                config.devices.webcam_usb.as_deref().unwrap_or("not assigned")
            );
            println!(
                "  Extra USB Devices:        {}",
                if config.devices.usb_passthrough.is_empty() {
                    "none".to_string()
                } else {
                    config.devices.usb_passthrough.join(", ")
                }
            );
            println!();
            println!("Detected Host PC Hardware:");
            #[cfg(target_os = "windows")]
            {
                let ps = r#"
                    Write-Output "  [Audio Endpoints]"
                    Get-PnpDevice -Class AudioEndpoint -Status OK -ErrorAction SilentlyContinue |
                        Select-Object -First 8 |
                        ForEach-Object { Write-Output ("    - " + $_.FriendlyName) }
                    Write-Output "  [Bluetooth Adapters]"
                    Get-PnpDevice -Class Bluetooth -Status OK -ErrorAction SilentlyContinue |
                        Where-Object { $_.InstanceId -match 'USB\\VID_([0-9A-F]{4})&PID_([0-9A-F]{4})' } |
                        ForEach-Object {
                            $null = $_.InstanceId -match 'VID_([0-9A-F]{4})&PID_([0-9A-F]{4})'
                            Write-Output ("    - " + $_.FriendlyName + "  [USB " + $Matches[1].ToLower() + ":" + $Matches[2].ToLower() + "]")
                        }
                    Write-Output "  [Webcams / Cameras]"
                    Get-PnpDevice -Class Camera,Image -Status OK -ErrorAction SilentlyContinue |
                        Where-Object { $_.InstanceId -match 'USB\\VID_([0-9A-F]{4})&PID_([0-9A-F]{4})' } |
                        ForEach-Object {
                            $null = $_.InstanceId -match 'VID_([0-9A-F]{4})&PID_([0-9A-F]{4})'
                            Write-Output ("    - " + $_.FriendlyName + "  [USB " + $Matches[1].ToLower() + ":" + $Matches[2].ToLower() + "]")
                        }
                "#;
                if let Ok(out) = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", ps])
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
                    "  [USB/IP Bridge]: {}",
                    if has_usbipd {
                        "usbipd-win READY (supports USB & Bluetooth passthrough to WSL2 KVM)"
                    } else {
                        "install usbipd-win (`winget install dorssel.usbipd-win`) for USB/Bluetooth passthrough into WSL2 KVM"
                    }
                );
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
                    println!("Enabled host audio output passthrough (CoreAudio ICH9 HDA).");
                }
                "mic" | "microphone" | "input" => {
                    config.audio.enabled = true;
                    config.audio.enable_microphone = true;
                    config.devices.audio_input = true;
                    println!("Enabled host microphone / audio input passthrough (hda-duplex).");
                }
                "bluetooth" | "bt" => {
                    config.devices.bluetooth_passthrough = true;
                    if let Some(id) = usb {
                        config.devices.bluetooth_usb = Some(id);
                    }
                    println!(
                        "Enabled Bluetooth USB passthrough ({}).",
                        config.devices.bluetooth_usb.as_deref().unwrap_or("pass --usb <vid:pid> to bind adapter")
                    );
                }
                "webcam" | "camera" => {
                    config.devices.webcam_passthrough = true;
                    if let Some(id) = usb {
                        config.devices.webcam_usb = Some(id);
                    }
                    println!(
                        "Enabled Webcam USB passthrough ({}).",
                        config.devices.webcam_usb.as_deref().unwrap_or("pass --usb <vid:pid> to bind camera")
                    );
                }
                other => anyhow::bail!("unknown device kind '{other}' (use: audio, mic, bluetooth, webcam)"),
            }
            config.save(cfg_path)?;
            println!("Saved configuration to {}. Restart VM (`wsm stop && wsm start`) to apply hardware changes.", cfg_path.display());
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
                other => anyhow::bail!("unknown device kind '{other}' (use: audio, mic, bluetooth, webcam)"),
            }
            config.save(cfg_path)?;
            println!("Disabled '{kind}' passthrough in {}.", cfg_path.display());
            Ok(())
        }
        DeviceCommands::Attach { vid_pid } => {
            if !config.devices.usb_passthrough.contains(&vid_pid) {
                config.devices.usb_passthrough.push(vid_pid.clone());
                config.save(cfg_path)?;
            }
            println!("Attached host USB device {vid_pid} in {}.", cfg_path.display());
            #[cfg(target_os = "windows")]
            println!("Tip: on WSL2 KVM, also bind/attach the USB device to WSL via `usbipd attach --wsl --hardware-id {vid_pid}`.");
            Ok(())
        }
        DeviceCommands::Detach { vid_pid } => {
            config.devices.usb_passthrough.retain(|x| x != &vid_pid);
            config.save(cfg_path)?;
            println!("Detached host USB device {vid_pid} from {}.", cfg_path.display());
            Ok(())
        }
    }
}

/// Sign in to the macOS login screen from the CLI via QEMU QMP `send-key` and wait for orchard-agent.
fn cmd_login(
    config: &WsmConfig,
    password: Option<String>,
    password_stdin: bool,
    qmp_addr: &str,
    wait_secs: u64,
) -> Result<()> {
    use anyhow::Context;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    let agent = agent_client::AgentClient::new(&config.daemon.guest_agent_addr);
    if agent.ping() {
        println!("Already signed in to macOS (orchard-agent is online).");
        return Ok(());
    }

    let pw = if let Some(p) = password {
        p
    } else if password_stdin {
        let mut buf = String::new();
        std::io::stdin().read_line(&mut buf)?;
        buf.trim_end_matches(['\r', '\n']).to_string()
    } else {
        read_password_masked("macOS password: ")?
    };

    if pw.is_empty() {
        anyhow::bail!("empty password provided; aborting login");
    }

    let stream = TcpStream::connect_timeout(
        &qmp_addr
            .parse()
            .with_context(|| format!("invalid QMP address '{qmp_addr}'"))?,
        Duration::from_secs(5),
    )
    .with_context(|| {
        format!(
            "cannot connect to QEMU QMP at {qmp_addr} (is the macOS VM running? Try `wsm start`)"
        )
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;

    let mut qmp_line = String::new();
    reader.read_line(&mut qmp_line)?; // greeting

    let mut qmp_cmd = |payload: &serde_json::Value| -> Result<()> {
        let s = serde_json::to_string(payload)?;
        writer.write_all(s.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        let mut resp = String::new();
        loop {
            resp.clear();
            let n = reader.read_line(&mut resp)?;
            if n == 0 {
                anyhow::bail!("QMP connection closed unexpectedly");
            }
            // Skip asynchronous QMP event notices and wait for command return/error
            if resp.contains("\"return\"") {
                return Ok(());
            }
            if resp.contains("\"error\"") {
                anyhow::bail!("QMP error: {}", resp.trim());
            }
        }
    };

    qmp_cmd(&serde_json::json!({ "execute": "qmp_capabilities" }))?;

    let send_qcodes = |qmp: &mut dyn FnMut(&serde_json::Value) -> Result<()>,
                       keys: &[&str],
                       hold_ms: u64|
     -> Result<()> {
        let arr: Vec<serde_json::Value> = keys
            .iter()
            .map(|k| serde_json::json!({ "type": "qcode", "data": k }))
            .collect();
        qmp(&serde_json::json!({
            "execute": "send-key",
            "arguments": { "keys": arr, "hold-time": hold_ms }
        }))
    };

    println!("Sending sign-in credentials to macOS login screen...");
    // Wake screen if dimmed, then clear any stray characters in the password box (Cmd+A, Backspace)
    send_qcodes(&mut qmp_cmd, &["shift"], 25)?;
    std::thread::sleep(Duration::from_millis(180));
    send_qcodes(&mut qmp_cmd, &["meta_l", "a"], 25)?;
    std::thread::sleep(Duration::from_millis(40));
    send_qcodes(&mut qmp_cmd, &["backspace"], 25)?;
    std::thread::sleep(Duration::from_millis(120));

    for ch in pw.chars() {
        let Some((shift, qcode)) = char_to_qmp_keys(ch) else {
            anyhow::bail!("unsupported password character for QMP keyboard mapping");
        };
        if shift {
            send_qcodes(&mut qmp_cmd, &["shift", qcode], 25)?;
        } else {
            send_qcodes(&mut qmp_cmd, &[qcode], 25)?;
        }
        std::thread::sleep(Duration::from_millis(35));
    }

    send_qcodes(&mut qmp_cmd, &["ret"], 35)?;

    let start = Instant::now();
    let deadline = start + Duration::from_secs(wait_secs.max(1));
    print!("Waiting for macOS desktop unlock");
    let _ = std::io::stdout().flush();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        if agent.ping() {
            println!();
            let _ = agent.setup_host_integration();
            println!(
                "Signed in to macOS! orchard-agent is online ({:.1}s).",
                start.elapsed().as_secs_f64()
            );
            return Ok(());
        }
        print!(".");
        let _ = std::io::stdout().flush();
    }
    println!();
    anyhow::bail!(
        "Timed out after {wait_secs}s waiting for macOS sign-in. Check your password or run `wsm view` to inspect the login screen."
    )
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
    Some(match ch {
        'a' => (false, "a"), 'b' => (false, "b"), 'c' => (false, "c"), 'd' => (false, "d"),
        'e' => (false, "e"), 'f' => (false, "f"), 'g' => (false, "g"), 'h' => (false, "h"),
        'i' => (false, "i"), 'j' => (false, "j"), 'k' => (false, "k"), 'l' => (false, "l"),
        'm' => (false, "m"), 'n' => (false, "n"), 'o' => (false, "o"), 'p' => (false, "p"),
        'q' => (false, "q"), 'r' => (false, "r"), 's' => (false, "s"), 't' => (false, "t"),
        'u' => (false, "u"), 'v' => (false, "v"), 'w' => (false, "w"), 'x' => (false, "x"),
        'y' => (false, "y"), 'z' => (false, "z"),
        'A' => (true, "a"), 'B' => (true, "b"), 'C' => (true, "c"), 'D' => (true, "d"),
        'E' => (true, "e"), 'F' => (true, "f"), 'G' => (true, "g"), 'H' => (true, "h"),
        'I' => (true, "i"), 'J' => (true, "j"), 'K' => (true, "k"), 'L' => (true, "l"),
        'M' => (true, "m"), 'N' => (true, "n"), 'O' => (true, "o"), 'P' => (true, "p"),
        'Q' => (true, "q"), 'R' => (true, "r"), 'S' => (true, "s"), 'T' => (true, "t"),
        'U' => (true, "u"), 'V' => (true, "v"), 'W' => (true, "w"), 'X' => (true, "x"),
        'Y' => (true, "y"), 'Z' => (true, "z"),
        '0' => (false, "0"), '1' => (false, "1"), '2' => (false, "2"), '3' => (false, "3"),
        '4' => (false, "4"), '5' => (false, "5"), '6' => (false, "6"), '7' => (false, "7"),
        '8' => (false, "8"), '9' => (false, "9"),
        ' ' => (false, "spc"),
        '-' => (false, "minus"), '_' => (true, "minus"),
        '=' => (false, "equal"), '+' => (true, "equal"),
        '[' => (false, "bracket_left"), '{' => (true, "bracket_left"),
        ']' => (false, "bracket_right"), '}' => (true, "bracket_right"),
        '\\' => (false, "backslash"), '|' => (true, "backslash"),
        ';' => (false, "semicolon"), ':' => (true, "semicolon"),
        '\'' => (false, "apostrophe"), '"' => (true, "apostrophe"),
        '`' => (false, "grave_accent"), '~' => (true, "grave_accent"),
        ',' => (false, "comma"), '<' => (true, "comma"),
        '.' => (false, "dot"), '>' => (true, "dot"),
        '/' => (false, "slash"), '?' => (true, "slash"),
        '!' => (true, "1"), '@' => (true, "2"), '#' => (true, "3"), '$' => (true, "4"),
        '%' => (true, "5"), '^' => (true, "6"), '&' => (true, "7"), '*' => (true, "8"),
        '(' => (true, "9"), ')' => (true, "0"),
        _ => return None,
    })
}

/// Extract the TCP port when a URL targets host loopback (`127.0.0.1`, `localhost`, or `[::1]`)
/// so `orchard-agent` can mirror it on macOS loopback before Safari navigates.
fn extract_localhost_port(url: &str) -> Option<u16> {
    let trimmed = url.trim();
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (80u16, r)
    } else {
        return None;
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
    use super::{char_to_qmp_keys, extract_localhost_port};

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
