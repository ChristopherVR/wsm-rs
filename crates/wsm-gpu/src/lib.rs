//! # wsm-gpu
//!
//! Host-side GPU utilities for Orchard. Metal shaders inside macOS run on the third-party
//! `reims-vgpu` QEMU device, not on this crate.
//! - MSL (Metal Shading Language) binding reflection plus SPIR-V 1.5 module scaffolding
//!   (header, entry point, and decorated bindings; shader bodies are not translated)
//! - Concurrent SHA-256 content-addressed shader & pipeline cache (in-memory + disk)
//! - Parallel 64x64 dirty-tile framebuffer diffing & compositing (`rayon`)
//! - Dynamic Vulkan loader probe (`vulkan-1.dll` / `libvulkan.so.1`) with software fallback
//! - Dedicated multi-threaded vGPU command buffer worker pool

pub mod msl_to_spirv;
pub mod shader_cache;
pub mod tile_engine;
pub mod vgpu_worker;
pub mod vulkan_probe;

pub use msl_to_spirv::{MslBinding, MslShaderReflection, SpirvModule, translate_msl_to_spirv};
pub use shader_cache::{ShaderCache, ShaderCacheStats};
pub use tile_engine::{DirtyTileDiffStats, FramebufferSurface, TileCompositorEngine};
pub use vgpu_worker::{VgpuEngine, VgpuStats};
pub use vulkan_probe::{VulkanProbeInfo, probe_vulkan};
