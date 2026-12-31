//! # wsm-daemon
//!
//! Multi-threaded async host daemon (`wsmd`) that orchestrates:
//! - Hypervisor VM lifecycle (Windows WHPX, Linux KVM, or in-process Simulator)
//! - Multiplexed `wsm-proto` guest transport
//! - Metal-to-Vulkan vGPU worker engine (`wsm-gpu`)
//! - Seamless desktop window compositor (`wsm-compositor`)
//! - Clipboard, Audio, Filesystem, and Shortcut integration (`wsm-integration`)
//! - Control-plane JSON-line RPC server for `wsm` CLI

pub mod airdrop;
pub mod audio_bridge;
pub mod control;
pub mod host_bridge;
pub mod host_desktop;
pub mod service;
pub mod session_end;

pub use control::{
    ControlAuth, DaemonRequest, DaemonResponse, Rejection, control_token_path, load_or_create_control_token,
    request_line, send_daemon_request,
};
pub use host_bridge::{
    HostBridgeConfig, HostBridgeHandle, ROOTS_TTL, RootsProvider, serve_host_bridge,
    start_host_bridge,
};
pub use service::{StandsStill, UserNotices, WsmDaemon};
