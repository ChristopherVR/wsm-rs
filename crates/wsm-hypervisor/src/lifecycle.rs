use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};
use tracing::{info, warn};
use wsm_core::gpu_fallback::{
    GpuFallbackState, GpuFloor, GraphicsChoice, GraphicsDecision, choose_graphics,
};
use wsm_core::{HostCapabilities, QmpEndpoint, WsmConfig};

use crate::qemu::{
    QemuCommandSpec, build_macos_qemu_command, build_macos_qemu_command_with_graphics,
    reims_runtime_installed,
};
use crate::qmp::{Held, QmpClient};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmState {
    Stopped,
    Starting,
    Running,
    Paused,
    Stopping,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmBackendKind {
    QemuWslKvm,
    QemuWhpx,
    QemuKvm,
    QemuTcg,
    InProcessSimulator,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmStatusReport {
    pub vm_name: String,
    pub state: VmState,
    pub backend: VmBackendKind,
    pub vcpus: u32,
    pub memory_mb: u64,
    pub uptime_secs: u64,
    pub pid: Option<u32>,
    /// Why the VM last stopped unexpectedly (QEMU crashed or exited on its own), if it did.
    #[serde(default)]
    pub last_exit: Option<String>,
    /// QEMU holds a `Running` macOS because the drive its disk image is on is full.
    #[serde(default)]
    pub disk_full: bool,
    /// KVM or WHPX could not go on with macOS, which stands still until QEMU is started again.
    #[serde(default)]
    pub hypervisor_failed: bool,
    /// The host's graphics driver was updated while macOS ran on reims-vgpu.
    #[serde(default)]
    pub gpu_driver_updated: bool,
}

/// How a stop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// macOS shut down, did not run, or its power was to be cut (`force`).
    Clean,
    /// macOS was asked to shut down and did not in time, so QEMU was closed.
    CutOff,
    /// The hypervisor had given up on macOS, so QEMU was closed without asking.
    HypervisorFailed,
}

struct InnerState {
    state: VmState,
    backend: VmBackendKind,
    started_at: Option<Instant>,
    child: Option<Child>,
    last_command: Option<QemuCommandSpec>,
    last_exit: Option<String>,
    /// WSL2 backend only: root helper inside WSL that keeps passed USB devices accessible to
    /// QEMU (see [`crate::usb::wsl_usb_access_script`]). Killed when dropped.
    usb_helper: Option<Child>,
    /// Graphics the current (or last) QEMU was started with.
    graphics: Option<GraphicsChoice>,
    /// Counts QEMU launches, so a watcher handles each launch's log once.
    launches: u64,
    /// When the running QEMU last gave memory back to the host while macOS ran.
    memory_released_at: Option<Instant>,
    /// QEMU closed the disk image cleanly, and its free space was not given back yet.
    disk_space_due: bool,
    /// What [`VmLifecycleManager::check_held`] last found.
    disk_full: bool,
    hypervisor_failed: bool,
    gpu_driver_updated: bool,
    /// Where QEMU's output goes.
    log_path: PathBuf,
    /// [`crate::oom::kills`] before QEMU started.
    oom_kills: Option<u64>,
}

impl InnerState {
    /// Notice a QEMU process that exited on its own (crash, guest shutdown, bad arguments) and
    /// move to `Stopped`/`Error` instead of reporting a VM that no longer exists as running.
    fn reap_exited_child(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        let Ok(Some(status)) = child.try_wait() else {
            return;
        };
        self.child = None;
        self.usb_helper = None;
        self.started_at = None;
        if self.state == VmState::Stopping {
            self.state = VmState::Stopped;
            return;
        }
        if status.success() {
            self.state = VmState::Stopped;
            self.disk_space_due = true;
            self.last_exit = Some("QEMU exited (guest shut down)".into());
        } else {
            self.state = VmState::Error;
            let short_of_memory = crate::oom::reason(status, self.oom_kills, crate::oom::kills());
            let why = short_of_memory
                .map(str::to_string)
                .or_else(|| qemu_last_words(&read_log_tail(&self.log_path)));
            self.last_exit = Some(match why {
                Some(words) => format!("QEMU exited unexpectedly ({status}): {words}"),
                None => format!("QEMU exited unexpectedly ({status}); see the QEMU log in the data dir"),
            });
        }
        warn!(?status, "QEMU process exited");
    }
}

/// Make `path` usable as a QEMU AF_UNIX listening socket: its directory is created private to
/// the current user, a stale socket file from a previous QEMU is removed, and the path must fit
/// `sun_path`.
/// Why `config`'s disk cannot start on `hypervisor`: a disk inside a WSL distribution
/// (`\\wsl.localhost\...` or `\\wsl$\...`) on stock WHPX QEMU, which cannot boot macOS.
fn wsl_disk_needs_wsl(config: &WsmConfig, hypervisor: wsm_core::HypervisorKind) -> Option<String> {
    if hypervisor != wsm_core::HypervisorKind::Whpx || reims_runtime_installed(config, hypervisor) {
        return None;
    }
    let disk = config.vm.disk_image.to_string_lossy().to_ascii_lowercase();
    if !(disk.starts_with(r"\\wsl.localhost\") || disk.starts_with(r"\\wsl$\")) {
        return None;
    }
    Some(format!(
        "{} is inside WSL and needs the WSL2 (KVM) backend, but WSL did not answer when wsmd \
         started, so it chose Windows QEMU (WHPX), which cannot boot macOS. Check `wsl --status`, \
         then run `wsm shutdown` and `wsm start` again.",
        config.vm.disk_image.display()
    ))
}

fn prepare_unix_socket(path: &std::path::Path) -> Result<()> {
    let len = path.as_os_str().len();
    if len > wsm_core::config::MAX_UNIX_SOCKET_PATH {
        bail!(
            "the QEMU control socket path {} is {len} characters, longer than the {} the OS allows. \
             Set a shorter path with `qmp_addr = \"unix:<path>\"` in the [daemon] section of wsm.toml.",
            path.display(),
            wsm_core::config::MAX_UNIX_SOCKET_PATH
        );
    }
    if let Some(dir) = path.parent() {
        wsm_core::create_private_dir(dir)
            .with_context(|| format!("cannot create the QEMU control socket folder {}", dir.display()))?;
    }
    let for_qemu = wsm_core::qemu_path(path);
    if cfg!(windows) && !for_qemu.as_os_str().is_ascii() {
        bail!(
            "QEMU cannot open its control socket in {}: the folder has letters outside English, and its drive \
             has no short (8.3) names for them. Set a path with only English letters with \
             `qmp_addr = \"unix:<path>\"` in the [daemon] section of wsm.toml.",
            path.display()
        );
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("cannot remove the stale QEMU control socket {}", path.display()));
        }
    }
    Ok(())
}

/// How long the steps of a stop may take.
struct StopLimits {
    /// Reaching QEMU's control socket, which another client can hold.
    reach: Duration,
    /// Between two tries to reach it.
    retry: Duration,
    /// macOS powers off after an ACPI shutdown request.
    shutdown: Duration,
    /// The part of `shutdown` macOS gets to react to the request before the shutdown keys are held.
    power_button: Duration,
    /// QEMU exits after QMP `quit`, before it is killed.
    quit: Duration,
}

const STOP_LIMITS: StopLimits = StopLimits {
    reach: Duration::from_secs(45),
    retry: Duration::from_secs(2),
    shutdown: Duration::from_secs(90),
    power_button: Duration::from_secs(10),
    quit: Duration::from_secs(30),
};

/// For the end of the user's session: Windows shows its user a screen that waits for this, and
/// systemd kills what is left after a time that is 45 s on Fedora and 90 s elsewhere.
const SESSION_END_LIMITS: StopLimits = StopLimits {
    reach: Duration::from_secs(6),
    retry: Duration::from_secs(1),
    shutdown: Duration::from_secs(30),
    power_button: Duration::from_secs(8),
    quit: Duration::from_secs(8),
};

