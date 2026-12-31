//! Follow a single QEMU launch. Never force-kill a guest for a watchdog decision.
use super::{StandsStill, WsmDaemon, epoch_secs};
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::time::Duration;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tracing::{debug, warn};
use wsm_core::gpu_fallback::{
    GpuAction, GpuFallbackState, GpuFault, GraphicsChoice, driver_updated_in_log, gpu_fault_in_log,
    recovery_action,
};
use wsm_hypervisor::{QmpClient, VmBackendKind, VmState, VmStatusReport};

/// Snapshot the end so even a continuously writing driver cannot keep us here.
/// Re-read enough bytes to match markers split across polls or buffers.
/// Returns where it ended, the newest fault, and whether the graphics driver was updated.
fn scan(mut file: impl Read + Seek, offset: u64) -> std::io::Result<(u64, GpuFault, bool)> {
    const OVERLAP: usize = 64;
    let end = file.seek(SeekFrom::End(0))?;
    if offset == end {
        return Ok((end, GpuFault::None, false));
    }
    let start = if offset > end {
        0
    } else {
        offset.saturating_sub(OVERLAP as u64)
    };
    file.seek(SeekFrom::Start(start))?;
    let mut input = file.take(end - start);
    let mut buf = vec![0; 65536 + OVERLAP];
    let mut carry = 0;
    let mut latest = GpuFault::None;
    let mut driver_updated = false;
    loop {
        let n = input.read(&mut buf[carry..])?;
        if n == 0 {
            break;
        }
        let size = carry + n;
        let text = String::from_utf8_lossy(&buf[..size]);
        driver_updated |= driver_updated_in_log(&text);
        let found = gpu_fault_in_log(&text);
        if found != GpuFault::None {
            latest = found;
        }
        carry = size.min(OVERLAP);
        buf.copy_within(size - carry..size, 0);
    }
    Ok((end - input.limit(), latest, driver_updated))
}

#[derive(Default)]
struct Pressure {
    consecutive: u8,
}

impl Pressure {
    // Require both substantial excess resident memory and low host headroom on
    // two polls. Normal allocation of the guest's configured RAM is expected.
    // `samples` are the VM's size and what the host has left, each measured in its own way.
    fn observe(&mut self, guest: u64, samples: &[(u64, u64)]) -> bool {
        let limit = guest.saturating_add(4096.max(guest / 2));
        if samples.iter().any(|&(size, available)| size >= limit && available < 2048) {
            self.consecutive = self.consecutive.saturating_add(1);
        } else {
            self.consecutive = 0;
        }
        self.consecutive >= 2
    }
}

fn memory(pid: u32) -> Option<(u64, u64)> {
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    sys.refresh_memory();
    Some((
        sys.process(pid)?.memory() >> 20,
        sys.available_memory() >> 20,
    ))
}

/// Read both counters in the guest's host distribution. Never use the
/// Windows relay's working set as an estimate of the Linux process.
async fn wsl_memory(pid_file: &str) -> Option<(u64, u64)> {
    let mut cmd = tokio::process::Command::from(wsm_core::wsl::command());
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    let script = r#"
        pid=$(cat "$1") || exit 1
        case "$pid" in ''|*[!0-9]*) exit 1 ;; esac
        case "$(cat "/proc/$pid/comm")" in qemu-system-*) ;; *) exit 1 ;; esac
        awk '/^VmRSS:/ { print $2 } /^MemAvailable:/ { print $2 }' "/proc/$pid/status" /proc/meminfo
    "#;
    cmd.args([
        "--cd",
        "~",
        "-e",
        "sh",
        "-c",
        script,
        "orchard-memory",
        pid_file,
    ])
    .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(4), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut kib = std::str::from_utf8(&output.stdout).ok()?.split_whitespace();
    Some((
        kib.next()?.parse::<u64>().ok()? / 1024,
        kib.next()?.parse::<u64>().ok()? / 1024,
    ))
}

