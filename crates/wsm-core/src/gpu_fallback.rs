//! Guest graphics choice and the automatic fallback from reims-vgpu to basic graphics.
//!
//! Adapted from WSM (https://github.com/mxhm11cr/WSM), Copyright 2026 mxhm11cr and WSM
//! contributors, Apache-2.0 (`src/wsm-runtime/include/wsm/graphics_fallback.hpp`: the QEMU log
//! markers and the "restart once, then switch" rule); modified for Orchard.
//!
//! reims-vgpu draws macOS on the host GPU through Vulkan. Two failures leave macOS without a
//! picture, and neither fixes itself: the GPU driver resets the Vulkan device (device lost,
//! mostly AMD integrated GPUs with little memory of their own), or the GPU lacks what reims-vgpu
//! needs (below the floor, QEMU exits at start). Basic graphics (VMware SVGA) draws without the
//! GPU: slower, but every app shows. Orchard switches by itself after a refusal at start or a
//! second device loss within a day, and records it in `gpu-fallback.json` in the data folder.
//! `wsm gpu reset` (or `[gpu] backend = "reims"`) goes back to the GPU.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::GpuBackendKind;

/// Graphics device the VM is started with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GraphicsChoice {
    /// `reims-graphics-pci`: Metal to Vulkan on the host GPU.
    Reims,
    /// VMware SVGA framebuffer, no host GPU use.
    Basic,
}

impl GraphicsChoice {
    pub fn label(self) -> &'static str {
        match self {
            GraphicsChoice::Reims => "reims-vgpu (GPU acceleration)",
            GraphicsChoice::Basic => "basic (vmware-svga)",
        }
    }
}

/// The result of the host GPU check that matters for the choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuFloor {
    /// Not checked (no Vulkan probe available in this process).
    Unknown,
    /// A GPU meets reims-vgpu's floor.
    Ok,
    /// No GPU meets it; the text says why.
    Below(String),
}

/// reims-vgpu's QEMU refuses Linux before 7.2, where huge guest pages reach the GPU malformed.
pub fn kernel_too_old(release: &str) -> bool {
    let mut v = release.trim().split(|c: char| !c.is_ascii_digit()).map(|n| n.parse::<u32>().ok());
    matches!((v.next().flatten(), v.next().flatten()), (Some(major), Some(minor)) if (major, minor) < (7, 2))
}

/// The running Linux kernel's release when [`kernel_too_old`]; `None` on other hosts.
pub fn refused_kernel() -> Option<String> {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    kernel_too_old(&release).then(|| release.trim().to_string())
}

/// What decided the graphics, for `wsm doctor` / `wsm gpu info` and the daemon log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicsDecision {
    pub choice: GraphicsChoice,
    pub reason: String,
}

/// Choose the graphics for the next start.
///
/// - `basic`: always basic.
/// - `reims`: reims-vgpu whenever it is installed (the GPU check and a recorded fallback are
///   only warnings).
/// - `auto`: reims-vgpu when installed, the GPU check did not fail, and no fallback is recorded.
pub fn choose_graphics(
    backend: GpuBackendKind,
    reims_installed: bool,
    floor: &GpuFloor,
    state: &GpuFallbackState,
) -> GraphicsDecision {
    choose_graphics_with(backend, reims_installed, floor, state, crate::locale::render)
}

/// Use the same decision for the daemon log and the localized CLI explanation.
pub fn choose_graphics_with(
    backend: GpuBackendKind,
    reims_installed: bool,
    floor: &GpuFloor,
    state: &GpuFallbackState,
    msg: crate::locale::FormatMessage,
) -> GraphicsDecision {
    let decide = |choice, reason: String| GraphicsDecision { choice, reason };
    match backend {
        GpuBackendKind::Basic => decide(GraphicsChoice::Basic, "[gpu] backend = \"basic\"".into()),
        _ if !reims_installed => decide(
            GraphicsChoice::Basic,
            msg("reims-vgpu is not installed (or the VM runs in WSL2)", &[]),
        ),
        GpuBackendKind::Reims => decide(
            GraphicsChoice::Reims,
            match floor {
                GpuFloor::Below(why) => {
                    msg("[gpu] backend = \"reims\" (forced; the GPU check failed: {})", &[why])
                }
                _ => "[gpu] backend = \"reims\"".into(),
            },
        ),
        GpuBackendKind::Auto => {
            if let Some(fb) = &state.fallback {
                decide(
                    GraphicsChoice::Basic,
                    msg(
                        "automatic fallback after {} (`wsm gpu reset` to try the GPU again)",
                        &[&fb.reason],
                    ),
                )
            } else if let GpuFloor::Below(why) = floor {
                decide(GraphicsChoice::Basic, msg("GPU check failed: {}", &[why]))
            } else {
                decide(GraphicsChoice::Reims, msg("GPU check passed", &[]))
            }
        }
    }
}

