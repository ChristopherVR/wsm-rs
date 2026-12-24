//! wsmd side of USB passthrough: the iPhone / iPad auto-attach loop, live attach and detach
//! requests from `wsm devices`, and usbipd-win supervision for the WSL2 backend. The decisions
//! live in `wsm_hypervisor::usb` (pure, unit-tested); this module only runs them.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::process::{Child, Command};
use tracing::{debug, info, warn};
use wsm_core::HostOs;
use wsm_hypervisor::usb::{
    AutoAttachPolicy, UsbBridge, UsbHostKind, UsbId, UsbipdAction, UsbipdSupervisor,
    IOS_ON_WINDOWS_NOTE, attach_failure_hint, boot_usb_ids, is_ios_device, parse_usbipd_state, qmp_device_del, qmp_info_usbhost,
    qmp_usb_host_add, usbdk_installed, usbipd_bind_hint,
};
use wsm_hypervisor::{QmpClient, VmBackendKind, VmState};

use super::WsmDaemon;
use crate::control::DaemonResponse;

/// How often the auto-attach loop looks for new devices.
pub(super) const USB_TICK: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct UsbState {
    bridge: Mutex<UsbBridge>,
    usbipd: Mutex<UsbipdSupervisor>,
    /// `usbipd attach --wsl --auto-attach` processes by bus ID (killed when dropped).
    children: Mutex<BTreeMap<String, Child>>,
    /// Devices attached by hand with `wsm devices attach` (forwarded by usbipd on WSL2 too).
    manual: Mutex<BTreeSet<UsbId>>,
    /// usbipd bind instructions by bus ID, shown by `wsm devices list`.
    bind_notes: Mutex<BTreeMap<String, String>>,
    /// One tick or request at a time, so two `device_add`s for the same phone never race.
    busy: tokio::sync::Mutex<()>,
}

fn hidden(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd.stdin(std::process::Stdio::null())
}

impl WsmDaemon {
    /// The one place USB code opens QMP, so a transport change touches only this function.
    async fn usb_qmp(&self) -> anyhow::Result<QmpClient> {
        Ok(QmpClient::connect(&self.vm.qmp_endpoint()).await?)
    }

    fn usb_host_kind(&self, backend: VmBackendKind) -> UsbHostKind {
        match backend {
            VmBackendKind::QemuWslKvm => UsbHostKind::WindowsWsl,
            _ if self.caps.os == HostOs::Windows => UsbHostKind::WindowsNative,
            _ => UsbHostKind::Linux,
        }
    }

    fn usb_hint(&self, backend: VmBackendKind) -> String {
        attach_failure_hint(self.usb_host_kind(backend), usbdk_installed())
    }

    /// One pass of the auto-attach loop (every [`USB_TICK`]).
    pub(super) async fn usb_tick(&self) {
        let _busy = self.usb.busy.lock().await;
        self.usb_tick_locked().await;
    }

    async fn usb_tick_locked(&self) {
        let st = self.vm.status();
        let alive = matches!(st.state, VmState::Running | VmState::Paused);
        let boot = boot_usb_ids(&self.config.devices);
        let policy = AutoAttachPolicy::from_config(&self.config.devices);
        let attach_now = self.usb.bridge.lock().observe(
            st.state == VmState::Running,
            st.state == VmState::Paused,
            st.pid,
            &boot,
        );
        if !alive {
            // Hand forwarded devices back to Windows and forget hand-picked ones.
            self.usb.manual.lock().clear();
            if st.backend == VmBackendKind::QemuWslKvm {
                self.usbipd_stop_all().await;
            }
            return;
        }
        if !policy.is_enabled() && boot.is_empty() && self.usb.manual.lock().is_empty() {
            return;
        }
        if st.backend == VmBackendKind::QemuWslKvm {
            self.usbipd_tick(&policy, &boot).await;
        }
        if !attach_now || !policy.is_enabled() {
            return;
        }
        let Ok(mut qmp) = self.usb_qmp().await else {
            return;
        };
        let devices = match qmp_info_usbhost(&mut qmp).await {
            Ok(d) => d,
            Err(e) => {
                debug!(error = %e, "info usbhost failed");
                return;
            }
        };
        let plan = self.usb.bridge.lock().plan(&devices, &policy);
        for spec in plan {
            let result = qmp_usb_host_add(&mut qmp, &spec)
                .await
                .map_err(|e| e.to_string());
            match &result {
                Ok(()) => info!(device = %spec.id, qdev = %spec.qdev_id, "attached USB device to macOS"),
                Err(e) => warn!(
                    device = %spec.id,
                    error = %e,
                    hint = %self.usb_hint(st.backend),
                    "QEMU could not take the USB device"
                ),
            }
            self.usb.bridge.lock().record(&spec, st.pid, result);
        }
    }

