//! # wsm-compositor
//!
//! Seamless cross-platform window compositor that maps individual macOS application windows
//! onto native Windows (Win32/DWM) and Linux (Wayland/X11) desktop windows, plus a smart
//! keyboard & gesture input router.

pub mod backend;
pub mod keymap;
pub mod registry;

pub use backend::{HeadlessCompositor, PlatformCompositor, create_platform_compositor};
pub use keymap::{
    InputRouter, linux_evdev_to_macos_vk, remap_modifiers_for_bundle, windows_vk_to_macos_vk,
};
pub use registry::{CompositorManager, RemoteWindowSnapshot, WindowSummary};