/// How asking macOS to shut down ended.
enum Asked {
    Exited,
    TimedOut,
    HypervisorFailed,
    /// Nothing reached macOS.
    NotAsked,
}

/// The line of a QEMU that only pauses the VM when WHPX cannot go on (before reims-vgpu's QEMU of
/// December 2026, and stock QEMU).
const WHPX_FAILED: &str = "WHPX: Unexpected VP exit code";

/// Thread-safe VM lifecycle manager orchestrating QEMU (WHPX/KVM) or the in-process simulator.
pub struct VmLifecycleManager {
    config: WsmConfig,
    caps: HostCapabilities,
    inner: Arc<RwLock<InnerState>>,
    /// Serializes start/stop so two concurrent `start` calls can never spawn two QEMUs (the
    /// second `Child` would replace the first and `kill_on_drop` would kill the working VM).
    transition: tokio::sync::Mutex<()>,
    /// Host GPU check result (set by wsmd from its Vulkan probe).
    gpu_floor: RwLock<GpuFloor>,
    stop_limits: StopLimits,
}

impl VmLifecycleManager {
    pub fn new(config: WsmConfig, caps: HostCapabilities, use_simulator: bool) -> Self {
        let backend = if use_simulator {
            VmBackendKind::InProcessSimulator
        } else {
            match caps.hypervisor {
                wsm_core::HypervisorKind::WslKvm if caps.hypervisor_available => {
                    VmBackendKind::QemuWslKvm
                }
                wsm_core::HypervisorKind::Whpx if caps.hypervisor_available => {
                    VmBackendKind::QemuWhpx
                }
                wsm_core::HypervisorKind::Kvm if caps.hypervisor_available => {
                    VmBackendKind::QemuKvm
                }
                _ => VmBackendKind::QemuTcg,
            }
        };

        let log_path = config.data_dir().join("logs").join("qemu.log");
        Self {
            config,
            caps,
            inner: Arc::new(RwLock::new(InnerState {
                state: VmState::Stopped,
                backend,
                started_at: None,
                child: None,
                last_command: None,
                last_exit: None,
                usb_helper: None,
                graphics: None,
                launches: 0,
                memory_released_at: None,
                disk_space_due: false,
                disk_full: false,
                hypervisor_failed: false,
                gpu_driver_updated: false,
                log_path,
                oom_kills: None,
            })),
            transition: tokio::sync::Mutex::new(()),
            gpu_floor: RwLock::new(GpuFloor::Unknown),
            stop_limits: STOP_LIMITS,
        }
    }

    /// Where this VM's QEMU serves QMP (a private socket; see [`wsm_core::DaemonConfig::qmp_endpoint`]).
    pub fn qmp_endpoint(&self) -> QmpEndpoint {
        // Same rule as the `-qmp` argument in `build_macos_qemu_command`.
        let wsl = self.caps.hypervisor == wsm_core::HypervisorKind::WslKvm;
        self.config.daemon.qmp_endpoint(wsl)
    }

    /// Record the host GPU check, which `[gpu] backend = "auto"` uses to pick the graphics.
    pub fn set_gpu_floor(&self, floor: GpuFloor) {
        *self.gpu_floor.write() = floor;
    }

    /// The graphics the next start will use, and why.
    pub fn graphics_decision(&self) -> GraphicsDecision {
        choose_graphics(
            self.config.gpu.backend,
            reims_runtime_installed(&self.config, self.caps.hypervisor),
            &self.gpu_floor.read(),
            &GpuFallbackState::load(&self.config.gpu_state_path()),
        )
    }

    /// Graphics of the current (or last) QEMU, and the launch counter.
    pub fn launched_graphics(&self) -> (Option<GraphicsChoice>, u64) {
        let guard = self.inner.read();
        (guard.graphics, guard.launches)
    }

    /// Note that the graphics driver of this PC was updated while QEMU launch `launch` ran.
    pub fn set_gpu_driver_updated(&self, launch: u64) {
        let mut guard = self.inner.write();
        if guard.launches == launch && !guard.gpu_driver_updated {
            warn!("the graphics driver of this PC was updated while macOS ran; restart macOS");
            guard.gpu_driver_updated = true;
        }
    }

    pub fn preview_qemu_command(&self) -> QemuCommandSpec {
        build_macos_qemu_command(&self.config, self.caps.os, self.caps.hypervisor)
    }

    pub fn status(&self) -> VmStatusReport {
        let mut guard = self.inner.write();
        guard.reap_exited_child();
        let uptime_secs = guard
            .started_at
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        let pid = guard.child.as_ref().and_then(Child::id);
        let up = guard.child.is_some() && matches!(guard.state, VmState::Running | VmState::Paused);
        VmStatusReport {
            vm_name: self.config.vm.name.clone(),
            state: guard.state,
            backend: guard.backend,
            vcpus: self.config.vm.vcpus,
            memory_mb: self.config.vm.memory_mb,
            uptime_secs,
            pid,
            last_exit: guard.last_exit.clone(),
            disk_full: guard.disk_full && guard.state == VmState::Running,
            hypervisor_failed: guard.hypervisor_failed && up,
            gpu_driver_updated: guard.gpu_driver_updated && up,
        }
    }

    pub async fn start(&self) -> Result<()> {
        self.start_with_display(false).await
    }