    /// WSL2 backend: forward wanted devices into WSL with `usbipd attach --auto-attach`, which
    /// re-attaches the phone after every reset (pairing, unlock).
    async fn usbipd_tick(&self, policy: &AutoAttachPolicy, boot: &[UsbId]) {
        self.reap_usbipd_children();
        let out = match hidden(Command::new("usbipd").arg("state"))
            .stderr(std::process::Stdio::null())
            .output()
            .await
        {
            Ok(o) if o.status.success() => o,
            Ok(_) => {
                debug!("`usbipd state` failed (usbipd-win 4 or later is needed)");
                return;
            }
            Err(_) => return, // usbipd-win is not installed; `wsm doctor` says so
        };
        let Ok(devices) = parse_usbipd_state(&String::from_utf8_lossy(&out.stdout)) else {
            return;
        };
        let manual = self.usb.manual.lock().clone();
        let actions = {
            let bridge = self.usb.bridge.lock();
            let wants = |id: UsbId| policy.wants(id) || boot.contains(&id) || manual.contains(&id);
            let keep = |id: UsbId| bridge.is_kept_on_host(id);
            self.usb.usbipd.lock().plan(&devices, wants, keep)
        };
        {
            let present: BTreeSet<&str> = devices.iter().filter_map(|d| d.busid.as_deref()).collect();
            self.usb.bind_notes.lock().retain(|b, _| present.contains(b.as_str()));
        }
        for action in actions {
            match action {
                UsbipdAction::NeedsBind { busid, id, description } => {
                    let hint = usbipd_bind_hint(&busid, id, &description);
                    warn!("{hint}");
                    self.usb.bind_notes.lock().insert(busid, hint);
                }
                UsbipdAction::StartAutoAttach { busid, id } => {
                    self.usb.bind_notes.lock().remove(&busid);
                    match hidden(Command::new("usbipd").args([
                        "attach",
                        "--wsl",
                        "--busid",
                        &busid,
                        "--auto-attach",
                    ]))
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                    {
                        Ok(child) => {
                            info!(%busid, device = %id, "forwarding USB device into WSL (usbipd --auto-attach)");
                            self.usb.children.lock().insert(busid.clone(), child);
                            self.usb.usbipd.lock().started(&busid, id);
                        }
                        Err(e) => {
                            warn!(%busid, error = %e, "could not start usbipd attach");
                            self.usb.usbipd.lock().exited(&busid, true);
                        }
                    }
                }
                UsbipdAction::Stop { busid } => self.usbipd_release(&busid).await,
            }
        }
    }

    fn reap_usbipd_children(&self) {
        let mut ended = Vec::new();
        self.usb.children.lock().retain(|busid, child| match child.try_wait() {
            Ok(None) => true,
            _ => {
                ended.push(busid.clone());
                false
            }
        });
        for busid in ended {
            warn!(%busid, "usbipd attach ended; retrying");
            self.usb.usbipd.lock().exited(&busid, true);
        }
    }

    /// Stop forwarding one device and give it back to Windows.
    async fn usbipd_release(&self, busid: &str) {
        drop(self.usb.children.lock().remove(busid));
        self.usb.usbipd.lock().stopped(busid);
        let _ = hidden(Command::new("usbipd").args(["detach", "--busid", busid]))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
        info!(%busid, "USB device given back to Windows");
    }

    async fn usbipd_stop_all(&self) {
        let running = self.usb.usbipd.lock().running();
        for busid in running {
            self.usbipd_release(&busid).await;
        }
    }

    /// Setup steps still missing for USB passthrough on this host.
    fn usb_notes(&self, backend: VmBackendKind) -> Vec<String> {
        let mut notes: Vec<String> = self.usb.bind_notes.lock().values().cloned().collect();
        if self.usb_host_kind(backend) == UsbHostKind::WindowsNative && !usbdk_installed() {
            notes.push("UsbDk is not installed: QEMU for Windows cannot open USB devices without it (https://github.com/daynix/UsbDk/releases).".into());
        }
        notes
    }

    pub(super) async fn usb_list(&self) -> DaemonResponse {
        if self.simulator_mode {
            return DaemonResponse::Error {
                message: "USB passthrough is not available in simulator mode".into(),
            };
        }
        let _busy = self.usb.busy.lock().await;
        let st = self.vm.status();
        let mut notes = self.usb_notes(st.backend);
        if !matches!(st.state, VmState::Running | VmState::Paused) {
            return DaemonResponse::Usb { devices: Vec::new(), notes };
        }
        let policy = AutoAttachPolicy::from_config(&self.config.devices);
        let devices = match self.usb_qmp().await {
            Ok(mut qmp) => match qmp_info_usbhost(&mut qmp).await {
                Ok(d) => d,
                Err(e) => {
                    notes.push(e.to_string());
                    Vec::new()
                }
            },
            Err(e) => {
                notes.push(format!("QEMU control socket (QMP) is unreachable: {e}"));
                Vec::new()
            }
        };
        let devices = self.usb.bridge.lock().status(&devices, &policy);
        if self.usb_host_kind(st.backend) == UsbHostKind::WindowsNative
            && devices.iter().any(|d| d.attached && is_ios_device(d.device.id))
        {
            notes.push(IOS_ON_WINDOWS_NOTE.into());
        }
        DaemonResponse::Usb { devices, notes }
    }

