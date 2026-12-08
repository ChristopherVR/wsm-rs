use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};
use tracing::{info, warn};
use wsm_core::{HostCapabilities, WsmConfig};

use crate::qemu::{
    QemuCommandSpec, build_macos_qemu_command, build_macos_qemu_command_with_display,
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
}

struct InnerState {
    state: VmState,
    backend: VmBackendKind,
    started_at: Option<Instant>,
    child: Option<Child>,
    last_command: Option<QemuCommandSpec>,
}

/// Thread-safe VM lifecycle manager orchestrating QEMU (WHPX/KVM) or the in-process simulator.
pub struct VmLifecycleManager {
    config: WsmConfig,
    caps: HostCapabilities,
    inner: Arc<RwLock<InnerState>>,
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
            })),
        }
    }

    pub fn preview_qemu_command(&self) -> QemuCommandSpec {
        build_macos_qemu_command(&self.config, self.caps.os, self.caps.hypervisor)
    }

    pub fn status(&self) -> VmStatusReport {
        let guard = self.inner.read();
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
        }
    }

    pub async fn start(&self) -> Result<()> {
        self.start_with_display(false).await
    }

    pub async fn start_with_display(&self, gui: bool) -> Result<()> {
        let mut resume_paused = false;
        let backend = {
            let mut guard = self.inner.write();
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
            }
            guard.backend
        };

        if resume_paused {
            return self.resume().await;
        }

        if backend == VmBackendKind::InProcessSimulator {
            let mut guard = self.inner.write();
            guard.state = VmState::Running;
            guard.started_at = Some(Instant::now());
            info!(vm = %self.config.vm.name, "started in-process macOS simulator backend");
            return Ok(());
        }

        let spec = build_macos_qemu_command_with_display(
            &self.config,
            self.caps.os,
            self.caps.hypervisor,
            gui,
        );

        let child = if backend == VmBackendKind::QemuWslKvm {
            // Enable kvm.ignore_msrs=1 and grant /dev/kvm access so normal WSL user can run QEMU + WSLg GUI
            let _ = Command::new("wsl")
                .args([
                    "-u",
                    "root",
                    "bash",
                    "-c",
                    "echo 1 > /sys/module/kvm/parameters/ignore_msrs; chmod 666 /dev/kvm; pkill -9 qemu-system-x86_64 2>/dev/null || true",
                ])
                .status()
                .await;

            // Launch as normal WSL user with WSLg display env vars so `-display gtk` renders natively on Windows 11
            let mut wsl_args = vec![
                "-e".to_string(),
                "env".to_string(),
                "DISPLAY=:0".to_string(),
                "WAYLAND_DISPLAY=wayland-0".to_string(),
                "XDG_RUNTIME_DIR=/mnt/wslg/runtime-dir".to_string(),
                "GDK_BACKEND=x11".to_string(),
                "qemu-system-x86_64".to_string(),
            ];
            wsl_args.extend(spec.args.clone());
            info!(gui, "spawning QEMU macOS guest via WSL2 hardware KVM (/dev/kvm + WSLg)");
            Command::new("wsl")
                .args(&wsl_args)
                .kill_on_drop(true)
                .spawn()
                .context("failed to spawn QEMU inside WSL2 KVM")?
        } else {
            if !spec.binary.exists() && self.caps.qemu_path.is_none() {
                let mut guard = self.inner.write();
                guard.state = VmState::Error;
                bail!(
                    "QEMU binary '{}' not found. Install QEMU or use the all-in-one bundle.",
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
            let log_dir = wsm_core::default_data_dir().join("logs");
            let _ = std::fs::create_dir_all(&log_dir);
            let log_path = log_dir.join("qemu.log");
            let mut cmd = Command::new(&binary);
            cmd.args(&spec.args)
                .env("REIMS_VGPU_WINDOW", if gui { "1" } else { "0" })
                .env("REIMS_VGPU_LOG", "info")
                .kill_on_drop(true);
            if let Ok(file) = std::fs::File::create(&log_path) {
                if let Ok(err_file) = file.try_clone() {
                    cmd.stdout(std::process::Stdio::from(file));
                    cmd.stderr(std::process::Stdio::from(err_file));
                }
            }
            info!(binary = %binary.display(), gui, log = %log_path.display(), "spawning native QEMU macOS guest");
            cmd.spawn()
                .with_context(|| format!("failed to spawn QEMU binary {}", binary.display()))?
        };

        let mut guard = self.inner.write();
        guard.child = Some(child);
        guard.last_command = Some(spec);
        guard.started_at = Some(Instant::now());
        guard.state = VmState::Running;
        drop(guard);

        // Automatically press Enter past OpenCore's picker after 7s so users never touch a bootloader
        let qmp_addr = self.config.daemon.qmp_addr.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(7)).await;
            if let Ok(mut qmp) = QmpClient::connect(&qmp_addr).await {
                let _ = qmp.send_key("ret").await;
            }
        });

        Ok(())
    }

    pub async fn pause(&self) -> Result<()> {
        let backend = self.inner.read().backend;
        if backend != VmBackendKind::InProcessSimulator {
            if let Ok(mut qmp) = QmpClient::connect(&self.config.daemon.qmp_addr).await {
                qmp.pause_vm().await?;
                let _ = qmp.set_balloon_mb(self.config.vm.balloon_min_mb).await;
            } else {
                warn!("QMP unavailable during pause; updating local state only");
            }
        }
        self.inner.write().state = VmState::Paused;
        info!(vm = %self.config.vm.name, "VM paused for idle power savings");
        Ok(())
    }

    pub async fn resume(&self) -> Result<()> {
        let backend = self.inner.read().backend;
        if backend != VmBackendKind::InProcessSimulator {
            if let Ok(mut qmp) = QmpClient::connect(&self.config.daemon.qmp_addr).await {
                let _ = qmp.set_balloon_mb(self.config.vm.memory_mb).await;
                qmp.resume_vm().await?;
            }
        }
        self.inner.write().state = VmState::Running;
        info!(vm = %self.config.vm.name, "VM resumed");
        Ok(())
    }

    pub async fn stop(&self, force: bool) -> Result<()> {
        let backend = {
            let mut guard = self.inner.write();
            if guard.state == VmState::Stopped {
                return Ok(());
            }
            guard.state = VmState::Stopping;
            guard.backend
        };

        if backend != VmBackendKind::InProcessSimulator {
            if let Ok(mut qmp) = QmpClient::connect(&self.config.daemon.qmp_addr).await {
                if force {
                    let _ = qmp.quit().await;
                } else {
                    let _ = qmp.system_powerdown().await;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            let child = self.inner.write().child.take();
            if let Some(mut c) = child {
                let _ = c.kill().await;
            }
        }

        let mut guard = self.inner.write();
        guard.state = VmState::Stopped;
        guard.started_at = None;
        info!(vm = %self.config.vm.name, "VM stopped");
        Ok(())
    }
}