    pub async fn start_with_display(&self, gui: bool) -> Result<()> {
        let _transition = self.transition.lock().await;
        let mut resume_paused = false;
        let backend = {
            let mut guard = self.inner.write();
            guard.reap_exited_child();
            if guard.state == VmState::Paused {
                let exited = guard
                    .child
                    .as_mut()
                    .and_then(|c| c.try_wait().ok().flatten())
                    .is_some();
                if !exited {
                    resume_paused = true;
                } else {
                    guard.child = None;
                    guard.state = VmState::Stopped;
                }
            } else if guard.state == VmState::Running {
                let exited = guard
                    .child
                    .as_mut()
                    .and_then(|c| c.try_wait().ok().flatten())
                    .is_some();
                if !exited {
                    return Ok(());
                }
                guard.child = None;
                guard.state = VmState::Stopped;
            }
            if !resume_paused {
                guard.state = VmState::Starting;
                guard.last_exit = None;
            }
            guard.backend
        };

        if resume_paused {
            return self.resume_locked().await;
        }

        if backend == VmBackendKind::InProcessSimulator {
            let mut guard = self.inner.write();
            guard.state = VmState::Running;
            guard.started_at = Some(Instant::now());
            info!(vm = %self.config.vm.name, "started in-process macOS simulator backend");
            return Ok(());
        }

        // macOS will not boot without the user's Apple SMC key; say so instead of hanging,
        // and leave the VM Stopped (not stuck in Starting).
        if let Err(e) = wsm_core::smc_key::load_apple_smc_key() {
            let mut guard = self.inner.write();
            guard.state = VmState::Stopped;
            guard.last_exit = Some(e.to_string());
            bail!("{e}");
        }
        // A disk in Orchard's WSL distribution was installed for WSL2/KVM. Stock QEMU on WHPX
        // (chosen only when WSL did not answer) stops at the Apple logo with it: refuse instead.
        if let Some(e) = wsl_disk_needs_wsl(&self.config, self.caps.hypervisor) {
            let mut guard = self.inner.write();
            guard.state = VmState::Stopped;
            guard.last_exit = Some(e.clone());
            bail!("{e}");
        }
        if let Err(e) = wsm_core::config::ensure_ovmf_vars(&self.config.vm) {
            let mut guard = self.inner.write();
            guard.state = VmState::Stopped;
            guard.last_exit = Some(format!("cannot create the UEFI variable store: {e}"));
            bail!("cannot create the UEFI variable store {}: {e}", self.config.vm.ovmf_vars.display());
        }
        // No QEMU of this VM runs here, so nothing else has the file open.
        let repaired = wsm_core::firmware_vars::repair_store(&self.config.vm.ovmf_vars).unwrap_or_else(|e| {
            warn!("could not check the UEFI variable store: {e:#}");
            None
        });
        if let Some(done) = &repaired {
            warn!("{done}");
        }
        // QMP socket: a directory only this user can open, without a stale socket file.
        if let QmpEndpoint::Unix(path) = self.qmp_endpoint()
            && let Err(e) = prepare_unix_socket(&path)
        {
            let mut guard = self.inner.write();
            guard.state = VmState::Stopped;
            guard.last_exit = Some(e.to_string());
            return Err(e);
        }
        let decision = self.graphics_decision();
        if self.config.uses_macos27()
            && (decision.choice != GraphicsChoice::Reims || backend != VmBackendKind::QemuWhpx)
        {
            let message = format!(
                "macOS 27 requires reims-vgpu on WHPX ({}). Check 'wsm doctor' and use 'wsm gpu reset' after resolving GPU faults.",
                decision.reason
            );
            let mut guard = self.inner.write();
            guard.state = VmState::Stopped;
            guard.last_exit = Some(message.clone());
            bail!("{message}");
        }
        info!(graphics = ?decision.choice, reason = %decision.reason, "guest graphics");
        let spec = build_macos_qemu_command_with_graphics(
            &self.config,
            self.caps.os,
            self.caps.hypervisor,
            gui,
            decision.choice,
        );

        let oom_kills = crate::oom::kills();
        let child = if backend == VmBackendKind::QemuWslKvm {
            // Load the KVM module when WSL's kernel has not (see `LOAD_KVM_SCRIPT`), enable kvm.ignore_msrs=1 (macOS reads MSRs KVM does not emulate) and, only if the
            // default WSL user cannot open /dev/kvm yet, grant it access. The check reads the mode
            // bits: `[ -w ]` runs as root here and is always true, which left /dev/kvm at 0660
            // (root:kvm) and QEMU failing with "Permission denied". Never kill other QEMUs: this
            // daemon only manages the VM it started.
            let _ = wsl_command()
                .args([
                    "-u",
                    "root",
                    "bash",
                    "-c",
                    &format!(
                        "{}; echo 1 > /sys/module/kvm/parameters/ignore_msrs; [ \"$(stat -c %a /dev/kvm)\" = 666 ] || chmod 666 /dev/kvm",
                        wsm_core::wsl::LOAD_KVM_SCRIPT
                    ),
                ])
                .status()
                .await;

            // QEMU runs as the normal WSL user, but /dev/bus/usb nodes are root-only and are
            // created again each time a phone re-enumerates: a root helper keeps the passed
            // devices (usbipd-win forwards them into WSL) open to QEMU while it runs.
            let usb_script = crate::usb::wsl_usb_access_script(
                &crate::usb::boot_usb_ids(&self.config.devices),
                crate::usb::AutoAttachPolicy::from_config(&self.config.devices).is_enabled(),
            );
            let usb_helper = if usb_script.is_empty() {
                None
            } else {
                wsl_command()
                    // `-e`: no outer shell, so the script's `$` and quotes reach bash intact.
                    .args(["-u", "root", "-e", "bash", "-c", &usb_script])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|e| warn!(error = %e, "could not start the WSL USB access helper"))
                    .ok()
            };
            self.inner.write().usb_helper = usb_helper;

            // Launch as normal WSL user with WSLg display env vars so `-display gtk` renders natively on Windows 11.
            // QEMU starts in the WSL home (`--cd ~`) so the relative QMP socket path lands in
            // `~/.orchard/run`, created private (0700) first.
            let mut wsl_args = vec![
                "--cd".to_string(),
                "~".to_string(),
                "-e".to_string(),
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "mkdir -p {d} && chmod 700 {d} && exec \"$@\"",
                    d = wsm_core::config::WSL_QMP_DIR
                ),
                "orchard-qemu".to_string(),
                "env".to_string(),
                "DISPLAY=:0".to_string(),
                "WAYLAND_DISPLAY=wayland-0".to_string(),
                "XDG_RUNTIME_DIR=/mnt/wslg/runtime-dir".to_string(),
                "GDK_BACKEND=x11".to_string(),
                "qemu-system-x86_64".to_string(),
            ];
            // wsmd sees the Windows relay's PID. The memory guard needs QEMU's Linux PID.
            wsl_args.extend(["-pidfile".to_string(), self.config.daemon.wsl_pid_file()]);
            wsl_args.extend(spec.args.clone());
            // Clients reach QMP through `wsl` in the same distribution (see `qmp_command`).
            if let QmpEndpoint::WslUnix(sock) = self.qmp_endpoint() {
                wsm_core::wsl::record_qmp_distro(&sock, wsm_core::wsl::distro().as_deref());
            }
            info!(gui, "spawning QEMU macOS guest via WSL2 hardware KVM (/dev/kvm + WSLg)");
            let mut wsl_cmd = wsl_command();
            wsl_cmd.args(&wsl_args).kill_on_drop(true);
            keep_signals_from(&mut wsl_cmd);
            // QEMU's errors go to logs/qemu.log, as on the native backend ("see the QEMU log").
            let log_dir = self.config.data_dir().join("logs");
            if let Ok(file) = new_qemu_log(&log_dir, repaired.as_deref())
                && let Ok(err_file) = file.try_clone()
            {
                wsl_cmd
                    .stdout(std::process::Stdio::from(file))
                    .stderr(std::process::Stdio::from(err_file));
            }
            match wsl_cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    self.inner.write().state = VmState::Error;
                    return Err(e).context("failed to spawn QEMU inside WSL2 KVM");
                }
            }
        } else {
            if !spec.binary.exists() && self.caps.qemu_path.is_none() {
                let mut guard = self.inner.write();
                guard.state = VmState::Error;
                guard.last_exit = Some("QEMU binary not found".into());
                bail!(
                    "QEMU binary '{}' not found. Install QEMU (Windows: winget install SoftwareFreedomConservancy.QEMU; Linux: your distribution's qemu-system-x86 package) and run `wsm doctor`.",
                    spec.binary.display()
                );
            }
            let binary = if spec.binary.is_file() {
                spec.binary.clone()
            } else {
                self.caps
                    .qemu_path
                    .clone()
                    .unwrap_or_else(|| spec.binary.clone())
            };
            let log_dir = self.config.data_dir().join("logs");
            let log_path = log_dir.join("qemu.log");
            // QEMU looks for its firmware and keymaps beside the path it was started by.
            let mut cmd = Command::new(wsm_core::qemu_path(&binary));
            cmd.args(&spec.args)
                .env("REIMS_VGPU_WINDOW", if gui { "1" } else { "0" })
                .env("REIMS_VGPU_LOG", "info")
                .kill_on_drop(true);
            keep_signals_from(&mut cmd);
            if let Ok(file) = new_qemu_log(&log_dir, repaired.as_deref())
                && let Ok(err_file) = file.try_clone() {
                    cmd.stdout(std::process::Stdio::from(file));
                    cmd.stderr(std::process::Stdio::from(err_file));
                }
            info!(binary = %binary.display(), gui, log = %log_path.display(), "spawning native QEMU macOS guest");
            match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    self.inner.write().state = VmState::Error;
                    let hint = blocked_program_hint(&e);
                    return Err(e)
                        .with_context(|| format!("failed to spawn QEMU binary {}{hint}", binary.display()));
                }
            }
        };

        let mut guard = self.inner.write();
        guard.child = Some(child);
        guard.last_command = Some(spec);
        guard.graphics = Some(decision.choice);
        guard.launches += 1;
        guard.oom_kills = oom_kills;
        guard.memory_released_at = None;
        guard.disk_full = false;
        guard.hypervisor_failed = false;
        guard.gpu_driver_updated = false;
        guard.started_at = Some(Instant::now());
        guard.state = VmState::Running;
        drop(guard);

        // Automatically press Enter past OpenCore's picker after 7s so users never touch a bootloader
        let qmp_endpoint = self.qmp_endpoint();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(7)).await;
            if let Ok(mut qmp) = QmpClient::connect(&qmp_endpoint).await {
                let _ = qmp.send_key("ret").await;
            }
        });

        Ok(())
    }

    /// Pause the VM's vCPUs. Fails (and leaves the state untouched) if QEMU cannot be reached,
    /// instead of reporting a pause that did not happen.
    pub async fn pause(&self) -> Result<()> {
        let _transition = self.transition.lock().await;
        let backend = {
            let mut guard = self.inner.write();
            guard.reap_exited_child();
            if guard.state != VmState::Running {
                bail!("cannot pause: VM is {:?}", guard.state);
            }
            guard.backend
        };
        if backend != VmBackendKind::InProcessSimulator {
            let mut qmp = QmpClient::connect(&self.qmp_endpoint())
                .await
                .context("QEMU control socket (QMP) is unreachable; VM not paused")?;
            qmp.pause_vm().await.context("QMP stop failed")?;
        }
        let pid = {
            let mut guard = self.inner.write();
            guard.state = VmState::Paused;
            guard.child.as_ref().and_then(Child::id)
        };
        info!(vm = %self.config.vm.name, "VM paused");
        // The WSL2 backend's child is the `wsl.exe` relay, not QEMU.
        if backend == VmBackendKind::QemuWhpx
            && self.config.vm.release_memory
            && let Some(pid) = pid
        {
            self.release_memory(pid, VmState::Paused);
        }
        Ok(())
    }

    /// Give the RAM a running macOS touched but does not use back to the host, if that is due
    /// (see [`crate::memory::release_due`]). Cheap to call often.
    pub fn release_unused_memory(&self) {
        if !self.config.vm.release_memory {
            return;
        }
        let pid = {
            let mut guard = self.inner.write();
            let pid = guard.child.as_ref().and_then(Child::id);
            let (VmState::Running, VmBackendKind::QemuWhpx, Some(pid), Some(started)) =
                (guard.state, guard.backend, pid, guard.started_at)
            else {
                return;
            };
            let Some(resident) = crate::memory::resident(pid) else {
                return;
            };
            let since_release = guard.memory_released_at.map(|t| t.elapsed());
            if !crate::memory::release_due(
                started.elapsed(),
                since_release,
                resident,
                self.config.vm.memory_mb,
            ) {
                return;
            }
            guard.memory_released_at = Some(Instant::now());
            pid
        };
        self.release_memory(pid, VmState::Running);
    }

    /// After macOS shut itself down: give the disk space it freed back to the host. Cheap to call
    /// often.
    pub async fn release_unused_disk_space(&self) {
        {
            let mut guard = self.inner.write();
            guard.reap_exited_child();
            if !guard.disk_space_due {
                return;
            }
        }
        // Holds off a start, which needs the disk image for itself.
        let _transition = self.transition.lock().await;
        if self.inner.read().state == VmState::Stopped {
            self.release_disk_space().await;
        }
    }

    /// See [`crate::qcow2`]. The caller holds `transition`, and QEMU has exited.
    async fn release_disk_space(&self) {
        let due = std::mem::take(&mut self.inner.write().disk_space_due);
        // QEMU on Linux, also inside WSL2, frees the space while macOS runs.
        if !due || self.inner.read().backend != VmBackendKind::QemuWhpx {
            return;
        }
        let disk = self.config.vm.disk_image.clone();
        match tokio::task::spawn_blocking(move || crate::qcow2::release_free_space(&disk)).await {
            Ok(Ok(0)) | Err(_) => {}
            Ok(Ok(freed)) => info!(freed_mb = freed >> 20, "gave free space of the macOS disk back to the host"),
            Ok(Err(e)) => info!(error = %e, "left the free space of the macOS disk in its image"),
        }
    }

    /// Give QEMU's RAM back to the host (see [`crate::memory`]) if the VM is still in `state`.
    /// It runs on its own: nothing waits for it, and macOS gets each page back when it touches
    /// it.
    fn release_memory(&self, pid: u32, state: VmState) {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || {
            // Paused, resumed or stopped in the meantime.
            let unchanged = {
                let guard = inner.read();
                guard.state == state && guard.child.as_ref().and_then(Child::id) == Some(pid)
            };
            if !unchanged {
                return;
            }
            match crate::memory::release(pid) {
                Ok(Some((before, after))) => {
                    info!(?state, before_mb = before, after_mb = after, "offered the VM's memory to the host");
                }
                Ok(None) => {}
                Err(e) => warn!(error = %e, "could not offer the VM's memory to the host"),
            }
        });
    }

    /// Notice when QEMU holds macOS, for [`Self::status`]. With a full drive, tell it to go on: it
    /// tries the failed write again, macOS never sees an error, and QEMU holds it again if there is
    /// still no space. Nothing else would wake macOS after the user freed some. A hypervisor that
    /// gave up is only reported: QEMU refuses to go on, or stops at the same place again.
    pub async fn check_held(&self) -> Result<()> {
        let launch = {
            let guard = self.inner.read();
            if guard.state != VmState::Running || guard.backend == VmBackendKind::InProcessSimulator {
                return Ok(());
            }
            guard.launches
        };
        let mut qmp = QmpClient::connect(&self.qmp_endpoint()).await?;
        let mut held = qmp.held().await?;
        if matches!(held, Held::DiskFull | Held::Paused) {
            // Not behind a stop or a pause that is under way.
            let Ok(_transition) = self.transition.try_lock() else {
                return Ok(());
            };
            let (whpx, known, log_path) = {
                let guard = self.inner.read();
                if guard.state != VmState::Running || guard.launches != launch {
                    return Ok(());
                }
                (guard.backend == VmBackendKind::QemuWhpx, guard.hypervisor_failed, guard.log_path.clone())
            };
            if held == Held::DiskFull {
                qmp.resume_vm().await?;
                tokio::time::sleep(Duration::from_millis(500)).await;
                held = qmp.held().await?;
            } else if known || (whpx && read_log_tail(&log_path).contains(WHPX_FAILED)) {
                held = Held::HypervisorFailed;
            }
        }
        let mut guard = self.inner.write();
        if guard.state != VmState::Running || guard.launches != launch {
            return Ok(());
        }
        let full = held == Held::DiskFull;
        if guard.disk_full != full {
            if full {
                warn!("the drive with the macOS disk image is full; QEMU holds macOS");
            } else {
                info!("the drive with the macOS disk image has space again; macOS goes on");
            }
            guard.disk_full = full;
        }
        let failed = held == Held::HypervisorFailed;
        if failed && !guard.hypervisor_failed {
            warn!("the hypervisor could not go on with macOS; it needs a new start");
        }
        guard.hypervisor_failed = failed;
        Ok(())
    }

    pub async fn resume(&self) -> Result<()> {
        let _transition = self.transition.lock().await;
        self.resume_locked().await
    }

    async fn resume_locked(&self) -> Result<()> {
        let backend = {
            let mut guard = self.inner.write();
            guard.reap_exited_child();
            match guard.state {
                VmState::Paused => {}
                VmState::Running => return Ok(()),
                other => bail!("cannot resume: VM is {other:?}"),
            }
            guard.backend
        };
        if backend != VmBackendKind::InProcessSimulator {
            let mut qmp = QmpClient::connect(&self.qmp_endpoint())
                .await
                .context("QEMU control socket (QMP) is unreachable; VM not resumed")?;
            // An older QEMU under WHPX only pauses; `check_held` noticed before it was paused again.
            let failed = match qmp.held().await? {
                Held::HypervisorFailed => true,
                Held::Paused => self.inner.read().hypervisor_failed,
                _ => false,
            };
            if failed {
                bail!(
                    "this PC's hypervisor could not go on with macOS. Run `wsm stop`, then `wsm start`. \
                     If it happens again, run `wsm diagnostics`."
                );
            }
            qmp.resume_vm().await.context("QMP cont failed")?;
        }
        self.inner.write().state = VmState::Running;
        info!(vm = %self.config.vm.name, "VM resumed");
        Ok(())
    }

    pub async fn stop(&self, force: bool) -> Result<StopOutcome> {
        self.stop_asked(force, false).await
    }

    /// [`Self::stop`] for a macOS that may already have been `asked` to shut down, by
    /// orchard-agent. A plain stop fails, and leaves macOS running, when nothing could ask it.
    pub async fn stop_asked(&self, force: bool, asked: bool) -> Result<StopOutcome> {
        self.stop_within(force, asked, &self.stop_limits).await
    }

    /// [`Self::stop_asked`] while the PC shuts down or the user signs out, which waits less long.
    /// It closes QEMU also when nothing could ask macOS: wsmd ends next, and QEMU would run on
    /// with nothing to manage it.
    pub async fn stop_for_session_end(&self, asked: bool) -> Result<StopOutcome> {
        match self.stop_within(false, asked, &SESSION_END_LIMITS).await {
            Err(e) => {
                warn!(vm = %self.config.vm.name, "closing QEMU: {e:#}");
                self.stop_within(true, false, &SESSION_END_LIMITS).await.map(|_| StopOutcome::CutOff)
            }
            stopped => stopped,
        }
    }

    /// Close QEMU, and kill it if that takes longer than `limit`. For a wsmd about to be ended.
    pub async fn cut_power_within(&self, limit: Duration) {
        // Giving up drops the QEMU process, which kills it (`kill_on_drop`).
        let _ = tokio::time::timeout(limit, self.stop_within(true, false, &SESSION_END_LIMITS)).await;
    }

    async fn stop_within(&self, force: bool, asked: bool, limits: &StopLimits) -> Result<StopOutcome> {
        let _transition = self.transition.lock().await;
        let (backend, before) = {
            let mut guard = self.inner.write();
            guard.reap_exited_child();
            if guard.state == VmState::Stopped {
                return Ok(StopOutcome::Clean);
            }
            let before = std::mem::replace(&mut guard.state, VmState::Stopping);
            (guard.backend, before)
        };
        let mut outcome = StopOutcome::Clean;

        if backend != VmBackendKind::InProcessSimulator {
            let endpoint = self.qmp_endpoint();
            let mut child = self.inner.write().child.take();
            let own_qemu = child.is_some();
            let mut exited = false;
            // Give macOS time to flush APFS and power off on its own.
            if !force {
                match self.ask_to_shut_down(&mut child, asked, limits).await {
                    Asked::Exited => exited = true,
                    Asked::TimedOut => {
                        warn!(vm = %self.config.vm.name, "macOS did not shut down in time; closing QEMU");
                        outcome = StopOutcome::CutOff;
                    }
                    Asked::HypervisorFailed => {
                        warn!(vm = %self.config.vm.name, "the hypervisor gave up on macOS; closing QEMU");
                        outcome = StopOutcome::HypervisorFailed;
                    }
                    Asked::NotAsked => {
                        let mut guard = self.inner.write();
                        guard.child = child;
                        guard.state = before;
                        bail!(
                            "QEMU's control socket did not answer, so macOS was not asked to shut down and \
                             keeps running. Shut it down from its Apple menu, or cut its power with \
                             `wsm stop --force`."
                        );
                    }
                }
            }
            // Stop the vCPUs so the guest writes nothing more, then let QEMU quit on its own: it
            // flushes and closes the qcow2 image on the way out. Killing the process instead can
            // lose qcow2 metadata written moments before, so that is the last resort.
            if !exited
                && let Ok(mut qmp) = QmpClient::connect(&endpoint).await
            {
                let _ = qmp.pause_vm().await;
                if qmp.quit().await.is_ok() {
                    exited = exits_within(&mut child, limits.quit).await;
                }
            }
            if !exited
                && let Some(mut c) = child
            {
                warn!(vm = %self.config.vm.name, "QEMU did not exit; killing it");
                let _ = c.kill().await;
            }
            self.inner.write().disk_space_due = own_qemu && exited;
            self.release_disk_space().await;
        }

        let mut guard = self.inner.write();
        guard.state = VmState::Stopped;
        guard.started_at = None;
        guard.usb_helper = None;
        info!(vm = %self.config.vm.name, "VM stopped");
        Ok(outcome)
    }

    /// Ask macOS to shut down over QMP, trying again while another client holds QEMU's control
    /// socket, and wait for `child` to exit.
    async fn ask_to_shut_down(&self, child: &mut Option<Child>, asked: bool, limits: &StopLimits) -> Asked {
        let known_failed = self.inner.read().hypervisor_failed;
        let mut waited = Duration::ZERO;
        let button = loop {
            if exits_within(child, Duration::ZERO).await {
                return Asked::Exited;
            }
            let tried = Instant::now();
            match self.press_power_button(known_failed).await {
                Ok(Some(qmp)) => break Some(qmp),
                Ok(None) => return Asked::HypervisorFailed,
                Err(e) => info!(error = %e, "could not press macOS's power button"),
            }
            // A try counts for 20 s at most: the PC can sleep in it.
            waited += tried.elapsed().min(Duration::from_secs(20));
            if waited >= limits.reach {
                break None;
            }
            if exits_within(child, limits.retry).await {
                return Asked::Exited;
            }
            waited += limits.retry;
        };
        let exited = match button {
            Some(mut qmp) => {
                exits_within(child, limits.power_button).await || {
                    let _ = qmp.hold_shutdown_keys().await;
                    exits_within(child, limits.shutdown - limits.power_button).await
                }
            }
            None if asked => exits_within(child, limits.shutdown.saturating_sub(waited)).await,
            None => return Asked::NotAsked,
        };
        if exited { Asked::Exited } else { Asked::TimedOut }
    }

    /// Press the ACPI power button. `None` when the hypervisor gave up on macOS, which then cannot
    /// react: QEMU says so, or it is still paused after [`Self::check_held`] found out
    /// (`known_failed`).
    async fn press_power_button(&self, known_failed: bool) -> Result<Option<QmpClient>> {
        let mut qmp = QmpClient::connect(&self.qmp_endpoint()).await?;
        match qmp.held().await? {
            Held::HypervisorFailed => return Ok(None),
            Held::Paused if known_failed => return Ok(None),
            _ => {}
        }
        qmp.system_powerdown().await?;
        Ok(Some(qmp))
    }
}