    /// The device and backend for an attach or detach request, or why it cannot be done now.
    fn usb_request_checks(&self, id: &str) -> Result<(UsbId, VmBackendKind), String> {
        if self.simulator_mode {
            return Err("USB passthrough is not available in simulator mode".into());
        }
        let Some(usb_id) = UsbId::parse(id) else {
            return Err(format!("'{id}' is not a USB ID; use vid:pid in hex, for example 05ac:12a8"));
        };
        let st = self.vm.status();
        if !matches!(st.state, VmState::Running | VmState::Paused) {
            return Err(format!("macOS is not running (VM is {:?})", st.state));
        }
        Ok((usb_id, st.backend))
    }

    pub(super) async fn usb_attach(&self, id: &str) -> DaemonResponse {
        let (usb_id, backend) = match self.usb_request_checks(id) {
            Ok(v) => v,
            Err(message) => return DaemonResponse::Error { message },
        };
        let _busy = self.usb.busy.lock().await;
        // Bring the bridge up to date with the current QEMU before changing it.
        self.usb_sync_generation();
        self.usb.manual.lock().insert(usb_id);
        let spec = self.usb.bridge.lock().manual_attach(usb_id);
        if backend == VmBackendKind::QemuWslKvm {
            let policy = AutoAttachPolicy::from_config(&self.config.devices);
            self.usbipd_tick(&policy, &boot_usb_ids(&self.config.devices)).await;
        }
        let Some(spec) = spec else {
            return DaemonResponse::Ok {
                message: format!("{usb_id} is already attached to macOS"),
            };
        };
        let pid = self.usb.bridge.lock().qemu_pid();
        let result = match self.usb_qmp().await {
            Ok(mut qmp) => qmp_usb_host_add(&mut qmp, &spec).await.map_err(|e| e.to_string()),
            Err(e) => Err(format!("QEMU control socket (QMP) is unreachable: {e}")),
        };
        self.usb.bridge.lock().record(&spec, pid, result.clone());
        match result {
            Ok(()) => {
                let wsl = if backend == VmBackendKind::QemuWslKvm {
                    " usbipd-win forwards it into WSL; if it was never shared, `wsm devices list` shows the one-time `usbipd bind` command."
                } else {
                    ""
                };
                info!(device = %usb_id, "attached USB device to macOS on request");
                DaemonResponse::Ok {
                    message: format!(
                        "Attached {usb_id} to macOS (QEMU device {}). QEMU follows it if it reconnects.{wsl}",
                        spec.qdev_id
                    ),
                }
            }
            Err(e) => DaemonResponse::Error {
                message: format!("QEMU could not take {usb_id}: {e}\n{}", self.usb_hint(backend)),
            },
        }
    }

    pub(super) async fn usb_detach(&self, id: &str) -> DaemonResponse {
        let (usb_id, backend) = match self.usb_request_checks(id) {
            Ok(v) => v,
            Err(message) => return DaemonResponse::Error { message },
        };
        let _busy = self.usb.busy.lock().await;
        self.usb_sync_generation();
        self.usb.manual.lock().remove(&usb_id);
        let qdev_ids = self.usb.bridge.lock().manual_detach(usb_id);
        let mut qmp = match self.usb_qmp().await {
            Ok(q) => q,
            Err(e) => {
                return DaemonResponse::Error {
                    message: format!("QEMU control socket (QMP) is unreachable: {e}"),
                };
            }
        };
        for qdev in &qdev_ids {
            if let Err(e) = qmp_device_del(&mut qmp, qdev).await {
                return DaemonResponse::Error {
                    message: format!("could not detach {usb_id} ({qdev}): {e}"),
                };
            }
        }
        if backend == VmBackendKind::QemuWslKvm {
            let policy = AutoAttachPolicy::from_config(&self.config.devices);
            self.usbipd_tick(&policy, &boot_usb_ids(&self.config.devices)).await;
        }
        info!(device = %usb_id, "detached USB device on request");
        DaemonResponse::Ok {
            message: format!(
                "Detached {usb_id} from macOS. It stays with the host until it is unplugged."
            ),
        }
    }

    fn usb_sync_generation(&self) {
        let st = self.vm.status();
        self.usb.bridge.lock().observe(
            st.state == VmState::Running,
            st.state == VmState::Paused,
            st.pid,
            &boot_usb_ids(&self.config.devices),
        );
    }
}
