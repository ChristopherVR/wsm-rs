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
use crate::qmp::QmpClient;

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
    /// What [`VmLifecycleManager::check_disk_full`] last found.
    disk_full: bool,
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
            self.last_exit = Some(format!(
                "QEMU exited unexpectedly ({status}); see the QEMU log in the data dir"
            ));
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

/// How long `stop` waits for macOS to power off after an ACPI shutdown request.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(90);

/// How long macOS gets to react to the ACPI request before `stop` holds the shutdown keys.
const POWER_BUTTON_TIMEOUT: Duration = Duration::from_secs(10);

/// How long `stop` waits for QEMU to exit after QMP `quit` before killing it.
const QUIT_EXIT_TIMEOUT: Duration = Duration::from_secs(30);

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
            })),
            transition: tokio::sync::Mutex::new(()),
            gpu_floor: RwLock::new(GpuFloor::Unknown),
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
            // QEMU's errors go to logs/qemu.log, as on the native backend ("see the QEMU log").
            let log_dir = self.config.data_dir().join("logs");
            if let Ok(file) = new_qemu_log(&log_dir)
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
            if let Ok(file) = new_qemu_log(&log_dir)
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
        guard.memory_released_at = None;
        guard.disk_full = false;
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

    /// Notice when QEMU holds macOS because the drive with its disk image is full, for
    /// [`Self::status`], and tell it to go on: it tries the failed write again, macOS never sees an
    /// error, and QEMU holds it again if there is still no space. Nothing else would wake macOS
    /// after the user freed some.
    pub async fn check_disk_full(&self) -> Result<()> {
        let launch = {
            let guard = self.inner.read();
            if guard.state != VmState::Running || guard.backend == VmBackendKind::InProcessSimulator {
                return Ok(());
            }
            guard.launches
        };
        let mut qmp = QmpClient::connect(&self.qmp_endpoint()).await?;
        let mut full = qmp.held_by_full_disk().await?;
        if full {
            // Not behind a stop or a pause that is under way.
            let Ok(_transition) = self.transition.try_lock() else {
                return Ok(());
            };
            let same = {
                let guard = self.inner.read();
                guard.state == VmState::Running && guard.launches == launch
            };
            if !same {
                return Ok(());
            }
            qmp.resume_vm().await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
            full = qmp.held_by_full_disk().await?;
        }
        let mut guard = self.inner.write();
        if guard.state == VmState::Running && guard.launches == launch && guard.disk_full != full {
            if full {
                warn!("the drive with the macOS disk image is full; QEMU holds macOS");
            } else {
                info!("the drive with the macOS disk image has space again; macOS goes on");
            }
            guard.disk_full = full;
        }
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
            qmp.resume_vm().await.context("QMP cont failed")?;
        }
        self.inner.write().state = VmState::Running;
        info!(vm = %self.config.vm.name, "VM resumed");
        Ok(())
    }

    pub async fn stop(&self, force: bool) -> Result<()> {
        let _transition = self.transition.lock().await;
        let backend = {
            let mut guard = self.inner.write();
            guard.reap_exited_child();
            if guard.state == VmState::Stopped {
                return Ok(());
            }
            guard.state = VmState::Stopping;
            guard.backend
        };

        if backend != VmBackendKind::InProcessSimulator {
            let endpoint = self.qmp_endpoint();
            let mut child = self.inner.write().child.take();
            let own_qemu = child.is_some();
            let mut exited = false;
            // Give macOS time to flush APFS and power off on its own.
            if !force
                && let Ok(mut qmp) = QmpClient::connect(&endpoint).await
                && qmp.system_powerdown().await.is_ok()
            {
                exited = exits_within(&mut child, POWER_BUTTON_TIMEOUT).await;
                if !exited {
                    let _ = qmp.hold_shutdown_keys().await;
                    exited = exits_within(&mut child, GRACEFUL_SHUTDOWN_TIMEOUT - POWER_BUTTON_TIMEOUT).await;
                }
                if !exited {
                    warn!(vm = %self.config.vm.name, "macOS did not shut down in time; closing QEMU");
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
                    exited = exits_within(&mut child, QUIT_EXIT_TIMEOUT).await;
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
        Ok(())
    }
}

/// Whether QEMU exits within `limit`. Without a process to wait for there is nothing to do.
async fn exits_within(child: &mut Option<tokio::process::Child>, limit: Duration) -> bool {
    match child {
        Some(c) => matches!(tokio::time::timeout(limit, c.wait()).await, Ok(Ok(_))),
        None => true,
    }
}

/// Create `qemu.log` in `dir` for a new run, keeping the last run's as `qemu-previous.log`: the
/// reason a VM stopped is usually wanted after it was started again.
fn new_qemu_log(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    let _ = std::fs::create_dir_all(dir);
    let log = dir.join("qemu.log");
    if std::fs::metadata(&log).is_ok_and(|m| m.len() > 0) {
        let _ = std::fs::copy(&log, dir.join("qemu-previous.log"));
    }
    std::fs::File::create(log)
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
        new_qemu_log(&dir).unwrap().write_all(b"first").unwrap();
        assert!(!dir.join("qemu-previous.log").exists());
        drop(new_qemu_log(&dir).unwrap());
        assert_eq!(std::fs::read(dir.join("qemu-previous.log")).unwrap(), b"first");
        // An empty log (QEMU never ran) does not replace a useful one.
        drop(new_qemu_log(&dir).unwrap());
        assert_eq!(std::fs::read(dir.join("qemu-previous.log")).unwrap(), b"first");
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
        let mut slow = Some(spawn(&["ping -n 30 127.0.0.1 >nul"], "sleep 30"));
        assert!(!exits_within(&mut slow, Duration::from_millis(100)).await);
        slow.unwrap().kill().await.unwrap();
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

    /// A QEMU whose drive is full until `goes_on` times `cont`, on a socket of its own. Returns the
    /// manager of its VM and the commands it was sent.
    #[cfg(unix)]
    fn vm_held_by_a_full_drive(name: &str, goes_on: usize) -> (VmLifecycleManager, Arc<parking_lot::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let dir = std::env::temp_dir().join(format!("wsm-full-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("q.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let sent = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let log = Arc::clone(&sent);
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let mut w = client.unwrap();
                let mut r = BufReader::new(w.try_clone().unwrap());
                w.write_all(b"{\"QMP\":{}}\n").unwrap();
                let mut line = String::new();
                while r.read_line(&mut line).unwrap_or(0) > 0 {
                    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let command = v["execute"].as_str().unwrap().to_string();
                    line.clear();
                    log.lock().push(command.clone());
                    let held = log.lock().iter().filter(|c| *c == "cont").count() < goes_on;
                    let answer = match command.as_str() {
                        "query-status" => serde_json::json!({ "status": if held { "io-error" } else { "running" } }),
                        "query-block" => serde_json::json!([{ "io-status": if held { "nospace" } else { "ok" } }]),
                        _ => serde_json::json!({}),
                    };
                    let _ = writeln!(w, "{}", serde_json::json!({ "return": answer }));
                }
            }
        });
        let mut cfg = WsmConfig::default();
        cfg.daemon.qmp_addr = format!("unix:{}", socket.display());
        let vm = VmLifecycleManager::new(cfg, detect_host_capabilities(), false);
        {
            let mut g = vm.inner.write();
            g.backend = VmBackendKind::QemuKvm;
            g.child = Some(Command::new("sleep").arg("60").kill_on_drop(true).spawn().unwrap());
            g.state = VmState::Running;
        }
        (vm, sent)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn macos_goes_on_once_a_full_drive_has_space() {
        let (vm, _) = vm_held_by_a_full_drive("full", 2);
        assert!(!vm.status().disk_full);
        vm.check_disk_full().await.unwrap();
        assert!(vm.status().disk_full);
        vm.check_disk_full().await.unwrap();
        assert!(!vm.status().disk_full);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_paused_or_stopping_vm_is_not_told_to_go_on() {
        let (vm, sent) = vm_held_by_a_full_drive("busy", 1);
        {
            let _stopping = vm.transition.lock().await;
            vm.check_disk_full().await.unwrap();
        }
        vm.inner.write().state = VmState::Paused;
        vm.check_disk_full().await.unwrap();
        assert!(!sent.lock().iter().any(|c| c == "cont"), "{:?}", sent.lock());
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
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = vm.status();
            if st.state != VmState::Running {
                assert_eq!(st.state, VmState::Error);
                assert!(st.last_exit.unwrap().contains("unexpectedly"));
                assert!(st.pid.is_none());
                break;
            }
            assert!(Instant::now() < deadline, "exit was never noticed");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