/// A GPU failure found in the QEMU log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuFault {
    None,
    /// The driver reset the Vulkan device; every window stays black until QEMU restarts.
    DeviceLost,
    /// The GPU lacks what reims-vgpu needs; QEMU exits at start.
    BelowFloor,
    /// No Vulkan driver at all.
    NoVulkan,
}

/// The newest GPU fault in a reims-vgpu QEMU log (a new log is written at every start).
pub fn gpu_fault_in_log(log: &str) -> GpuFault {
    let last = |needles: &[&str]| {
        needles
            .iter()
            .filter_map(|n| log.rfind(n))
            .max()
    };
    let lost = last(&["(rt-device-lost)", "rt's device is lost"]);
    let floor = last(&["rt-refused-no-device", "below the runtime's floor"]);
    let novk = last(&["Unable to find a Vulkan driver", "vkCreateInstance failed"]);
    let best = [lost, floor, novk].into_iter().flatten().max();
    match best {
        None => GpuFault::None,
        Some(b) if Some(b) == lost => GpuFault::DeviceLost,
        Some(b) if Some(b) == floor => GpuFault::BelowFloor,
        Some(_) => GpuFault::NoVulkan,
    }
}

/// Whether reims-vgpu warns in `log` that the host's graphics driver was updated under it. The
/// programs it starts to compile large shaders then load another driver than QEMU did, and fail
/// until QEMU is started again. Not a [`GpuFault`]: macOS goes on.
pub fn driver_updated_in_log(log: &str) -> bool {
    log.contains("the graphics driver on this computer seems ")
}

/// What to do after a fault. `losses` counts device losses within the last day, this one
/// included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuAction {
    Nothing,
    /// Restart the VM, still on the GPU.
    RestartOnGpu,
    /// Record the fallback and restart on basic graphics.
    UseBasic,
    /// The guest requires the GPU, so basic graphics would leave it unbootable.
    Shutdown,
    /// Nothing Orchard can fix (no Vulkan driver): the start error says what to install.
    TellUser,
}

pub fn gpu_action(fault: GpuFault, losses: u32) -> GpuAction {
    match fault {
        GpuFault::None => GpuAction::Nothing,
        GpuFault::DeviceLost if losses <= 1 => GpuAction::RestartOnGpu,
        GpuFault::DeviceLost | GpuFault::BelowFloor => GpuAction::UseBasic,
        GpuFault::NoVulkan => GpuAction::TellUser,
    }
}

/// A converted guest cannot use the SVGA fallback, including during first boot.
pub fn recovery_action(fault: GpuFault, losses: u32, needs_gpu: bool) -> GpuAction {
    if !needs_gpu {
        return gpu_action(fault, losses);
    }
    match fault {
        GpuFault::None => GpuAction::Nothing,
        GpuFault::DeviceLost if losses <= 3 => GpuAction::RestartOnGpu,
        _ => GpuAction::Shutdown,
    }
}

/// Device losses older than this no longer count toward the switch.
pub const LOSS_WINDOW_SECS: u64 = 24 * 3600;

/// A recorded switch to basic graphics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackRecord {
    /// `device-lost`, `below-floor`, or the GPU check text.
    pub reason: String,
    /// Unix time of the switch.
    pub since: u64,
}

/// `gpu-fallback.json`: device losses in the current window and the recorded fallback.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuFallbackState {
    pub device_losses: u32,
    pub last_loss: u64,
    pub recent_losses: Vec<u64>,
    pub fallback: Option<FallbackRecord>,
}

impl GpuFallbackState {
    pub fn default_path() -> PathBuf {
        crate::config::default_data_dir().join("gpu-fallback.json")
    }