/// Keep QEMU running when the user's session ends, or Ctrl+C is pressed in the terminal of a
/// `wsm daemon`: it would exit at once, which cuts macOS's power, while wsmd still asks macOS to
/// shut down. QMP `quit` and `kill` end it as before.
fn keep_signals_from(cmd: &mut Command) {
    // A console of its own, without a window: closing the one it shared would end it.
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    // Blocked signals stay blocked in the program that is started, and QEMU only sets handlers.
    #[cfg(unix)]
    // SAFETY: only async-signal-safe calls between fork and exec, on a set of this stack frame.
    unsafe {
        cmd.pre_exec(|| {
            let mut set = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                libc::sigaddset(&mut set, signal);
            }
            match libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) {
                0 => Ok(()),
                e => Err(std::io::Error::from_raw_os_error(e)),
            }
        });
    }
}

/// Whether QEMU exits within `limit`. Without a process to wait for there is nothing to do.
/// Each part of the wait counts for a second at most, so a PC that sleeps in it (Windows' clock
/// goes on) does not use up the time macOS has to shut down.
async fn exits_within(child: &mut Option<Child>, limit: Duration) -> bool {
    let Some(child) = child else { return true };
    let mut left = limit;
    loop {
        let part = left.min(Duration::from_secs(1));
        if let Ok(exit) = tokio::time::timeout(part, child.wait()).await {
            return exit.is_ok();
        }
        left -= part;
        if left.is_zero() {
            return false;
        }
    }
}

