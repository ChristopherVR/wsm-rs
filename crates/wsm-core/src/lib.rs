//! # wsm-core
//!
//! Core configuration, Windows/Linux host capability detection, lock-free performance
//! telemetry, and zero-copy shared-memory ring buffer transport for WSM-RS.

pub mod capabilities;
pub mod config;
pub mod firmware_vars;
pub mod gpu_fallback;
pub mod locale;
pub mod ports;
pub mod preflight;
pub mod setup_state;
pub mod shm;
pub mod smc_key;
pub mod telemetry;
pub mod wsl;

pub use capabilities::{HostCapabilities, HostOs, HypervisorKind, detect_host_capabilities};
pub use config::{
    DiskBus,
    AudioConfig, CompositorConfig, DevicesConfig, GpuBackendKind, GpuConfig, KeyboardRemapMode,
    AirDropAccept, AirDropConfig, AppleIdConfig, AutomountConfig, DaemonConfig, GuestConfig, InputConfig, InteropConfig, NetworkMode, QmpEndpoint,
    SharedFolderConfig, VmConfig, WsmConfig, create_private_dir, default_config_path,
    default_data_dir, qemu_path,
};
pub use shm::{ShmError, ShmSurfaceRing};
pub use telemetry::{LatencySummary, TelemetrySnapshot, WsmTelemetry};
