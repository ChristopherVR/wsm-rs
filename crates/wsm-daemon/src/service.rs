use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use dashmap::DashMap;
use futures::{SinkExt, StreamExt};
use parking_lot::RwLock;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_util::codec::Framed;
use tracing::{debug, info, warn};
use wsm_compositor::{CompositorManager, create_platform_compositor};
use wsm_core::{HostCapabilities, HostOs, WsmConfig, WsmTelemetry, detect_host_capabilities};
use wsm_gpu::VgpuEngine;
use wsm_guest_agent::GuestAgentServer;
use wsm_hypervisor::{VmLifecycleManager, VmState};
use wsm_integration::agent::AgentClient;
use wsm_integration::{AudioRingBridge, ClipboardBridge, PathTranslator};
use wsm_proto::{ControlMessage, MacAppInfo, PeerCapabilities, PeerRole, WsmCodec, WsmMessage};

use crate::control::{DaemonRequest, DaemonResponse};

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
    /// Host ports currently forwarded to guest listeners (localhost forwarding).
    forwarded_ports: parking_lot::Mutex<std::collections::BTreeSet<u16>>,
    /// Host drives are mounted in the current macOS session (automount).
    host_mounted: std::sync::atomic::AtomicBool,
    /// Consecutive automount checks the agent did not answer.
    automount_misses: AtomicU64,
}

/// Ports the subsystem itself uses on host loopback; never forward guest listeners onto them.
const RESERVED_HOST_PORTS: &[u16] = &[4444, 5900, 47900, 47901, 47902, 47905, 47906];

fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether nothing on the host is listening on `127.0.0.1:port` (so a forward can take it).
fn host_port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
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
        let backend = create_platform_compositor(headless_compositor);
        let compositor = Arc::new(CompositorManager::new(
            backend,
            Arc::clone(&telemetry),
            config.gpu.tile_size,
        ));
        let path_translator = PathTranslator::new(caps.os, config.shared_folders.clone());
        let clipboard = Arc::new(ClipboardBridge::new(path_translator.clone()));
        let agent = AgentClient::new(&config.daemon.guest_agent_addr);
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
            forwarded_ports: parking_lot::Mutex::new(std::collections::BTreeSet::new()),
            host_mounted: std::sync::atomic::AtomicBool::new(false),
            automount_misses: AtomicU64::new(0),
        })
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
            DaemonRequest::Status | DaemonRequest::Telemetry | DaemonRequest::VgpuStats
        ) {
            self.last_activity_epoch_secs
                .store(now_secs, Ordering::Relaxed);
        }
        match req {
            DaemonRequest::Status => DaemonResponse::Status(self.vm.status()),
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
            DaemonRequest::StopVm { force } => match self.vm.stop(force).await {
                Ok(()) => DaemonResponse::Ok {
                    message: "VM stopped".into(),
                },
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
                    {
                        if let Ok(Ok(apps)) =
                            tokio::time::timeout(std::time::Duration::from_secs(3), rx).await
                        {
                            return DaemonResponse::Apps(apps);
                        }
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
                                    "macOS disk image not found at '{}'. Run `wsm setup --macos sequoia --download` first (or `wsm daemon --simulator` for UI preview).",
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
        }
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
            }
            Ok(v) => debug!(reply = %v, "automount not done yet"),
            Err(e) => debug!(error = %e, "automount: agent not reachable yet"),
        }
    }

    /// Mirror guest TCP listeners onto host localhost (WSL-style `localhostForwarding`).
    async fn sync_localhost_forwards(&self) {
        let ports = match self.agent_call(|a| a.listening_ports()).await {
            Ok(p) => p,
            Err(_) => return,
        };
        let wanted: std::collections::BTreeSet<u16> = ports
            .into_iter()
            .filter(|p| *p >= 1024 && !RESERVED_HOST_PORTS.contains(p))
            .collect();
        let current = self.forwarded_ports.lock().clone();
        let Ok(mut qmp) = wsm_hypervisor::QmpClient::connect(&self.config.daemon.qmp_addr).await
        else {
            return;
        };
        for port in current.difference(&wanted) {
            if qmp.hostfwd_remove("net0", *port).await.is_ok() {
                self.forwarded_ports.lock().remove(port);
                info!(port, "removed localhost forward (guest stopped listening)");
            }
        }
        for port in wanted.difference(&current) {
            if !host_port_free(*port) {
                continue; // something on the host already owns it; never steal it
            }
            match qmp.hostfwd_add("net0", *port, *port).await {
                Ok(()) => {
                    self.forwarded_ports.lock().insert(*port);
                    info!(port, "forwarding host localhost to macOS listener");
                }
                Err(e) => debug!(port, error = %e, "hostfwd_add failed"),
            }
        }
    }

    /// Run the TCP control server accepting CLI requests concurrently, plus the idle
    /// auto-pause watchdog (`config.vm.idle_pause_secs > 0`) and localhost forwarding.
    pub async fn serve_control_plane(self: Arc<Self>) -> Result<()> {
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
                    if st == VmState::Running && host_idle {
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
                            let _ = watchdog.vm.stop(false).await;
                            paused_at = None;
                            info!(
                                idle_shutdown_secs,
                                "auto-stopped long-idle macOS VM to release all host RAM"
                            );
                        }
                    } else {
                        paused_at = None;
                    }
                }
            });
        }

        // Host bridge: file drops + the WebDAV share macOS mounts at /Volumes/Host. It lives
        // as long as this daemon. A failure (port taken, no token) is logged, not fatal: the
        // VM still works without host file sharing.
        let _bridge = if self.simulator_mode {
            None
        } else {
            match wsm_integration::agent::load_or_create_agent_token() {
                Ok(token) => {
                    let mut cfg = crate::host_bridge::HostBridgeConfig::for_this_host(
                        token,
                        &self.config.shared_folders,
                    );
                    cfg.drops_port = self.config.daemon.bridge_drops_port;
                    cfg.webdav_port = self.config.daemon.bridge_webdav_port;
                    cfg.interop = self.config.interop.enabled;
                    match crate::host_bridge::start_host_bridge(cfg).await {
                        Ok(h) => {
                            info!(drops = %h.drops_addr(), webdav = %h.webdav_addr(), "host bridge listening");
                            let mut changes = h.host_changes();
                            let inv = Arc::clone(&self);
                            tokio::spawn(async move {
                                while changes.changed().await.is_ok() {
                                    // Coalesce bursts (an editor saving, a git checkout).
                                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                                    changes.borrow_and_update();
                                    if inv.vm.status().state == VmState::Running {
                                        if let Err(e) =
                                            inv.agent_call(|a| a.invalidate_host_cache()).await
                                        {
                                            debug!(error = %e, "could not invalidate macOS host-share cache");
                                        }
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
                Err(e) => {
                    warn!(error = %e, "no agent token; host bridge disabled");
                    None
                }
            }
        };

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

        if self.config.vm.localhost_forwarding && !self.simulator_mode {
            let fwd = Arc::clone(&self);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    if fwd.vm.status().state == VmState::Running {
                        fwd.sync_localhost_forwards().await;
                    } else if !fwd.forwarded_ports.lock().is_empty()
                        && fwd.vm.status().state == VmState::Stopped
                    {
                        // QEMU (and its forwards) are gone with the VM.
                        fwd.forwarded_ports.lock().clear();
                    }
                }
            });
        }

        let listener = TcpListener::bind(&self.config.daemon.control_addr).await?;
        info!(addr = %self.config.daemon.control_addr, "wsmd control plane listening");
        loop {
            let (stream, _) = listener.accept().await?;
            let _ = stream.set_nodelay(true);
            let daemon = Arc::clone(&self);
            tokio::spawn(async move {
                let (read_half, mut write_half) = tokio::io::split(stream);
                let mut reader = BufReader::new(read_half);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let resp = match serde_json::from_str::<DaemonRequest>(&line) {
                        Ok(req) => daemon.handle_request(req).await,
                        Err(e) => DaemonResponse::Error {
                            message: format!("invalid request JSON: {e}"),
                        },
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