/// The end of the QEMU log at `path`; empty without one.
fn read_log_tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 64 << 10;
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
        let mut bytes = Vec::new();
        file.take(TAIL).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    String::from_utf8_lossy(&read().unwrap_or_default()).into_owned()
}

/// Begins a line of Orchard's own in the QEMU log.
const ORCHARD_NOTE: &str = "orchard: ";

/// The last lines of a QEMU log that can say why QEMU ended: not reims-vgpu's notes and counts,
/// which it also writes while QEMU exits.
fn qemu_last_words(log: &str) -> Option<String> {
    const NOTES: [&str; 5] = [
        "reims-vgpu INFO ",
        "reims-vgpu: rt-diag ",
        "reims-vgpu: degradation counts:",
        "reims-vgpu: pacing",
        "reims-vgpu: guest clock ",
    ];
    const LINES: usize = 3;
    const CHARS: usize = 600;
    let mut lines: Vec<String> = log
        .lines()
        .rev()
        .filter(|l| !l.starts_with(ORCHARD_NOTE) && !NOTES.iter().any(|n| l.contains(n)))
        // The WSL backend's log can have `wsl.exe`'s own messages, in UTF-16.
        .map(|l| l.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string())
        .filter(|l| !l.is_empty())
        .take(LINES)
        .collect();
    lines.reverse();
    let words = lines.join("\n    ");
    // The cause is at the end of a long line.
    let extra = words.chars().count().saturating_sub(CHARS);
    let words = if extra == 0 { words } else { format!("...{}", words.chars().skip(extra).collect::<String>()) };
    (!words.is_empty()).then_some(words)
}