    /// The state in `path`; empty when the file is missing or unreadable.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let json = serde_json::to_string_pretty(self)?;
        crate::config::write_file_atomically(path, json.as_bytes())
    }

    /// Count a device loss at `now` and return how many fell in the last day.
    pub fn record_loss(&mut self, now: u64) -> u32 {
        // Old state only recorded the last timestamp. Preserve its retry budget.
        if self.recent_losses.is_empty() && self.device_losses > 0 {
            self.recent_losses.resize(self.device_losses.min(4) as usize, self.last_loss);
        }
        self.recent_losses.retain(|&time| now.saturating_sub(time) <= LOSS_WINDOW_SECS);
        self.recent_losses.push(now);
        self.device_losses = self.recent_losses.len() as u32;
        self.last_loss = now;
        self.device_losses
    }

    pub fn record_fallback(&mut self, reason: &str, now: u64) {
        self.fallback = Some(FallbackRecord { reason: reason.to_string(), since: now });
    }

    /// Forget the fallback and the loss count (`wsm gpu reset`).
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fallen_back() -> GpuFallbackState {
        let mut s = GpuFallbackState::default();
        s.record_fallback("device-lost", 100);
        s
    }

    #[test]
    fn backend_choice() {
        let none = GpuFallbackState::default();
        let below = GpuFloor::Below("Vulkan 1.2 < 1.3".into());
        let c = |b, inst, f: &GpuFloor, s: &GpuFallbackState| choose_graphics(b, inst, f, s).choice;
        use GraphicsChoice::*;
        use GpuBackendKind as K;
        // basic always wins
        assert_eq!(c(K::Basic, true, &GpuFloor::Ok, &none), Basic);
        // nothing to use without reims-vgpu
        assert_eq!(c(K::Reims, false, &GpuFloor::Ok, &none), Basic);
        assert_eq!(c(K::Auto, false, &GpuFloor::Ok, &none), Basic);
        // auto: GPU check and recorded fallback decide
        assert_eq!(c(K::Auto, true, &GpuFloor::Ok, &none), Reims);
        assert_eq!(c(K::Auto, true, &GpuFloor::Unknown, &none), Reims);
        assert_eq!(c(K::Auto, true, &below, &none), Basic);
        assert_eq!(c(K::Auto, true, &GpuFloor::Ok, &fallen_back()), Basic);
        // reims: forced, even below the floor or after a fallback
        assert_eq!(c(K::Reims, true, &below, &fallen_back()), Reims);
        let d = choose_graphics(K::Reims, true, &below, &none);
        assert!(d.reason.contains("forced"), "{}", d.reason);
    }

    #[test]
    fn knows_kernels_reims_vgpu_refuses() {
        assert!(kernel_too_old("6.6.87.2-microsoft-standard-WSL2"));
        assert!(kernel_too_old("7.1.9-arch1-1\n"));
        assert!(!kernel_too_old("7.2.0"));
        assert!(!kernel_too_old("8.0-rc1"));
        assert!(!kernel_too_old("unknown"));
    }

    #[test]
    fn finds_the_newest_fault_in_the_log() {
        assert_eq!(gpu_fault_in_log("booting\nall good\n"), GpuFault::None);
        assert_eq!(
            gpu_fault_in_log("x (rt-device-lost) y"),
            GpuFault::DeviceLost
        );
        assert_eq!(
            gpu_fault_in_log("rt-refused-no-device: shaderInt64 missing"),
            GpuFault::BelowFloor
        );
        assert_eq!(
            gpu_fault_in_log("(rt-device-lost)\nlater: Unable to find a Vulkan driver"),
            GpuFault::NoVulkan
        );
        assert_eq!(
            gpu_fault_in_log("vkCreateInstance failed\n... rt's device is lost"),
            GpuFault::DeviceLost
        );
    }

    #[test]
    fn finds_the_warning_about_an_updated_driver() {
        assert!(driver_updated_in_log(
            "2026-12-28T10:00:00Z reims-vgpu WARN stage: the graphics driver on this computer seems to have been \
             updated while the VM ran\n"
        ));
        assert!(!driver_updated_in_log("reims-vgpu INFO: graphics driver 591.44\n(rt-device-lost)\n"));
        let log = "the graphics driver on this computer seems to have been updated";
        assert_eq!(gpu_fault_in_log(log), GpuFault::None);
    }

    #[test]
    fn macos27_never_restarts_on_svga() {
        for count in 1..=3 {
            assert_eq!(recovery_action(GpuFault::DeviceLost, count, true), GpuAction::RestartOnGpu);
        }
        for fault in [GpuFault::DeviceLost, GpuFault::BelowFloor, GpuFault::NoVulkan] {
            assert_eq!(recovery_action(fault, 4, true), GpuAction::Shutdown);
        }
        assert_eq!(recovery_action(GpuFault::DeviceLost, 2, false), GpuAction::UseBasic);
    }

    #[test]
    fn restart_once_then_switch() {
        assert_eq!(gpu_action(GpuFault::None, 5), GpuAction::Nothing);
        assert_eq!(gpu_action(GpuFault::DeviceLost, 1), GpuAction::RestartOnGpu);
        assert_eq!(gpu_action(GpuFault::DeviceLost, 2), GpuAction::UseBasic);
        assert_eq!(gpu_action(GpuFault::BelowFloor, 0), GpuAction::UseBasic);
        assert_eq!(gpu_action(GpuFault::NoVulkan, 0), GpuAction::TellUser);
    }

    #[test]
    fn losses_older_than_a_day_do_not_count() {
        let mut s = GpuFallbackState::default();
        assert_eq!(s.record_loss(1_000), 1);
        assert_eq!(s.record_loss(1_000 + 3600), 2);
        assert_eq!(s.record_loss(1_000 + LOSS_WINDOW_SECS + 1), 2);
        assert_eq!(s.record_loss(1_000 + LOSS_WINDOW_SECS * 2 + 2), 1);
    }

    #[test]
    fn state_file_round_trips_and_tolerates_garbage() {
        let dir = std::env::temp_dir().join(format!("wsm-gpu-state-{}", std::process::id()));
        let path = dir.join("gpu-fallback.json");
        let mut s = GpuFallbackState::default();
        s.record_loss(5);
        s.record_fallback("below-floor", 6);
        s.save(&path).unwrap();
        assert_eq!(GpuFallbackState::load(&path), s);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(GpuFallbackState::load(&path), GpuFallbackState::default());
        s.clear();
        assert_eq!(s, GpuFallbackState::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
