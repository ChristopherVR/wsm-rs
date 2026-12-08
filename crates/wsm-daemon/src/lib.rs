//! # wsm-daemon
//!
//! Multi-threaded async host daemon (`wsmd`) that orchestrates:
//! - Hypervisor VM lifecycle (Windows WHPX, Linux KVM, or in-process Simulator)
//! - Multiplexed `wsm-proto` guest transport
//! - Metal-to-Vulkan vGPU worker engine (`wsm-gpu`)
//! - Seamless desktop window compositor (`wsm-compositor`)
//! - Clipboard, Audio, Filesystem, and Shortcut integration (`wsm-integration`)
//! - Control-plane JSON-line RPC server for `wsm` CLI

pub mod control;
pub mod service;

pub use control::{DaemonRequest, DaemonResponse, send_daemon_request};
pub use service::WsmDaemon;