/// Create `qemu.log` in `dir` for a new run, keeping the last run's as `qemu-previous.log`: the
/// reason a VM stopped is usually wanted after it was started again.
/// It begins with `note`: a wsmd that `wsm` started has no log of its own.
fn new_qemu_log(dir: &std::path::Path, note: Option<&str>) -> std::io::Result<std::fs::File> {
    let _ = std::fs::create_dir_all(dir);
    let log = dir.join("qemu.log");
    if std::fs::metadata(&log).is_ok_and(|m| m.len() > 0) {
        let _ = std::fs::copy(&log, dir.join("qemu-previous.log"));
    }
    let mut file = std::fs::File::create(log)?;
    if let Some(note) = note {
        use std::io::Write;
        let _ = writeln!(file, "{ORCHARD_NOTE}{note}");
    }
    Ok(file)
}

/// What to do about Windows refusing to run a program, which it reports only as a number.
fn blocked_program_hint(e: &std::io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(4551) if cfg!(windows) => " (blocked by Smart App Control or an App Control policy; see Windows Security > App & browser control)",
        Some(1260) if cfg!(windows) => " (blocked by a Group Policy on this PC)",
        Some(225 | 226) if cfg!(windows) => " (blocked by antivirus; see Windows Security > Protection history)",
        _ => "",
    }
}

