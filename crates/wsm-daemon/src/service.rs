use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result};
use dashmap::DashMap;
use futures::{SinkExt, StreamExt};
use parking_lot::RwLock;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_util::codec::Framed;
use tracing::{debug, info, warn};
use wsm_compositor::{CompositorManager, create_platform_compositor};
use wsm_core::{HostCapabilities, HostOs, WsmConfig, WsmTelemetry, detect_host_capabilities};
use wsm_gpu::VgpuEngine;
use wsm_guest_agent::GuestAgentServer;
use wsm_hypervisor::{StopOutcome, VmLifecycleManager, VmState};
use wsm_integration::agent::AgentClient;
use wsm_integration::{AudioRingBridge, ClipboardBridge, PathTranslator};
use wsm_proto::{ControlMessage, MacAppInfo, PeerCapabilities, PeerRole, WsmCodec, WsmMessage};

use crate::control::{ControlAuth, DaemonRequest, DaemonResponse, Rejection};

/// Longest accepted control request line (an `InstallPackage` path or `ExecCommand` fits easily).
const CONTROL_MAX_LINE_BYTES: u64 = 1 << 20;

mod airdrop;
mod health;
mod usb;

pub use airdrop::airdrop_inbox;

/// Why macOS stands still although it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandsStill {
    /// The drive its disk image is on has no space.
    DiskFull,
    /// The hypervisor could not go on with it.
    HypervisorFailed,
}

/// What the program that runs a [`WsmDaemon`] tells the user of this PC.
pub struct UserNotices {
    /// Windows shows this at sign-out and shutdown while macOS shuts down.
    pub ending: String,
    /// Called once each time macOS comes to stand still. Its windows do not say so.
    pub stands_still: Box<dyn Fn(StandsStill) + Send + Sync>,
}

/// The answer to a stop: `done` when nothing was lost, and why macOS was cut off otherwise. An older
/// `wsm`, which does not read [`DaemonResponse::CutOff`], gets that as an `Ok`.
fn stop_response(outcome: StopOutcome, done: &str, reads_cut_off: bool) -> DaemonResponse {
    let message = match outcome {
        StopOutcome::Clean => return DaemonResponse::Ok { message: done.into() },
        StopOutcome::CutOff => {
            "macOS did not shut down within 90 seconds, so QEMU was closed. Unsaved work may be lost. An unsaved \
             document, a locked screen, Setup Assistant, the macOS installer or Recovery can hold a shutdown up."
        }
        StopOutcome::HypervisorFailed => {
            "This PC's hypervisor could not go on with macOS, so QEMU was closed without a shutdown. Unsaved work \
             is lost."
        }
    };
    let message = message.into();
    if reads_cut_off { DaemonResponse::CutOff { message } } else { DaemonResponse::Ok { message } }
}

/// Main multi-threaded WSM-RS Host Daemon coordinating all subsystems.
pub struct WsmDaemon {
    pub config: WsmConfig,
    pub caps: HostCapabilities,
    pub telemetry: Arc<WsmTelemetry>,
    pub vm: Arc<VmLifecycleManager>,
    pub vgpu: Arc<VgpuEngine>,
    pub compositor: Arc<CompositorManager>,
    pub clipboard: Arc<ClipboardBridge>,
    pub audio: Arc<AudioRingBridge>,
    pub path_translator: PathTranslator,
    simulator_mode: bool,
    guest_tx: RwLock<Option<mpsc::UnboundedSender<WsmMessage>>>,
    cached_apps: RwLock<Vec<MacAppInfo>>,
    next_req_id: AtomicU64,
    pending_control: DashMap<u64, oneshot::Sender<ControlMessage>>,
    pending_apps: RwLock<Option<oneshot::Sender<Vec<MacAppInfo>>>>,
    last_activity_epoch_secs: AtomicU64,
    last_viewer_heartbeat_epoch_secs: AtomicU64,
    /// JSON-line client for the real `orchard-agent` (unused in simulator mode, which speaks
    /// the in-process WSM1 protocol instead).
    agent: AgentClient,
    /// The shared secret `agent` authenticates with; the host bridge serves the same one.
    /// Created on first run before `agent` is built, so there is exactly one token source.
    agent_token: Option<String>,
    /// Host ports currently forwarded to guest listeners (localhost forwarding).
    forwarded_ports: parking_lot::Mutex<LocalhostForwards>,
    sign_in_bridge: AtomicBool,
    /// Host drives are mounted in the current macOS session (automount).
    host_mounted: std::sync::atomic::AtomicBool,
    /// Consecutive automount checks the agent did not answer.
    automount_misses: AtomicU64,
    /// Attempts left to link the host's Desktop, Documents and Downloads into macOS.
    link_tries: AtomicU64,
    /// What the guest-settings task last applied in macOS.
    guest_settings: parking_lot::Mutex<GuestSettingsState>,
    /// USB passthrough: iPhone / iPad auto-attach, live attach and detach, usbipd-win.
    usb: usb::UsbState,
    /// What the AirDrop receiver is doing, for `wsm airdrop status`.
    airdrop_status: parking_lot::Mutex<String>,
    /// Orchard Audio: host microphone and speakers for macOS (set once the bridge starts).
    host_audio: std::sync::OnceLock<Arc<crate::audio_bridge::AudioShared>>,
    /// The host-desktop server while `wsm host-desktop` has it on.
    /// How the program around this daemon tells the user something.
    notices: std::sync::OnceLock<UserNotices>,
    host_desktop: parking_lot::Mutex<Option<crate::host_desktop::HostDesktop>>,
}

/// Guest profile and time zone already applied, per agent session.
#[derive(Debug, Default)]
struct GuestSettingsState {
    /// Agent session the profile was applied in: the agent's start time, or 0 for agents
    /// that do not report one (then once per VM run).
    session: Option<u64>,
    /// Host time zone last handed to macOS (applied or not), so it is retried only when
    /// the host zone or the agent session changes.
    zone: Option<String>,
    /// Agent session the automatic login was checked in. Once each: a saved password that
    /// macOS refuses must not be tried again and again.
    auto_login: Option<u64>,
}

impl GuestSettingsState {
    /// Whether to check the automatic login now.
    fn auto_login_due(&mut self, session: u64) -> bool {
        self.auto_login.replace(session) != Some(session)
    }

    /// Note the agent session seen now; a new session (macOS or the agent restarted) means
    /// everything is applied again. Returns whether the profile should be applied.
    fn observe_session(&mut self, session: u64) -> bool {
        if self.session != Some(session) {
            self.session = None;
            self.zone = None;
            return true;
        }
        false
    }

    /// Whether the host zone `zone` still has to be handed to macOS.
    fn zone_pending(&self, zone: &str) -> bool {
        self.zone.as_deref() != Some(zone)
    }
}

/// Ports the subsystem itself uses on host loopback; never forward guest listeners onto them.
/// Host ports Orchard itself uses for any instance (control, agent, QMP, bridge blocks,
/// VNC displays, WebDriver): never forward a macOS listener onto one of them.
fn is_reserved_host_port(port: u16) -> bool {
    matches!(port, 4444 | 5900..=5999 | 44441..=44539 | 47900..=48899)
}

fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// Whether nothing on the host listens on `port`, so a forward can take it (shared with the
// port preflight in `wsm`).
use wsm_core::ports::host_port_free;

/// Localhost forwards installed in one QEMU process. Forwards live inside QEMU's user-mode
/// network stack, so a new QEMU (restart, crash) starts with none, whatever this set says.
#[derive(Debug, Default)]
struct LocalhostForwards {
    /// PID of the QEMU the forwards were added to.
    qemu_pid: Option<u32>,
    ports: std::collections::BTreeSet<u16>,
}

impl LocalhostForwards {
    /// Track the VM's current state and QEMU process: forget every forward once QEMU is gone
    /// (stopped, crashed, starting over) or has been replaced by a different process, so the
    /// next sync adds them to the new QEMU. Returns whether forwards should be synced now.
    fn observe(&mut self, state: VmState, qemu_pid: Option<u32>) -> bool {
        let alive = matches!(state, VmState::Running | VmState::Paused);
        if !alive || self.qemu_pid != qemu_pid {
            self.ports.clear();
            self.qemu_pid = if alive { qemu_pid } else { None };
        }
        state == VmState::Running
    }
}

impl WsmDaemon {
    pub fn new(config: WsmConfig, simulator_mode: bool, headless_compositor: bool) -> Arc<Self> {
        let caps = detect_host_capabilities();
        let telemetry = Arc::new(WsmTelemetry::new());
        let vm = Arc::new(VmLifecycleManager::new(
            config.clone(),
            caps.clone(),
            simulator_mode,
        ));
        let vgpu = Arc::new(VgpuEngine::new(&config.gpu));
        // `[gpu] backend = "auto"` starts on basic graphics when no GPU meets reims-vgpu's floor.
        vm.set_gpu_floor(vgpu.vulkan().floor());
        if let Some(problem) = &vgpu.vulkan().problem {
            info!(%problem, "host GPU check");
        }
        let backend = create_platform_compositor(headless_compositor);
        let compositor = Arc::new(CompositorManager::new(
            backend,
            Arc::clone(&telemetry),
            config.gpu.tile_size,
        ));
        let path_translator = PathTranslator::new(caps.os, config.shared_folders.clone());
        let clipboard = Arc::new(ClipboardBridge::new(path_translator.clone()));
        // Create the agent token (first run) before building the client, so wsmd's own agent
        // calls authenticate with the same token the host bridge and `wsm agent install` use.
        let agent_token = if simulator_mode {
            None
        } else {
            match wsm_integration::agent::load_or_create_agent_token() {
                Ok(t) => Some(t),
                Err(e) => {
                    warn!(error = %e, "no agent token; orchard-agent calls are unauthenticated");
                    None
                }
            }
        };
        let agent =
            AgentClient::with_token(config.daemon.guest_agent_addr.clone(), agent_token.clone());
        let audio = Arc::new(AudioRingBridge::new(
            config.audio.sample_rate,
            config.audio.channels,
            config.audio.target_latency_ms,
        ));

        Arc::new(Self {
            config,
            caps,
            telemetry,
            vm,
            vgpu,
            compositor,
            clipboard,
            audio,
            path_translator,
            simulator_mode,
            guest_tx: RwLock::new(None),
            cached_apps: RwLock::new(Vec::new()),
            next_req_id: AtomicU64::new(1),
            pending_control: DashMap::new(),
            pending_apps: RwLock::new(None),
            last_activity_epoch_secs: AtomicU64::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
            ),
            last_viewer_heartbeat_epoch_secs: AtomicU64::new(0),
            agent,
            agent_token,
            forwarded_ports: parking_lot::Mutex::new(LocalhostForwards::default()),
            sign_in_bridge: AtomicBool::new(false),
            host_mounted: std::sync::atomic::AtomicBool::new(false),
            automount_misses: AtomicU64::new(0),
            link_tries: AtomicU64::new(0),
            guest_settings: parking_lot::Mutex::new(GuestSettingsState::default()),
            usb: usb::UsbState::default(),
            airdrop_status: parking_lot::Mutex::new("starting".into()),
            host_audio: std::sync::OnceLock::new(),
            host_desktop: parking_lot::Mutex::new(None),
            notices: std::sync::OnceLock::new(),
        })
    }

    /// Say things to the user through `notices` (`wsm` has them in the user's language).
    pub fn set_notices(&self, notices: UserNotices) {
        let _ = self.notices.set(notices);
    }

    /// Shut macOS down, as the session or this daemon ends. QEMU never outlives this unless macOS
    /// is shutting down: nothing would manage it.
    async fn end_session(&self, at_once: bool) {
        let state = self.vm.status().state;
        if self.simulator_mode || !matches!(state, VmState::Starting | VmState::Running | VmState::Paused | VmState::Stopping) {
            return;
        }
        info!("the session ends; shutting macOS down first");
        // An orchard-agent that hangs must not use up the time; the power button is next.
        let limit = std::time::Duration::from_secs(if at_once { 3 } else { 5 });
        let asked = tokio::time::timeout(limit, self.ask_guest_to_shut_down()).await.unwrap_or(false);
        if at_once && !asked {
            warn!("no time to shut macOS down; closing QEMU");
            self.vm.cut_power_within(std::time::Duration::from_millis(1500)).await;
            return;
        }
        // With `at_once`, Windows ends wsmd during this. macOS goes on, and QEMU exits with it.
        match self.vm.stop_for_session_end(asked).await {
            Ok(outcome) => info!(?outcome, "macOS is down"),
            Err(e) => warn!("macOS could not be shut down: {e:#}"),
        }
    }

    /// Stop the VM. A plain stop first asks macOS to shut itself down through orchard-agent:
    /// a signed-in macOS ignores the ACPI power button QEMU sends (a live macOS 15.8 sat at its
    /// desktop for the whole 90 s and QEMU was then killed, which risks the writeback-cached
    /// disk). It uses passwordless sudo, which `wsm install-os` sets up for `orchard`; without
    /// it the power button is all that is left. A paused macOS is woken first, because it
    /// cannot react to either.
    async fn stop_vm(&self, force: bool) -> Result<StopOutcome> {
        let asked = !force && !self.simulator_mode && self.ask_guest_to_shut_down().await;
        self.vm.stop_asked(force, asked).await
    }

    /// Wake macOS if it is paused, and ask it to shut down through orchard-agent. Whether it was asked.
    async fn ask_guest_to_shut_down(&self) -> bool {
        if self.vm.status().state == VmState::Paused
            && let Err(e) = self.vm.resume().await
        {
            warn!("could not wake macOS to shut it down: {e:#}");
        }
        let st = self.vm.status();
        st.state == VmState::Running && !st.hypervisor_failed && self.request_guest_shutdown().await
    }

    async fn request_guest_shutdown(&self) -> bool {
        let asked = self
            .agent_call(|a| {
                a.exec_shell(
                    "sudo -n /sbin/shutdown -h +0 >/dev/null 2>&1 && echo asked",
                    std::time::Duration::from_secs(10),
                )
            })
            .await;
        if matches!(&asked, Ok(r) if r.stdout.contains("asked")) {
            info!("asked macOS to shut down");
            return true;
        }
        false
    }

    /// Run a blocking `orchard-agent` call off the async runtime.
    async fn agent_call<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&AgentClient) -> Result<T> + Send + 'static,
    {
        let agent = self.agent.clone();
        tokio::task::spawn_blocking(move || f(&agent))
            .await
            .context("agent task panicked")?
    }

    /// Connect the in-process simulator guest (WSM1 protocol). Real VMs are reached through
    /// `orchard-agent`'s JSON protocol on demand, so there is nothing to connect for them.
    pub async fn connect_guest(self: &Arc<Self>) -> Result<()> {
        if !self.simulator_mode {
            return Ok(());
        }
        let (host_end, guest_end) = tokio::io::duplex(4 * 1024 * 1024);
        let agent = Arc::new(GuestAgentServer::new(
            true,
            self.config.gpu.tile_worker_threads,
        ));
        tokio::spawn(async move {
            let _ = agent.serve_stream(guest_end).await;
        });
        self.attach_guest_stream(host_end);

        // Send Hello handshake
        let role = match self.caps.os {
            HostOs::Windows => PeerRole::HostWindows,
            _ => PeerRole::HostLinux,
        };
        self.send_to_guest(WsmMessage::Control(ControlMessage::Hello {
            protocol_version: wsm_proto::PROTOCOL_VERSION,
            role,
            os_version: self.caps.os_version.clone(),
            arch: self.caps.arch.clone(),
            cpu_cores: self.caps.logical_cpus as u32,
            memory_mb: self.caps.total_memory_mb,
            capabilities: PeerCapabilities {
                metal_to_vulkan: true,
                dirty_tile_compression: true,
                shared_memory_surfaces: true,
                virtio_fs: true,
                bidirectional_clipboard: true,
                low_latency_audio: true,
                high_dpi: true,
            },
        }))?;
        Ok(())
    }

    fn attach_guest_stream<S>(self: &Arc<Self>, stream: S)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<WsmMessage>();
        *self.guest_tx.write() = Some(tx);

        let daemon = Arc::clone(self);
        tokio::spawn(async move {
            let framed = Framed::new(stream, WsmCodec);
            let (mut sink, mut source) = framed.split();

            let writer_task = tokio::spawn(async move {
                while let Some(msg) = rx.recv().await {
                    if sink.send((1, msg)).await.is_err() {
                        break;
                    }
                }
            });

            while let Some(frame) = source.next().await {
                match frame {
                    Ok((hdr, msg)) => {
                        daemon
                            .telemetry
                            .bytes_transferred
                            .fetch_add(hdr.payload_len as u64, Ordering::Relaxed);
                        daemon.dispatch_guest_message(msg);
                    }
                    Err(e) => {
                        warn!(error = %e, "guest stream decode error");
                        break;
                    }
                }
            }
            writer_task.abort();
            *daemon.guest_tx.write() = None;
        });
    }

    pub fn send_to_guest(&self, msg: WsmMessage) -> Result<()> {
        let guard = self.guest_tx.read();
        let tx = guard
            .as_ref()
            .context("guest agent is not connected (start VM first)")?;
        tx.send(msg)
            .map_err(|_| anyhow::anyhow!("guest agent channel closed"))
    }

    fn dispatch_guest_message(&self, msg: WsmMessage) {
        match msg {
            WsmMessage::Compositor(cmsg) => {
                self.compositor.handle_message(cmsg);
            }
            WsmMessage::Gpu(gmsg) => {
                self.telemetry
                    .gpu_commands_submitted
                    .fetch_add(1, Ordering::Relaxed);
                if let Some(reply) = self.vgpu.handle_message(gmsg) {
                    if let WsmMessage::Gpu(wsm_proto::GpuMessage::ShaderModuleReady {
                        cache_hit,
                        ..
                    }) = &WsmMessage::Gpu(reply.clone())
                    {
                        if *cache_hit {
                            self.telemetry
                                .shader_cache_hits
                                .fetch_add(1, Ordering::Relaxed);
                        } else {
                            self.telemetry
                                .shader_cache_misses
                                .fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    let _ = self.send_to_guest(WsmMessage::Gpu(reply));
                }
            }
            WsmMessage::Clipboard(cb) => {
                if self.clipboard.accept_guest_to_host(cb).is_some() {
                    self.telemetry
                        .clipboard_syncs
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
            WsmMessage::Audio(wsm_proto::AudioMessage::PcmFrame { pcm_bytes, .. }) => {
                self.audio.push_pcm(&pcm_bytes);
                self.telemetry
                    .audio_frames_played
                    .fetch_add(1, Ordering::Relaxed);
            }
            WsmMessage::Audio(_) => {}
            WsmMessage::Control(ctrl) => match ctrl {
                ControlMessage::ListAppsResponse { apps } => {
                    *self.cached_apps.write() = apps.clone();
                    if let Some(tx) = self.pending_apps.write().take() {
                        let _ = tx.send(apps);
                    }
                }
                ControlMessage::LaunchAppResult { request_id, .. }
                | ControlMessage::InstallPackageResult { request_id, .. }
                | ControlMessage::ExecCommandResult { request_id, .. } => {
                    if let Some((_, tx)) = self.pending_control.remove(&request_id) {
                        let _ = tx.send(ctrl);
                    }
                }
                other => {
                    debug!(?other, "handled control message from guest");
                }
            },
            _ => {}
        }
    }

    /// Handle a control-plane request from `wsm` CLI or internal callers.
    pub async fn handle_request(self: &Arc<Self>, req: DaemonRequest) -> DaemonResponse {
        let now_secs = epoch_secs();
        if !matches!(
            req,
            DaemonRequest::Status
                | DaemonRequest::Telemetry
                | DaemonRequest::VgpuStats
                | DaemonRequest::UsbList
        ) {
            self.last_activity_epoch_secs
                .store(now_secs, Ordering::Relaxed);
        }
        match req {
            DaemonRequest::Status => DaemonResponse::Status(self.vm.status()),
            DaemonRequest::SignInBrowser { copied_port } => {
                let ready = match copied_port {
                    None => self.supports_sign_in(),
                    Some(port) => self.prepare_sign_in(port, true).await,
                };
                DaemonResponse::SignInBrowser { ready }
            }
            DaemonRequest::StartVm { gui } => match self.vm.start_with_display(gui).await {
                Ok(()) => {
                    if self.guest_tx.read().is_none() {
                        let _ = self.connect_guest().await;
                    }
                    DaemonResponse::Ok {
                        message: format!(
                            "VM started (backend={:?}, gui={gui})",
                            self.vm.status().backend
                        ),
                    }
                }
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::HostDesktop { enable, all_displays } => self.host_desktop_request(enable, all_displays),
            DaemonRequest::StopVm { force, reads_cut_off } => match self.stop_vm(force).await {
                Ok(outcome) => stop_response(outcome, "VM stopped", reads_cut_off),
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::Shutdown => match self.stop_vm(false).await {
                Ok(outcome) => {
                    // Exit after the reply has been written.
                    tokio::spawn(async {
                        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                        info!("wsmd shutting down on request");
                        std::process::exit(0);
                    });
                    // An older `wsm` takes any answer but an error.
                    stop_response(outcome, "VM stopped; wsmd exiting", true)
                }
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::PauseVm => match self.vm.pause().await {
                Ok(()) => DaemonResponse::Ok {
                    message: "VM paused".into(),
                },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::ResumeVm => match self.vm.resume().await {
                Ok(()) => DaemonResponse::Ok {
                    message: "VM resumed".into(),
                },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            DaemonRequest::ListApps if !self.simulator_mode => {
                match self.agent_call(|a| a.list_installed_apps()).await {
                    Ok(apps) => DaemonResponse::Apps(
                        apps.into_iter()
                            .map(|a| MacAppInfo {
                                executable: Some(a.name.clone()),
                                name: a.name,
                                display_name: Some(a.display_name),
                                bundle_id: a.bundle_id,
                                version: a.version,
                                bundle_path: a.path,
                                icon_png: None,
                                document_extensions: vec![],
                                is_background_only: false,
                            })
                            .collect(),
                    ),
                    Err(e) => DaemonResponse::Error {
                        message: format!("could not list macOS apps: {e}"),
                    },
                }
            }
            DaemonRequest::ListApps => {
                if self.guest_tx.read().is_some() {
                    let (tx, rx) = oneshot::channel();
                    *self.pending_apps.write() = Some(tx);
                    if self
                        .send_to_guest(WsmMessage::Control(ControlMessage::ListAppsRequest))
                        .is_ok()
                        && let Ok(Ok(apps)) =
                            tokio::time::timeout(std::time::Duration::from_secs(3), rx).await
                        {
                            return DaemonResponse::Apps(apps);
                        }
                }
                DaemonResponse::Apps(self.cached_apps.read().clone())
            }
            DaemonRequest::ListWindows => DaemonResponse::Windows(self.compositor.list_windows()),
            DaemonRequest::LaunchApp { target, args } if !self.simulator_mode => {
                if let Err(message) = self.ensure_running_for_guest_work().await {
                    return DaemonResponse::Error { message };
                }
                let url = args.first().cloned();
                let t = target.clone();
                match self
                    .agent_call(move |a| a.launch_app(&t, url.as_deref()))
                    .await
                {
                    Ok(_) => DaemonResponse::Launched {
                        pid: None,
                        message: format!("Launched '{target}'"),
                    },
                    Err(e) => DaemonResponse::Error {
                        message: format!("could not launch '{target}': {e}"),
                    },
                }
            }
            DaemonRequest::InstallPackage { .. } if !self.simulator_mode => DaemonResponse::Error {
                message: "package installs run from the CLI: use `wsm install <file>`".into(),
            },
            DaemonRequest::ExecCommand { command, args } if !self.simulator_mode => {
                if let Err(message) = self.ensure_running_for_guest_work().await {
                    return DaemonResponse::Error { message };
                }
                match self
                    .agent_call(move |a| a.exec_command(&command, &args))
                    .await
                {
                    Ok((exit_code, stdout, stderr)) => DaemonResponse::ExecOutput {
                        exit_code,
                        stdout,
                        stderr,
                    },
                    Err(e) => DaemonResponse::Error {
                        message: format!("could not run the command in macOS: {e}"),
                    },
                }
            }
            DaemonRequest::LaunchApp { target, args } => {
                // Auto-wake if paused, or give a clear setup hint if VM disk is not provisioned yet
                match self.vm.status().state {
                    VmState::Paused => {
                        let _ = self.vm.resume().await;
                    }
                    VmState::Stopped if !self.simulator_mode => {
                        if !self.config.vm.disk_image.exists() {
                            return DaemonResponse::Error {
                                message: format!(
                                    "macOS disk image not found at '{}'. Run `wsm install-os` first (or `wsm daemon --simulator` for UI preview).",
                                    self.config.vm.disk_image.display()
                                ),
                            };
                        }
                        if let Err(e) = self.vm.start().await {
                            return DaemonResponse::Error {
                                message: format!("failed to auto-start macOS VM: {e}"),
                            };
                        }
                    }
                    _ => {}
                }
                let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = oneshot::channel();
                self.pending_control.insert(req_id, tx);
                if let Err(e) = self.send_to_guest(WsmMessage::Control(ControlMessage::LaunchApp {
                    request_id: req_id,
                    target: target.clone(),
                    args,
                    env: vec![],
                    working_dir: None,
                })) {
                    self.pending_control.remove(&req_id);
                    return DaemonResponse::Error {
                        message: e.to_string(),
                    };
                }
                match tokio::time::timeout(std::time::Duration::from_secs(5), rx).await {
                    Ok(Ok(ControlMessage::LaunchAppResult {
                        success: true, pid, ..
                    })) => DaemonResponse::Launched {
                        pid,
                        message: format!("Launched '{target}' seamlessly"),
                    },
                    Ok(Ok(ControlMessage::LaunchAppResult { error, .. })) => {
                        DaemonResponse::Error {
                            message: error.unwrap_or_else(|| "launch failed".into()),
                        }
                    }
                    _ => DaemonResponse::Error {
                        message: "timed out waiting for guest app launch".into(),
                    },
                }
            }
            DaemonRequest::InstallPackage { host_path } => {
                let guest_path = self.path_translator.host_to_guest(&host_path);
                let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = oneshot::channel();
                self.pending_control.insert(req_id, tx);
                if let Err(e) =
                    self.send_to_guest(WsmMessage::Control(ControlMessage::InstallPackage {
                        request_id: req_id,
                        guest_path,
                        silent: false,
                    }))
                {
                    self.pending_control.remove(&req_id);
                    return DaemonResponse::Error {
                        message: e.to_string(),
                    };
                }
                match tokio::time::timeout(std::time::Duration::from_secs(10), rx).await {
                    Ok(Ok(ControlMessage::InstallPackageResult { success, log, .. })) => {
                        if success {
                            DaemonResponse::Ok { message: log }
                        } else {
                            DaemonResponse::Error { message: log }
                        }
                    }
                    _ => DaemonResponse::Error {
                        message: "timed out waiting for package installation".into(),
                    },
                }
            }
            DaemonRequest::ExecCommand { command, args } => {
                let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = oneshot::channel();
                self.pending_control.insert(req_id, tx);
                if let Err(e) =
                    self.send_to_guest(WsmMessage::Control(ControlMessage::ExecCommand {
                        request_id: req_id,
                        command,
                        args,
                        cwd: None,
                    }))
                {
                    self.pending_control.remove(&req_id);
                    return DaemonResponse::Error {
                        message: e.to_string(),
                    };
                }
                match tokio::time::timeout(std::time::Duration::from_secs(10), rx).await {
                    Ok(Ok(ControlMessage::ExecCommandResult {
                        exit_code,
                        stdout,
                        stderr,
                        ..
                    })) => DaemonResponse::ExecOutput {
                        exit_code,
                        stdout: String::from_utf8_lossy(&stdout).into_owned(),
                        stderr: String::from_utf8_lossy(&stderr).into_owned(),
                    },
                    _ => DaemonResponse::Error {
                        message: "timed out waiting for guest command".into(),
                    },
                }
            }
            DaemonRequest::Telemetry => DaemonResponse::Telemetry(self.telemetry.snapshot()),
            DaemonRequest::VgpuStats => DaemonResponse::Vgpu(self.vgpu.stats()),
            DaemonRequest::Heartbeat => {
                self.last_viewer_heartbeat_epoch_secs
                    .store(now_secs, Ordering::Relaxed);
                DaemonResponse::Ok {
                    message: "alive".into(),
                }
            }
            DaemonRequest::UsbList => self.usb_list().await,
            DaemonRequest::UsbAttach { id } => self.usb_attach(&id).await,
            DaemonRequest::UsbDetach { id } => self.usb_detach(&id).await,
            DaemonRequest::AirDropStatus => DaemonResponse::Ok {
                message: self.airdrop_status_text(),
            },
            DaemonRequest::AirDropDevices { seconds } => {
                if !self.config.airdrop.enabled {
                    return DaemonResponse::Error { message: self.airdrop_status_text() };
                }
                match crate::airdrop::browse(&self.config.airdrop, seconds.clamp(2, 60)).await {
                    Ok(list) if list.is_empty() => DaemonResponse::Ok {
                        message: "No AirDrop devices in range. Set the iPhone or iPad to receive from \"Everyone for 10 minutes\" and keep it unlocked.".into(),
                    },
                    Ok(list) => DaemonResponse::Ok {
                        message: list
                            .iter()
                            .map(|d| format!("{}  ({})", d.name, d.id))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    },
                    Err(e) => DaemonResponse::Error { message: format!("{e:#}") },
                }
            }
            DaemonRequest::AirDropSend { paths, to } => {
                if !self.config.airdrop.enabled {
                    return DaemonResponse::Error { message: self.airdrop_status_text() };
                }
                let files: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
                match crate::airdrop::send(&self.config.airdrop, &files, to.as_deref()).await {
                    Ok(message) => DaemonResponse::Ok { message },
                    Err(e) => DaemonResponse::Error { message: format!("{e:#}") },
                }
            }
            DaemonRequest::AirDropDoctor => match crate::airdrop::doctor(&self.config.airdrop).await {
                Ok(message) => DaemonResponse::Ok { message },
                Err(e) => DaemonResponse::Error { message: format!("{e:#}") },
            },
        }
    }

    /// Start or stop the host-desktop server. It has the reach of interop (macOS controls the
    /// host as you), so it is refused while interop is off.
    fn host_desktop_request(&self, enable: bool, all_displays: bool) -> DaemonResponse {
        let mut slot = self.host_desktop.lock();
        if !enable {
            let was_on = slot.take().is_some();
            return DaemonResponse::Ok {
                message: if was_on { "host desktop stopped".into() } else { "host desktop was not running".into() },
            };
        }
        if !self.config.interop.enabled {
            return DaemonResponse::Error {
                message: "interop is off ([interop] enabled = false), so macOS may not control the host desktop".into(),
            };
        }
        if slot.is_none() {
            match crate::host_desktop::HostDesktop::start(self.config.daemon.host_desktop_port(), all_displays) {
                Ok(server) => *slot = Some(server),
                Err(e) => return DaemonResponse::Error { message: format!("{e:#}") },
            }
        }
        let server = slot.as_ref().expect("started above");
        // Applies to the viewer that opens next, which replaces the current one.
        server.all_displays.store(all_displays, std::sync::atomic::Ordering::Relaxed);
        DaemonResponse::HostDesktop { port: server.port, password: server.password.clone() }
    }

    /// Wake a paused VM or explain why guest work cannot run.
    async fn ensure_running_for_guest_work(&self) -> std::result::Result<(), String> {
        match self.vm.status().state {
            VmState::Running => Ok(()),
            VmState::Paused => self
                .vm
                .resume()
                .await
                .map_err(|e| format!("could not resume macOS: {e}")),
            other => Err(format!(
                "macOS is not running (state: {other:?}). Start it with `wsm start`."
            )),
        }
    }

    /// Decide whether the idle watchdog may pause the VM right now. Only true when nothing on
    /// the host is using it AND orchard-agent confirms macOS is idle. If the agent cannot be
    /// reached (macOS still booting, installing, or at the login screen) we never pause, so an
    /// unattended macOS install is not frozen halfway.
    async fn guest_is_idle(&self) -> bool {
        // Skydive, dictation and calls listen without any other sign of activity.
        if self.host_audio.get().is_some_and(|a| a.busy()) {
            return false;
        }
        match self.agent_call(|a| a.activity()).await {
            Ok(activity) => activity.is_idle(),
            Err(e) => {
                debug!(error = %e, "agent activity unavailable; not auto-pausing");
                false
            }
        }
    }

    /// Mount the host drives at /Volumes/Host once per macOS session (WSL-style automount).
    /// The flag resets whenever the agent stops answering (reboot, agent update), so the
    /// drives come back after macOS restarts.
    async fn ensure_host_mounted(&self) {
        let port = self.config.daemon.bridge_webdav_port;
        if self.host_mounted.load(Ordering::Relaxed) {
            if self.agent_call(|a| Ok(a.ping())).await.unwrap_or(false) {
                self.automount_misses.store(0, Ordering::Relaxed);
                self.link_host_folders().await;
                return;
            }
            // macOS can be too busy to answer for a while (right after boot); only treat the
            // agent as restarted (and the share as gone) after a minute of silence.
            if self.automount_misses.fetch_add(1, Ordering::Relaxed) + 1 >= 6 {
                self.host_mounted.store(false, Ordering::Relaxed);
                self.automount_misses.store(0, Ordering::Relaxed);
            }
            return;
        }
        match self.agent_call(move |a| a.setup_host_integration(port)).await {
            Ok(v) if v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false) => {
                self.host_mounted.store(true, Ordering::Relaxed);
                info!("host drives mounted in macOS at /Volumes/Host");
                // macOS may still be asking for access to network volumes: try for 5 minutes.
                self.link_tries.store(30, Ordering::Relaxed);
                self.link_host_folders().await;
            }
            Ok(v) => debug!(reply = %v, "automount not done yet"),
            Err(e) => debug!(error = %e, "automount: agent not reachable yet"),
        }
    }

    /// Put links to the host's Desktop, Documents and Downloads in the macOS home folder,
    /// while attempts are left.
    async fn link_host_folders(&self) {
        let tries = self.link_tries.load(Ordering::Relaxed);
        if tries == 0 {
            return;
        }
        self.link_tries.store(tries - 1, Ordering::Relaxed);
        let shares = self.config.shared_folders.clone();
        let drives = self.config.automount.drives;
        let done = self
            .agent_call(move |a| {
                use wsm_integration::guest_settings::{host_folder_links, link_host_folders};
                link_host_folders(a, &host_folder_links(&shares, drives))
            })
            .await;
        match done {
            Ok(0) => self.link_tries.store(0, Ordering::Relaxed),
            Ok(waiting) => debug!(waiting, "host folders not visible in macOS yet"),
            Err(e) => debug!(error = %e, "could not link the host folders yet"),
        }
    }

    /// Keep macOS settings in step with the host: the guest profile (scroll direction, no
    /// screensaver or display sleep, Setup Assistant keys) once per agent session, and the
    /// host's time zone whenever it or the session changes (`[guest] sync_time_zone`).
    async fn sync_guest_settings(&self) {
        let session = match self.agent_call(|a| a.version()).await {
            Ok(v) if v.get("protocol").and_then(serde_json::Value::as_u64).unwrap_or(0) >= 2 => {
                v.get("started").and_then(serde_json::Value::as_u64).unwrap_or(0)
            }
            _ => return, // macOS booting, signed out, or an agent too old for the token
        };
        // Before the profile, which writes to the same preferences.
        if self.guest_settings.lock().auto_login_due(session) {
            self.restore_auto_login().await;
        }
        let apply_profile = self.guest_settings.lock().observe_session(session);
        if apply_profile {
            let natural = self.config.input.natural_scrolling;
            match self
                .agent_call(move |a| {
                    wsm_integration::guest_settings::apply_guest_profile(a, natural, None)
                })
                .await
            {
                Ok(summary) => {
                    info!(%summary, "applied macOS guest settings");
                    self.guest_settings.lock().session = Some(session);
                }
                Err(e) => {
                    debug!(error = %e, "could not apply macOS guest settings yet");
                    return;
                }
            }
        }
        if !self.config.guest.sync_time_zone {
            return;
        }
        let Some(zone) = wsm_integration::guest_settings::host_time_zone() else {
            return;
        };
        if !self.guest_settings.lock().zone_pending(&zone) {
            return;
        }
        let z = zone.clone();
        match self
            .agent_call(move |a| wsm_integration::guest_settings::apply_time_zone(a, &z, None, false))
            .await
        {
            Ok(outcome) => {
                use wsm_integration::guest_settings::TimeZoneOutcome;
                match outcome {
                    TimeZoneOutcome::Set => info!(%zone, "set the macOS time zone"),
                    TimeZoneOutcome::NeedsAdmin => warn!(
                        %zone,
                        "macOS needs an administrator password to change its time zone; run `wsm trim --password` once"
                    ),
                    TimeZoneOutcome::UnknownZone => {
                        warn!(%zone, "macOS does not know the host's time zone")
                    }
                    TimeZoneOutcome::Unchanged | TimeZoneOutcome::KeptUserChoice => {
                        debug!(%zone, ?outcome, "macOS time zone left as is")
                    }
                }
                self.guest_settings.lock().zone = Some(zone);
            }
            Err(e) => debug!(error = %e, "could not set the macOS time zone"),
        }
    }

    /// Put back what macOS lost of the automatic login of the account Orchard created.
    async fn restore_auto_login(&self) {
        use wsm_integration::auto_login::{AutoLogin, restore};
        let dir = self.config.data_dir();
        let found = self
            .agent_call(move |a| {
                let account = wsm_integration::provision::account::load_account(&dir).filter(|_| a.is_private());
                account.map(|account| restore(a, &account)).transpose()
            })
            .await;
        match found {
            Ok(Some(AutoLogin::Restored)) => info!("restored the automatic macOS login"),
            Ok(Some(AutoLogin::PasswordRefused)) => warn!(
                "macOS did not accept the saved password, probably because it was changed inside macOS; \
                 `wsm login --password <new>` at the lock screen saves the new one"
            ),
            Ok(found) => debug!(?found, "automatic macOS login left as is"),
            Err(e) => debug!(error = %e, "could not check the automatic macOS login"),
        }
    }

    fn supports_sign_in(&self) -> bool {
        cfg!(windows)
            && self.config.interop.enabled
            && self.config.vm.localhost_forwarding
            && self.config.vm.network_mode != wsm_core::config::NetworkMode::Bridged
            && self.sign_in_bridge.load(Ordering::Acquire)
            && self.agent.has_token()
    }

    /// Check the forward both before and after the guest confirms its listener.
    /// The guest app owns the entire sign-in exchange.
    pub(crate) async fn prepare_sign_in(&self, port: u16, copied: bool) -> bool {
        use wsm_integration::sign_in_browser::Mode;
        if !self.supports_sign_in() || port < 1024 || is_reserved_host_port(port) {
            return false;
        }
        let Some(pid) = self.vm.status().pid else { return false };
        let owns_port = || {
            let vm = self.vm.status();
            let fwd = self.forwarded_ports.lock();
            vm.state == VmState::Running && vm.pid == Some(pid)
                && fwd.qemu_pid == Some(pid) && fwd.ports.contains(&port)
        };
        let dir = self.config.data_dir();
        let allowed = move || Mode::load(&dir).allows(copied);
        let check = allowed.clone();
        if !tokio::task::spawn_blocking(check).await.unwrap_or(false) {
            return false;
        }
        // The regular five-second forwarding poll may still be catching up.
        for _ in 0..32 {
            let vm = self.vm.status();
            if vm.state != VmState::Running || vm.pid != Some(pid) {
                return false;
            }
            if owns_port() {
                let ok = self.agent_call(move |a| a.request_with_timeout(
                    serde_json::json!({"cmd": "prepare_sign_in", "port": port}),
                    std::time::Duration::from_secs(8),
                )).await;
                return matches!(ok, Ok(r) if r["ok"] == true && r["ready"] == true)
                    && tokio::task::spawn_blocking(allowed).await.unwrap_or(false)
                    && owns_port();
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        false
    }

    /// Mirror guest TCP listeners onto host localhost (WSL-style `localhostForwarding`).
    /// `qemu_pid` is the QEMU process the tracked forwards belong to (see
    /// [`LocalhostForwards::observe`]).
    async fn sync_localhost_forwards(&self, qemu_pid: Option<u32>) {
        let ports = match self.agent_call(|a| a.listening_ports()).await {
            Ok(p) => p,
            Err(_) => return,
        };
        // This instance's own ports may have been moved off the defaults by the port preflight.
        let own: Vec<u16> = wsm_core::ports::instance_ports(&self.config.daemon)
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        let wanted: std::collections::BTreeSet<u16> = ports
            .into_iter()
            .filter(|p| *p >= 1024 && !is_reserved_host_port(*p) && !own.contains(p))
            .collect();
        let current = self.forwarded_ports.lock().ports.clone();
        if current == wanted {
            return;
        }
        let Ok(mut qmp) = wsm_hypervisor::QmpClient::connect(&self.vm.qmp_endpoint()).await
        else {
            return;
        };
        for port in current.difference(&wanted) {
            if qmp.hostfwd_remove("net0", *port).await.is_ok() {
                self.forwarded_ports.lock().ports.remove(port);
                info!(port, "removed localhost forward (guest stopped listening)");
            }
        }
        for port in wanted.difference(&current) {
            if !host_port_free(*port) {
                continue; // something on the host already owns it; never steal it
            }
            match qmp.hostfwd_add("net0", *port, *port).await {
                Ok(()) => {
                    let mut fwd = self.forwarded_ports.lock();
                    // QEMU was replaced mid-sync: the next tick starts over on the new one.
                    if fwd.qemu_pid == qemu_pid {
                        fwd.ports.insert(*port);
                    }
                    info!(port, "forwarding host localhost to macOS listener");
                }
                Err(e) => debug!(port, error = %e, "hostfwd_add failed"),
            }
        }
    }

    /// Run the TCP control server accepting CLI requests concurrently, plus the idle
    /// auto-pause watchdog (`config.vm.idle_pause_secs > 0`) and localhost forwarding.
    pub async fn serve_control_plane(self: Arc<Self>) -> Result<()> {
        // Before QEMU starts, which then ends up in the same scope.
        #[cfg(target_os = "linux")]
        if !self.simulator_mode {
            crate::session_end::take_time_to_end().await;
        }
        let idle_pause_secs = self.config.vm.idle_pause_secs;
        let idle_shutdown_secs = self.config.vm.idle_shutdown_secs;
        if idle_pause_secs > 0 && !self.simulator_mode {
            let watchdog = Arc::clone(&self);
            tokio::spawn(async move {
                let mut paused_at: Option<u64> = None;
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let st = watchdog.vm.status().state;
                    let last_act = watchdog.last_activity_epoch_secs.load(Ordering::Relaxed);
                    let last_viewer_hb = watchdog
                        .last_viewer_heartbeat_epoch_secs
                        .load(Ordering::Relaxed);
                    let viewer_active = now.saturating_sub(last_viewer_hb) < 45;
                    let host_idle =
                        !viewer_active && now.saturating_sub(last_act) >= idle_pause_secs;
                    // `wsm install-os` / `wsm repair` drive the VM themselves: never pause it
                    // behind them (the setup state file says when one is running).
                    let setup_running =
                        wsm_core::setup_state::setup_in_progress(&watchdog.config.data_dir());
                    if setup_running {
                        paused_at = None;
                    } else if st == VmState::Running && host_idle {
                        if !watchdog.guest_is_idle().await {
                            // macOS is busy (open windows, shells, commands, WebDriver):
                            // count that as activity so the idle timer restarts.
                            watchdog
                                .last_activity_epoch_secs
                                .store(now, Ordering::Relaxed);
                        } else if watchdog.vm.pause().await.is_ok() {
                            paused_at = Some(now);
                            info!(
                                idle_pause_secs,
                                "auto-paused idle macOS VM (no CPU use while idle)"
                            );
                        }
                    } else if st == VmState::Paused {
                        if idle_shutdown_secs > 0
                            && let Some(pt) = paused_at
                            && now.saturating_sub(pt) >= idle_shutdown_secs
                        {
                            match watchdog.stop_vm(false).await {
                                Ok(outcome) => {
                                    paused_at = None;
                                    info!(
                                        idle_shutdown_secs,
                                        ?outcome,
                                        "auto-stopped long-idle macOS VM to release all host RAM"
                                    );
                                }
                                Err(e) => warn!("could not stop the long-idle macOS VM: {e:#}"),
                            }
                        }
                    } else {
                        paused_at = None;
                    }
                }
            });
        }

        let ending = Arc::clone(&self);
        tokio::spawn(async move {
            let vm = Arc::clone(&ending.vm);
            let busy = move || matches!(vm.status().state, VmState::Starting | VmState::Running | VmState::Paused | VmState::Stopping);
            let why = ending.notices.get().map_or("Shutting macOS down safely", |n| &n.ending).to_string();
            match crate::session_end::wait(why, busy).await {
                Ok(session) => {
                    ending.end_session(session.at_once).await;
                    drop(session);
                    info!("wsmd ends with the session");
                    std::process::exit(0);
                }
                Err(e) => warn!("macOS will not be shut down when this PC shuts down: {e:#}"),
            }
        });

        if !self.simulator_mode {
            tokio::spawn(Arc::clone(&self).watch_health());
            tokio::spawn(Arc::clone(&self).watch_held());
        }

        if cfg!(windows) && !self.simulator_mode {
            let daemon = Arc::clone(&self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    // The macOS installer uses all the memory it can get.
                    if !wsm_core::setup_state::setup_in_progress(&daemon.config.data_dir()) {
                        daemon.vm.release_unused_memory();
                    }
                    daemon.vm.release_unused_disk_space().await;
                }
            });
        }

        // Host bridge: file drops + the WebDAV share macOS mounts at /Volumes/Host. It lives
        // as long as this daemon. A failure (port taken, no token) is logged, not fatal: the
        // VM still works without host file sharing.
        let _bridge = if self.simulator_mode {
            None
        } else {
            // The same token wsmd's agent client uses (created in `new`).
            match self.agent_token.clone() {
                Some(token) => {
                    let mut cfg = crate::host_bridge::HostBridgeConfig::for_this_host(
                        token,
                        &self.config.shared_folders,
                        self.config.automount.drives,
                    );
                    cfg.drops_port = self.config.daemon.bridge_drops_port;
                    cfg.webdav_port = self.config.daemon.bridge_webdav_port;
                    cfg.interop = self.config.interop.enabled;
                    cfg.sign_in = Some(Arc::downgrade(&self));
                    cfg.airdrop = self
                        .config
                        .airdrop
                        .enabled
                        .then(|| self.config.airdrop.clone());
                    cfg.exclude_daemon_ports(&self.config.daemon);
                    match crate::host_bridge::start_host_bridge(cfg).await {
                        Ok(h) => {
                            self.sign_in_bridge.store(true, Ordering::Release);
                            info!(drops = %h.drops_addr(), webdav = %h.webdav_addr(), "host bridge listening");
                            let mut changes = h.host_changes();
                            let inv = Arc::clone(&self);
                            tokio::spawn(async move {
                                while changes.changed().await.is_ok() {
                                    // Coalesce bursts (an editor saving, a git checkout).
                                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                                    changes.borrow_and_update();
                                    if inv.vm.status().state == VmState::Running
                                        && let Err(e) =
                                            inv.agent_call(|a| a.invalidate_host_cache()).await
                                        {
                                            debug!(error = %e, "could not invalidate macOS host-share cache");
                                        }
                                }
                            });
                            Some(h)
                        }
                        Err(e) => {
                            warn!(error = %e, "host bridge failed to start; host file sharing is unavailable");
                            None
                        }
                    }
                }
                None => {
                    warn!("no agent token; host bridge disabled");
                    None
                }
            }
        };

        // Orchard Audio: the host microphone and speakers macOS uses (QEMU's sound cards have
        // no macOS driver). The bridge opens the microphone only while macOS records.
        let devices = &self.config.devices;
        if !self.simulator_mode
            && self.config.audio.enabled
            && (devices.audio_input || devices.audio_output)
            && let Some(token) = self.agent_token.clone()
        {
            let policy = crate::audio_bridge::AudioPolicy {
                microphone: devices.audio_input && self.config.audio.enable_microphone,
                speakers: devices.audio_output,
            };
            let shared = crate::audio_bridge::spawn(self.config.daemon.guest_agent_addr.clone(), token, policy);
            let _ = self.host_audio.set(shared);
        }

        if self.config.automount.enabled && !self.simulator_mode {
            let mnt = Arc::clone(&self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    if mnt.vm.status().state == VmState::Running {
                        mnt.ensure_host_mounted().await;
                    } else {
                        mnt.host_mounted.store(false, Ordering::Relaxed);
                    }
                }
            });
        }

        if !self.simulator_mode {
            let gs = Arc::clone(&self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(20)).await;
                    if gs.vm.status().state == VmState::Running {
                        gs.sync_guest_settings().await;
                    } else {
                        *gs.guest_settings.lock() = GuestSettingsState::default();
                    }
                }
            });
        }

        if self.config.vm.localhost_forwarding && !self.simulator_mode {
            let fwd = Arc::clone(&self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    // A stopped, crashed, or restarted QEMU has lost its forwards; forget
                    // them so they are added again to the current process.
                    let st = fwd.vm.status();
                    if fwd.forwarded_ports.lock().observe(st.state, st.pid) {
                        fwd.sync_localhost_forwards(st.pid).await;
                    }
                }
            });
        }

        // AirDrop through Owly on the host (off unless `[airdrop] enabled = true`).
        if self.config.airdrop.enabled && !self.simulator_mode {
            tokio::spawn(Arc::clone(&self).airdrop_supervisor());
        }

        // USB: attach iPhones and iPads as they appear, follow QEMU restarts, and on the WSL2
        // backend keep usbipd-win forwarding the devices into WSL.
        if !self.simulator_mode {
            let usb_daemon = Arc::clone(&self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(usb::USB_TICK).await;
                    usb_daemon.usb_tick().await;
                }
            });
        }

        // Every control request must be signed with this user's control token (other local
        // users and processes can connect to the loopback port, but cannot read the token).
        let auth = Arc::new(ControlAuth::new(
            crate::control::load_or_create_control_token()
                .context("cannot create the control-plane token")?,
        ));
        let listener = TcpListener::bind(&self.config.daemon.control_addr).await?;
        info!(addr = %self.config.daemon.control_addr, "wsmd control plane listening");
        loop {
            let (stream, _) = listener.accept().await?;
            let _ = stream.set_nodelay(true);
            let daemon = Arc::clone(&self);
            let auth = Arc::clone(&auth);
            tokio::spawn(async move {
                let (read_half, mut write_half) = tokio::io::split(stream);
                // One request line per connection, bounded so a client cannot grow it forever.
                let mut reader = BufReader::new(read_half.take(CONTROL_MAX_LINE_BYTES));
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let resp = match auth.check_line(&line) {
                        Ok(req) => daemon.handle_request(req).await,
                        Err(Rejection::Reply(message)) => {
                            warn!("rejected an unauthenticated control request");
                            DaemonResponse::Error { message }
                        }
                        Err(Rejection::Http) => {
                            warn!("rejected an HTTP request on the control port");
                            return;
                        }
                    };
                    if let Ok(mut out) = serde_json::to_string(&resp) {
                        out.push('\n');
                        let _ = write_half.write_all(out.as_bytes()).await;
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_that_cut_macos_off_is_not_called_stopped() {
        assert!(matches!(
            stop_response(StopOutcome::Clean, "VM stopped", true),
            DaemonResponse::Ok { message } if message == "VM stopped"
        ));
        for outcome in [StopOutcome::CutOff, StopOutcome::HypervisorFailed] {
            let sent = serde_json::to_string(&stop_response(outcome, "VM stopped", true)).unwrap();
            let read: DaemonResponse = serde_json::from_str(&sent).unwrap();
            assert!(matches!(read, DaemonResponse::CutOff { message } if message.contains("QEMU was closed")));
            // The request of an older wsm, which cannot read `CutOff`.
            let Ok(DaemonRequest::StopVm { reads_cut_off, .. }) = serde_json::from_str(r#"{"StopVm":{"force":false}}"#)
            else {
                panic!("not read");
            };
            assert!(matches!(
                stop_response(outcome, "VM stopped", reads_cut_off),
                DaemonResponse::Ok { message } if message.contains("QEMU was closed")
            ));
        }
    }

    #[test]
    fn guest_settings_follow_agent_sessions_and_host_zone() {
        let mut st = GuestSettingsState::default();
        assert!(st.observe_session(100));
        st.session = Some(100);
        assert!(st.zone_pending("Europe/Berlin"));
        st.zone = Some("Europe/Berlin".into());
        // Same session: nothing to do until the host zone changes.
        assert!(!st.observe_session(100));
        assert!(!st.zone_pending("Europe/Berlin"));
        assert!(st.zone_pending("Africa/Johannesburg"));
        assert!(st.auto_login_due(100) && !st.auto_login_due(100) && st.auto_login_due(200));
        // The agent restarted: profile and zone are applied again.
        assert!(st.observe_session(200));
        assert!(st.zone_pending("Europe/Berlin"));
    }

    #[test]
    fn port_held_on_a_wildcard_address_is_busy() {
        // A host server on 0.0.0.0 without exclusive use: binding 127.0.0.1 alone can still
        // succeed on Windows, so the probe has to catch the wildcard listener.
        // On a Windows desktop a wildcard listener raises a Windows Firewall prompt for every
        // rebuilt test binary, so outside CI it runs only when asked for.
        if cfg!(windows)
            && std::env::var_os("CI").is_none()
            && std::env::var_os("WSM_TEST_WILDCARD").is_none()
        {
            return;
        }
        let server = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        assert!(!host_port_free(port));
        drop(server);
    }

    #[test]
    fn port_held_on_loopback_is_busy() {
        let server = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        assert!(!host_port_free(port));
    }

    #[test]
    fn unused_port_is_free() {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        assert!(host_port_free(port));
    }

    #[test]
    fn forwards_are_forgotten_when_qemu_crashes() {
        let mut f = LocalhostForwards::default();
        assert!(f.observe(VmState::Running, Some(10)));
        f.ports.insert(3000);
        assert!(f.observe(VmState::Running, Some(10)));
        assert!(f.ports.contains(&3000), "same QEMU keeps its forwards");
        assert!(!f.observe(VmState::Paused, Some(10)));
        assert!(f.ports.contains(&3000), "a paused QEMU keeps its forwards");
        // Crash: QEMU exited on its own.
        assert!(!f.observe(VmState::Error, None));
        assert!(f.ports.is_empty());
    }

    #[test]
    fn forwards_are_forgotten_when_qemu_is_replaced_between_ticks() {
        let mut f = LocalhostForwards::default();
        f.observe(VmState::Running, Some(10));
        f.ports.insert(3000);
        // Stopped and started again within one tick: still Running, but a new process.
        assert!(f.observe(VmState::Running, Some(11)));
        assert!(f.ports.is_empty());
        assert_eq!(f.qemu_pid, Some(11));
        // Mid-restart states drop them too.
        f.ports.insert(3000);
        assert!(!f.observe(VmState::Starting, Some(12)));
        assert!(f.ports.is_empty());
        assert_eq!(f.qemu_pid, None);
    }
}