/// Why macOS stands still since `before`.
fn newly_still(before: &VmStatusReport, now: &VmStatusReport) -> Option<StandsStill> {
    if now.hypervisor_failed && !before.hypervisor_failed {
        Some(StandsStill::HypervisorFailed)
    } else if now.disk_full && !before.disk_full {
        Some(StandsStill::DiskFull)
    } else {
        None
    }
}

impl WsmDaemon {
    /// Notice when QEMU holds macOS: its disk image has no space, or the hypervisor gave up. QEMU is
    /// asked only while orchard-agent does not answer: it serves one client at a time, and in WSL
    /// each question starts a `wsl.exe`.
    pub(super) async fn watch_held(self: Arc<Self>) {
        loop {
            let st = self.vm.status();
            let wsl = st.backend == VmBackendKind::QemuWslKvm;
            tokio::time::sleep(Duration::from_secs(if wsl { 60 } else { 15 })).await;
            // An installation holds QEMU's control connection itself.
            if self.vm.status().state != VmState::Running
                || wsm_core::setup_state::setup_in_progress(&self.config.data_dir())
                || (!st.disk_full
                    && !st.hypervisor_failed
                    && self.agent_call(|a| Ok(a.ping())).await.unwrap_or(false))
            {
                continue;
            }
            if let Err(e) = self.vm.check_held().await {
                debug!(error = %e, "could not ask QEMU whether it holds macOS");
            }
            if let Some(why) = newly_still(&st, &self.vm.status())
                && let Some(notices) = self.notices.get()
            {
                (notices.stands_still)(why);
            }
        }
    }