/// `wsl` with Orchard's WSL distribution selected when it is installed (see `wsm_core::wsl`).
fn wsl_command() -> Command {
    let mut c = Command::new("wsl");
    c.args(wsm_core::wsl::select_args());
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_core::detect_host_capabilities;

    #[test]
    fn a_wsl_disk_is_not_started_on_stock_whpx() {
        use wsm_core::HypervisorKind;
        let mut cfg = WsmConfig::default();
        cfg.vm.reims_rom = None;
        cfg.vm.disk_image = r"\\wsl.localhost\Orchard\var\lib\orchard\images\x\macos.qcow2".into();
        assert!(wsl_disk_needs_wsl(&cfg, HypervisorKind::Whpx).is_some());
        assert!(wsl_disk_needs_wsl(&cfg, HypervisorKind::WslKvm).is_none());
        cfg.vm.disk_image = r"\\wsl$\Orchard\macos.qcow2".into();
        assert!(wsl_disk_needs_wsl(&cfg, HypervisorKind::Whpx).is_some());
        cfg.vm.disk_image = r"D:\Orchard\macos.qcow2".into();
        assert!(wsl_disk_needs_wsl(&cfg, HypervisorKind::Whpx).is_none());
    }

    #[test]
    fn a_new_run_keeps_the_last_log() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("wsm-qemu-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        new_qemu_log(&dir, None).unwrap().write_all(b"first").unwrap();
        assert!(!dir.join("qemu-previous.log").exists());
        drop(new_qemu_log(&dir, None).unwrap());
        assert_eq!(std::fs::read(dir.join("qemu-previous.log")).unwrap(), b"first");
        // An empty log (QEMU never ran) does not replace a useful one.
        new_qemu_log(&dir, Some("repaired")).unwrap().write_all(b"qemu: no").unwrap();
        assert_eq!(std::fs::read(dir.join("qemu-previous.log")).unwrap(), b"first");
        let log = std::fs::read_to_string(dir.join("qemu.log")).unwrap();
        assert_eq!(log, "orchard: repaired\nqemu: no");
        assert_eq!(qemu_last_words(&log).as_deref(), Some("qemu: no"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn waiting_for_qemu_notices_exit_and_timeout() {
        let spawn = |windows: &[&str], unix: &str| {
            if cfg!(windows) {
                Command::new("cmd").arg("/C").args(windows).kill_on_drop(true).spawn().unwrap()
            } else {
                Command::new("sh").args(["-c", unix]).kill_on_drop(true).spawn().unwrap()
            }
        };
        assert!(exits_within(&mut None, Duration::ZERO).await);
        let mut quick = Some(spawn(&["exit 0"], "exit 0"));
        assert!(exits_within(&mut quick, Duration::from_secs(20)).await);
        // Longer than one part of the wait.
        let mut later = Some(spawn(&["ping -n 3 127.0.0.1 >nul"], "sleep 1.5"));
        assert!(exits_within(&mut later, Duration::from_secs(20)).await);
        let mut slow = Some(spawn(&["ping -n 30 127.0.0.1 >nul"], "sleep 30"));
        assert!(!exits_within(&mut slow, Duration::from_millis(100)).await);
        assert!(!exits_within(&mut slow, Duration::from_millis(1200)).await);
        slow.unwrap().kill().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_end_of_a_session_does_not_end_qemu_by_itself() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").kill_on_drop(true);
        keep_signals_from(&mut cmd);
        let mut child = Some(cmd.spawn().unwrap());
        let pid = child.as_ref().unwrap().id().unwrap() as i32;
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
        }
        assert!(!exits_within(&mut child, Duration::from_millis(300)).await);
        child.as_mut().unwrap().kill().await.unwrap();
    }

    fn simulator() -> Arc<VmLifecycleManager> {
        Arc::new(VmLifecycleManager::new(
            WsmConfig::default(),
            detect_host_capabilities(),
            true,
        ))
    }

    #[tokio::test]
    async fn concurrent_starts_leave_exactly_one_running_vm() {
        let vm = simulator();
        let a = tokio::spawn({
            let vm = Arc::clone(&vm);
            async move { vm.start().await }
        });
        let b = tokio::spawn({
            let vm = Arc::clone(&vm);
            async move { vm.start().await }
        });
        a.await.unwrap().unwrap();
        b.await.unwrap().unwrap();
        assert_eq!(vm.status().state, VmState::Running);
    }

    #[tokio::test]
    async fn pause_and_resume_report_real_state_transitions() {
        let vm = simulator();
        assert!(vm.pause().await.is_err(), "pausing a stopped VM must fail");
        assert!(vm.resume().await.is_err(), "resuming a stopped VM must fail");
        vm.start().await.unwrap();
        vm.resume().await.unwrap(); // already running: no-op
        vm.pause().await.unwrap();
        assert_eq!(vm.status().state, VmState::Paused);
        vm.start().await.unwrap(); // start on a paused VM resumes it
        assert_eq!(vm.status().state, VmState::Running);
        vm.stop(false).await.unwrap();
        assert_eq!(vm.status().state, VmState::Stopped);
    }

    /// A VM whose QEMU is a test program with a QMP socket of its own.
    #[cfg(unix)]
    struct FakeQemu {
        vm: VmLifecycleManager,
        /// The commands it was sent.
        sent: Arc<parking_lot::Mutex<Vec<String>>>,
        dir: PathBuf,
    }

    #[cfg(unix)]
    impl FakeQemu {
        /// It hangs up on the first `refuses` clients, answers `query-status` with what `status`
        /// makes of the commands so far, and exits on the command `exits_on`.
        fn new(
            name: &str,
            refuses: usize,
            exits_on: &'static str,
            status: impl Fn(&[String]) -> &'static str + Send + 'static,
        ) -> Self {
            use std::io::{BufRead, BufReader, Write};
            let dir = std::env::temp_dir().join(format!("wsm-qemu-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let socket = dir.join("q.sock");
            let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            let sent = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
            let log = Arc::clone(&sent);
            let exit = dir.join("exit");
            std::thread::spawn(move || {
                for client in listener.incoming().skip(refuses) {
                    let mut w = client.unwrap();
                    let mut r = BufReader::new(w.try_clone().unwrap());
                    let _ = w.write_all(b"{\"QMP\":{}}\n");
                    let mut line = String::new();
                    while r.read_line(&mut line).unwrap_or(0) > 0 {
                        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                        let command = v["execute"].as_str().unwrap().to_string();
                        line.clear();
                        log.lock().push(command.clone());
                        let status = status(&log.lock());
                        let answer = match command.as_str() {
                            "query-status" => serde_json::json!({ "status": status }),
                            "query-block" => serde_json::json!([{ "io-status": if status == "io-error" { "nospace" } else { "ok" } }]),
                            _ => serde_json::json!({}),
                        };
                        let _ = writeln!(w, "{}", serde_json::json!({ "return": answer }));
                        if command == exits_on {
                            std::fs::write(&exit, "").unwrap();
                        }
                    }
                }
            });
            let mut cfg = WsmConfig::default();
            cfg.daemon.qmp_addr = format!("unix:{}", socket.display());
            let mut vm = VmLifecycleManager::new(cfg, detect_host_capabilities(), false);
            vm.stop_limits = StopLimits {
                reach: Duration::from_millis(500),
                retry: Duration::from_millis(100),
                shutdown: Duration::from_secs(2),
                power_button: Duration::from_secs(1),
                quit: Duration::from_secs(10),
            };
            let process = Command::new("sh")
                .args(["-c", "while [ ! -e \"$0\" ]; do sleep 0.05; done"])
                .arg(dir.join("exit"))
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            {
                let mut g = vm.inner.write();
                g.backend = VmBackendKind::QemuKvm;
                g.child = Some(process);
                g.state = VmState::Running;
                g.log_path = dir.join("qemu.log");
            }
            Self { vm, sent, dir }
        }

        fn was_sent(&self, command: &str) -> bool {
            self.sent.lock().iter().any(|c| c == command)
        }
    }

    #[cfg(unix)]
    impl Drop for FakeQemu {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A QEMU whose drive is full until `goes_on` times `cont`.
    #[cfg(unix)]
    fn vm_held_by_a_full_drive(name: &str, goes_on: usize) -> FakeQemu {
        FakeQemu::new(name, 0, "quit", move |sent| {
            if sent.iter().filter(|c| *c == "cont").count() < goes_on { "io-error" } else { "running" }
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn macos_goes_on_once_a_full_drive_has_space() {
        let qemu = vm_held_by_a_full_drive("full", 2);
        let vm = &qemu.vm;
        assert!(!vm.status().disk_full);
        vm.check_held().await.unwrap();
        assert!(vm.status().disk_full);
        vm.check_held().await.unwrap();
        assert!(!vm.status().disk_full);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_paused_or_stopping_vm_is_not_told_to_go_on() {
        let qemu = vm_held_by_a_full_drive("busy", 1);
        let vm = &qemu.vm;
        {
            let _stopping = vm.transition.lock().await;
            vm.check_held().await.unwrap();
        }
        vm.inner.write().state = VmState::Paused;
        vm.check_held().await.unwrap();
        assert!(!qemu.was_sent("cont"), "{:?}", qemu.sent.lock());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_hypervisor_that_gave_up_is_reported_and_macos_not_told_to_go_on() {
        let qemu = FakeQemu::new("failed", 0, "quit", |_| "internal-error");
        let vm = &qemu.vm;
        assert!(!vm.status().hypervisor_failed);
        vm.check_held().await.unwrap();
        let st = vm.status();
        assert!(st.hypervisor_failed && !st.disk_full);
        assert_eq!(st.state, VmState::Running);
        vm.inner.write().state = VmState::Paused;
        assert!(vm.status().hypervisor_failed);
        assert!(vm.resume().await.unwrap_err().to_string().contains("wsm stop"));
        assert_eq!(vm.status().state, VmState::Paused);
        assert!(!qemu.was_sent("cont"));
        // Closed at once, without asking macOS.
        assert_eq!(vm.stop(false).await.unwrap(), StopOutcome::HypervisorFailed);
        assert!(qemu.was_sent("quit") && !qemu.was_sent("system_powerdown"));
        assert!(!vm.status().hypervisor_failed);
    }

    /// An older QEMU only pauses, as it also does when someone asks for it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_paused_whpx_vm_failed_only_if_its_log_says_so() {
        let qemu = FakeQemu::new("whpx", 0, "quit", |_| "paused");
        let vm = &qemu.vm;
        std::fs::write(qemu.dir.join("qemu.log"), "qemu: WHPX: Unexpected VP exit code 4\n").unwrap();
        vm.check_held().await.unwrap();
        assert!(!vm.status().hypervisor_failed, "not WHPX");
        vm.inner.write().backend = VmBackendKind::QemuWhpx;
        vm.check_held().await.unwrap();
        assert!(vm.status().hypervisor_failed);
        // Noted once: the line can leave the end of the log.
        std::fs::write(qemu.dir.join("qemu.log"), "").unwrap();
        vm.check_held().await.unwrap();
        assert!(vm.status().hypervisor_failed);
        vm.pause().await.unwrap();
        assert!(vm.resume().await.unwrap_err().to_string().contains("wsm stop"));
        assert!(!qemu.was_sent("cont"));
        {
            let mut g = vm.inner.write();
            g.state = VmState::Running;
            g.hypervisor_failed = false;
        }
        vm.check_held().await.unwrap();
        assert!(!vm.status().hypervisor_failed);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_says_whether_macos_shut_down() {
        let qemu = FakeQemu::new("clean", 0, "system_powerdown", |_| "running");
        assert_eq!(qemu.vm.stop(false).await.unwrap(), StopOutcome::Clean);
        assert!(!qemu.was_sent("quit"));

        // Only the keys work, as with macOS 15 and later.
        let qemu = FakeQemu::new("keys", 0, "send-key", |_| "running");
        assert_eq!(qemu.vm.stop(false).await.unwrap(), StopOutcome::Clean);

        let qemu = FakeQemu::new("ignored", 0, "quit", |_| "running");
        assert_eq!(qemu.vm.stop(false).await.unwrap(), StopOutcome::CutOff);
        assert!(qemu.was_sent("system_powerdown"));
        assert_eq!(qemu.vm.status().state, VmState::Stopped);
        assert_eq!(qemu.vm.stop(false).await.unwrap(), StopOutcome::Clean, "already stopped");

        let qemu = FakeQemu::new("session", 1, "system_powerdown", |_| "running");
        assert_eq!(qemu.vm.stop_for_session_end(false).await.unwrap(), StopOutcome::Clean);
        assert!(!qemu.was_sent("quit"));

        let qemu = FakeQemu::new("force", 0, "quit", |_| "running");
        assert_eq!(qemu.vm.stop(true).await.unwrap(), StopOutcome::Clean);
        assert!(!qemu.was_sent("system_powerdown"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_tries_again_while_the_control_socket_is_busy() {
        let qemu = FakeQemu::new("held", 2, "system_powerdown", |_| "running");
        assert_eq!(qemu.vm.stop(false).await.unwrap(), StopOutcome::Clean);
        assert!(qemu.was_sent("system_powerdown"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_that_reaches_nothing_leaves_macos_running() {
        let qemu = FakeQemu::new("gone", 0, "quit", |_| "running");
        std::fs::remove_file(qemu.dir.join("q.sock")).unwrap();
        let e = qemu.vm.stop(false).await.unwrap_err();
        assert!(e.to_string().contains("wsm stop --force"), "{e}");
        let st = qemu.vm.status();
        assert_eq!(st.state, VmState::Running);
        assert!(st.pid.is_some());

        // orchard-agent asked macOS: only wait for it.
        let exit = qemu.dir.join("exit");
        let shuts_down = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            std::fs::write(exit, "").unwrap();
        });
        assert_eq!(qemu.vm.stop_asked(false, true).await.unwrap(), StopOutcome::Clean);
        shuts_down.await.unwrap();

        let qemu = FakeQemu::new("gone-force", 0, "quit", |_| "running");
        std::fs::remove_file(qemu.dir.join("q.sock")).unwrap();
        assert_eq!(qemu.vm.stop(true).await.unwrap(), StopOutcome::Clean);
        assert_eq!(qemu.vm.status().state, VmState::Stopped);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn qemu_does_not_outlive_the_session_when_nothing_reaches_macos() {
        let runs = |pid: u32| unsafe { libc::kill(pid as i32, 0) } == 0;
        for at_once in [false, true] {
            let qemu = FakeQemu::new(if at_once { "end-now" } else { "end" }, 0, "never", |_| "running");
            std::fs::remove_file(qemu.dir.join("q.sock")).unwrap();
            let pid = qemu.vm.status().pid.unwrap();
            assert!(runs(pid));
            if at_once {
                qemu.vm.cut_power_within(Duration::from_millis(1500)).await;
            } else {
                assert_eq!(qemu.vm.stop_for_session_end(false).await.unwrap(), StopOutcome::CutOff);
            }
            // A killed process is gone once it is reaped.
            for _ in 0..50 {
                if !runs(pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(!runs(pid), "at_once: {at_once}");
        }
    }

    #[test]
    fn a_status_of_an_older_wsmd_is_read() {
        let mut v = serde_json::to_value(simulator().status()).unwrap();
        for field in ["hypervisor_failed", "gpu_driver_updated"] {
            assert_eq!(v.as_object_mut().unwrap().remove(field), Some(false.into()));
        }
        let st: VmStatusReport = serde_json::from_value(v).unwrap();
        assert!(!st.hypervisor_failed && !st.gpu_driver_updated);
    }

    #[test]
    fn last_words_are_qemus_error_not_the_notes_after_it() {
        let error = "qemu-system-x86_64: -device reims-graphics-pci: failed to find romfile";
        let notes = "2026-12-22T14:04:34Z reims-vgpu: rt-diag memory: 0 blocks\n".repeat(30);
        let end = "2026-12-22T14:04:34Z reims-vgpu: degradation counts: a 1\n";
        assert_eq!(qemu_last_words(&format!("{error}\n\n{notes}{end}")).as_deref(), Some(error));
        let fatal = "2026-12-22T14:04:35Z reims-vgpu: fatal: the GPU was lost";
        assert_eq!(
            qemu_last_words(&format!("a\nb\n{error}\n{notes}{fatal}\n{end}")),
            Some(format!("b\n    {error}\n    {fatal}"))
        );
        let clock = "2026-12-28T10:00:00Z reims-vgpu: guest clock set: asleep\n\
                     reims-vgpu: guest clock not set: macOS's clock is behind\n";
        assert_eq!(qemu_last_words(&format!("{error}\n{clock}")).as_deref(), Some(error));
        assert_eq!(qemu_last_words(&format!("{notes}{end}")), None);
        assert_eq!(qemu_last_words(""), None);
        let long = qemu_last_words(&format!("{}\u{1b}\0 cause\n", "\u{e9}".repeat(5000))).unwrap();
        assert!(long.starts_with("...\u{e9}") && long.ends_with("\u{e9} cause"), "{long}");
        assert_eq!(long.chars().count(), 603);
    }

    #[test]
    fn a_log_tail_starts_anywhere_and_takes_any_bytes() {
        let path = std::env::temp_dir().join(format!("wsm-log-tail-{}", std::process::id()));
        assert_eq!(read_log_tail(&path), "");
        let mut bytes = "\u{e9}".repeat(40_000).into_bytes();
        bytes.extend(b"\xff\xfe the end");
        std::fs::write(&path, &bytes).unwrap();
        let tail = read_log_tail(&path);
        assert!(tail.ends_with(" the end") && tail.chars().count() < 40_000);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_driver_update_belongs_to_one_launch() {
        let vm = simulator();
        vm.inner.write().launches = 2;
        vm.set_gpu_driver_updated(1);
        assert!(!vm.inner.read().gpu_driver_updated);
        vm.set_gpu_driver_updated(2);
        assert!(vm.inner.read().gpu_driver_updated);
        assert!(!vm.status().gpu_driver_updated, "nothing runs");
    }

    #[tokio::test]
    async fn crashed_qemu_is_reported_instead_of_running() {
        let vm = simulator();
        let child = if cfg!(windows) {
            Command::new("cmd").args(["/C", "exit 3"]).spawn().unwrap()
        } else {
            Command::new("sh").args(["-c", "exit 3"]).spawn().unwrap()
        };
        {
            let mut g = vm.inner.write();
            g.child = Some(child);
            g.state = VmState::Running;
            g.started_at = Some(Instant::now());
            g.log_path = std::env::temp_dir().join(format!("wsm-crash-log-{}", std::process::id()));
            std::fs::write(&g.log_path, "qemu: no such disk\nreims-vgpu: pacing 1\n").unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = vm.status();
            if st.state != VmState::Running {
                assert_eq!(st.state, VmState::Error);
                let why = st.last_exit.unwrap();
                assert!(why.contains("unexpectedly") && why.ends_with(": qemu: no such disk"), "{why}");
                let _ = std::fs::remove_file(&vm.inner.read().log_path);
                assert!(st.pid.is_none());
                break;
            }
            assert!(Instant::now() < deadline, "exit was never noticed");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
