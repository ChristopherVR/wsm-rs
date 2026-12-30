//! # wsm-hypervisor
//!
//! Cross-platform hypervisor orchestration for running macOS guests on:
//! - **Windows**: Windows Hypervisor Platform (`WHPX`) via QEMU + OpenCore + OVMF
//! - **Linux**: Kernel-based Virtual Machine (`KVM`) via QEMU + OpenCore + OVMF + vhost-vsock / virtio-fs
//! - **Simulator**: Lightweight in-process virtual backend for fast testing and benchmarking

pub mod keys;
pub mod lifecycle;
pub mod memory;
mod oom;
pub mod qemu;
pub mod qcow2;
pub mod qmp;
pub mod usb;

pub use lifecycle::{StopOutcome, VmBackendKind, VmLifecycleManager, VmState, VmStatusReport};
pub use qemu::{
    QemuCommandSpec, build_macos_qemu_command, build_macos_qemu_command_with_display,
    build_macos_qemu_command_with_graphics, configured_graphics, reims_runtime_installed,
    windows_path_to_wsl,
};
pub use qmp::{BlockingQmp, Held, QmpClient, QmpError};
