//! # wsm-gpu
//!
//! High-performance, multi-threaded Metal-to-Vulkan virtual GPU engine:
//! - MSL (Metal Shading Language) -> SPIR-V 1.5 binary translator & validator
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