    pub(super) async fn watch_health(self: Arc<Self>) {
        let mut launch = 0;
        let mut offset = 0;
        let mut pressure = Pressure::default();
        // reims-vgpu's QEMU on Windows shares the guest's RAM with its GPU device, so Windows does
        // not count that RAM as QEMU's own.
        let shared_ram = wsm_hypervisor::qemu::reims_runtime_installed(
            &self.config,
            wsm_core::HypervisorKind::Whpx,
        );
        let mut handled = false;
        // A recovery macOS has not shut down for yet, and how often it was asked.
        let mut pending: Option<(GpuAction, u32)> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let st = self.vm.status();
            let (graphics, generation) = self.vm.launched_graphics();
            if launch != generation {
                launch = generation;
                offset = 0;
                pressure = Pressure::default();
                handled = false;
                pending = None;
            }
            if !matches!(st.state, VmState::Running | VmState::Error) {
                pressure = Pressure::default();
                continue;
            }
            if let Some(pid) = st.pid {
                let sample = if st.backend == VmBackendKind::QemuWslKvm {
                    wsl_memory(&self.config.daemon.wsl_pid_file()).await
                } else {
                    tokio::task::spawn_blocking(move || memory(pid))
                        .await
                        .ok()
                        .flatten()
                };
                if let Some((rss, available)) = sample {
                    let mut samples = vec![(rss, available)];
                    // Windows pages a leak out, so the resident size alone can miss it until
                    // QEMU runs out of memory and aborts in the middle of a disk write.
                    if st.backend == VmBackendKind::QemuWhpx
                        && let Some((private, left)) = wsm_hypervisor::memory::commit(pid)
                    {
                        samples.push((private + if shared_ram { st.memory_mb } else { 0 }, left));
                    }
                    if pressure.observe(st.memory_mb, &samples)
                        && self.vm.status().pid == Some(pid)
                    {
                        warn!(
                            pid,
                            ?samples, "QEMU memory pressure (MiB), requesting guest shutdown"
                        );
                        self.health_shutdown(launch).await;
                        pressure = Pressure::default();
                        handled = true;
                        continue;
                    }
                } else {
                    pressure = Pressure::default();
                }
            }
            if let Some((action, asked)) = pending {
                pending = self.recover_from_gpu_fault(launch, action, asked).await;
                continue;
            }
            if handled || graphics != Some(GraphicsChoice::Reims) {
                continue;
            }
            let path = self.config.data_dir().join("logs/qemu.log");
            let Ok(Ok((next, fault, driver_updated))) =
                tokio::task::spawn_blocking(move || scan(std::fs::File::open(path)?, offset)).await
            else {
                continue;
            };
            offset = next;
            if driver_updated {
                self.vm.set_gpu_driver_updated(launch);
            }
            if fault == GpuFault::None || self.vm.launched_graphics().1 != launch {
                continue;
            }
            handled = true;
            let path = self.config.gpu_state_path();
            let mut record = GpuFallbackState::load(&path);
            let now = epoch_secs();
            let losses = if fault == GpuFault::DeviceLost {
                record.record_loss(now)
            } else {
                0
            };
            let mut action = recovery_action(fault, losses, self.config.uses_macos27());
            if action == GpuAction::UseBasic {
                if self.config.gpu.backend == wsm_core::GpuBackendKind::Reims {
                    action = GpuAction::TellUser;
                } else {
                    let reason = if fault == GpuFault::DeviceLost {
                        "device-lost"
                    } else {
                        "below-floor"
                    };
                    record.record_fallback(reason, now);
                }
            }
            if let Err(e) = record.save(&path) {
                warn!(error = %e, "cannot persist GPU retry budget, stopping automatic restarts");
                action = GpuAction::Shutdown;
            }
            warn!(?fault, losses, ?action, "GPU fault");
            if matches!(action, GpuAction::Nothing | GpuAction::TellUser) {
                continue;
            }
            pending = self.recover_from_gpu_fault(launch, action, 0).await;
        }
    }

    /// Shut macOS down after a GPU fault and start it again when `action` says so. Returns what
    /// is still to do when macOS did not shut down: it stays on a dead GPU until it does.
    async fn recover_from_gpu_fault(
        &self,
        launch: u64,
        action: GpuAction,
        asked: u32,
    ) -> Option<(GpuAction, u32)> {
        if self.vm.status().state == VmState::Running && !self.health_shutdown(launch).await {
            if self.vm.launched_graphics().1 != launch {
                return None;
            }
            let asked = asked + 1;
            if !force_stop_after(asked, self.config.uses_macos27()) {
                return Some((action, asked));
            }
            warn!("macOS did not shut down after its GPU was lost; closing QEMU");
            if let Err(e) = self.vm.stop(true).await {
                warn!(error = %e, "could not stop macOS after a GPU fault");
                return Some((action, asked));
            }
        }
        if action != GpuAction::Shutdown
            && self.vm.launched_graphics().1 == launch
            && matches!(self.vm.status().state, VmState::Stopped | VmState::Error)
            && let Err(e) = self.vm.start().await
        {
            warn!(error = %e, "restart after GPU fault failed");
        }
        None
    }

    /// Ask for an orderly stop only. Do not use the normal stop timeout's kill path.
    async fn health_shutdown(&self, launch: u64) -> bool {
        if self.vm.launched_graphics().1 != launch {
            return false;
        }
        let mut button = None;
        if !self.request_guest_shutdown().await
            && self.vm.launched_graphics().1 == launch
            && let Ok(mut qmp) = QmpClient::connect(&self.vm.qmp_endpoint()).await
        {
            let _ = qmp.system_powerdown().await;
            button = Some(qmp);
        }
        for second in 0..90 {
            if self.vm.launched_graphics().1 != launch {
                return false;
            }
            if matches!(self.vm.status().state, VmState::Stopped | VmState::Error) {
                return true;
            }
            // macOS 15 and later ignore the power button; see `hold_shutdown_keys`.
            if second == 10
                && let Some(mut qmp) = button.take()
            {
                let _ = qmp.hold_shutdown_keys().await;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        warn!("macOS has not shut down. Check the guest before restarting");
        false
    }
}

/// Whether to stop QEMU after macOS ignored `asked` shutdown requests on a dead GPU. The
/// experimental macOS 27 build is only ever asked: a cut-off write there can cost the build.
fn force_stop_after(asked: u32, macos27: bool) -> bool {
    asked >= 3 && !macos27
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn the_user_is_told_once_that_macos_stands_still() {
        let status = |full: bool, failed: bool| -> VmStatusReport {
            serde_json::from_value(serde_json::json!({
                "vm_name": "t", "state": "Running", "backend": "QemuKvm", "vcpus": 2, "memory_mb": 1,
                "uptime_secs": 1, "pid": null, "disk_full": full, "hypervisor_failed": failed,
            }))
            .unwrap()
        };
        let runs = status(false, false);
        assert_eq!(newly_still(&runs, &runs), None);
        assert_eq!(newly_still(&runs, &status(true, false)), Some(StandsStill::DiskFull));
        assert_eq!(newly_still(&status(true, false), &status(true, false)), None);
        assert_eq!(newly_still(&status(true, false), &runs), None);
        assert_eq!(newly_still(&runs, &status(false, true)), Some(StandsStill::HypervisorFailed));
        assert_eq!(newly_still(&status(false, true), &status(false, true)), None);
    }

    #[test]
    fn a_hung_guest_is_stopped_only_after_three_requests() {
        assert!(!force_stop_after(1, false));
        assert!(!force_stop_after(2, false));
        assert!(force_stop_after(3, false));
        assert!(!force_stop_after(30, true));
    }
    #[test]
    fn scan_detects_buried_split_and_newer_faults() {
        let mut data = vec![0xff; 65530];
        data.extend_from_slice(b"(rt-device-lost)");
        data.resize(500_000, 0);
        let (offset, fault, _) = scan(Cursor::new(&data), 0).unwrap();
        assert_eq!(fault, GpuFault::DeviceLost);
        assert_eq!(scan(Cursor::new(&data), offset).unwrap().1, GpuFault::None);
        data.extend_from_slice(b"vkCreateInstance failed");
        assert_eq!(
            scan(Cursor::new(&data), offset + 5).unwrap().1,
            GpuFault::NoVulkan
        );
        assert_eq!(
            scan(Cursor::new(b"rt-refused-no-device"), offset)
                .unwrap()
                .1,
            GpuFault::BelowFloor
        );
    }

    #[test]
    fn scan_finds_a_driver_update_between_two_polls_and_a_later_fault() {
        let mut data = b"booting\nreims-vgpu WARN the graphics driver on this comp".to_vec();
        let (offset, _, updated) = scan(Cursor::new(&data), 0).unwrap();
        assert!(!updated);
        data.extend_from_slice(b"uter seems to have been updated while the VM ran\n");
        let (offset, fault, updated) = scan(Cursor::new(&data), offset).unwrap();
        assert!(updated);
        assert_eq!(fault, GpuFault::None);
        data.extend_from_slice(&[b'x'; 100]);
        data.extend_from_slice(b"(rt-device-lost)");
        let (_, fault, updated) = scan(Cursor::new(&data), offset).unwrap();
        assert_eq!((fault, updated), (GpuFault::DeviceLost, false));
    }

    #[test]
    fn memory_guard_needs_sustained_excess_and_pressure() {
        let mut guard = Pressure::default();
        assert!(!guard.observe(8192, &[(8192, 512)]));
        assert!(!guard.observe(8192, &[(13000, 512)]));
        assert!(!guard.observe(8192, &[(13000, 4096)]));
        assert!(!guard.observe(8192, &[(13000, 512)]));
        assert!(guard.observe(8192, &[(13000, 512)]));
        // A leak that Windows paged out: little is resident, but nothing is left to promise.
        let paged_out = [(5000, 6000), (30000, 300)];
        guard = Pressure::default();
        assert!(!guard.observe(8192, &paged_out));
        assert!(guard.observe(8192, &paged_out));
        // Both limits must be passed by the same measure.
        assert!(!guard.observe(8192, &[(5000, 300), (30000, 6000)]));
    }
}
