use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use wsm_core::GpuConfig;
use wsm_proto::{GpuCommand, GpuMessage, PixelFormat};

use crate::shader_cache::{ShaderCache, ShaderCacheStats};
use crate::vulkan_probe::{VulkanProbeInfo, probe_vulkan};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VgpuStats {
    pub vulkan: VulkanProbeInfo,
    pub shader_cache: ShaderCacheStats,
    pub active_buffers: usize,
    pub active_textures: usize,
    pub command_buffers_executed: u64,
    pub draw_calls_executed: u64,
    pub compute_dispatches_executed: u64,
}

#[derive(Debug, Clone)]
struct GpuBuffer {
    data: Vec<u8>,
    _usage_flags: u32,
}

#[derive(Debug, Clone)]
struct GpuTexture {
    _width: u32,
    _height: u32,
    _format: PixelFormat,
    pixels: Vec<u8>,
}

/// Multi-threaded Metal-to-Vulkan virtual GPU command processor.
pub struct VgpuEngine {
    vulkan: VulkanProbeInfo,
    shader_cache: Arc<ShaderCache>,
    buffers: DashMap<u64, GpuBuffer>,
    textures: DashMap<u64, GpuTexture>,
    cmd_buffers_executed: AtomicU64,
    draw_calls_executed: AtomicU64,
    compute_dispatches_executed: AtomicU64,
}

impl VgpuEngine {
    pub fn new(config: &GpuConfig) -> Self {
        let vulkan = probe_vulkan();
        let shader_cache = Arc::new(ShaderCache::new(
            config.shader_worker_threads,
            config.max_shader_cache_entries,
            Some(config.shader_cache_dir.clone()),
        ));

        Self {
            vulkan,
            shader_cache,
            buffers: DashMap::new(),
            textures: DashMap::new(),
            cmd_buffers_executed: AtomicU64::new(0),
            draw_calls_executed: AtomicU64::new(0),
            compute_dispatches_executed: AtomicU64::new(0),
        }
    }

    /// The host Vulkan probe taken when the engine started.
    pub fn vulkan(&self) -> &VulkanProbeInfo {
        &self.vulkan
    }

    pub fn shader_cache(&self) -> &Arc<ShaderCache> {
        &self.shader_cache
    }

    /// Process a single incoming `GpuMessage` from the macOS guest Metal driver shim,
    /// returning an optional response message (e.g., `ShaderModuleReady` or `FenceSignaled`).
    pub fn handle_message(&self, msg: GpuMessage) -> Option<GpuMessage> {
        match msg {
            GpuMessage::CreateShaderModule {
                module_id,
                stage,
                entry_point,
                msl_source,
            } => match self
                .shader_cache
                .get_or_compile(stage, &entry_point, &msl_source)
            {
                Ok((spv, cache_hit, compile_time_us)) => Some(GpuMessage::ShaderModuleReady {
                    module_id,
                    success: true,
                    spirv_word_count: spv.words.len() as u32,
                    cache_hit,
                    compile_time_us,
                    error: None,
                }),
                Err(e) => Some(GpuMessage::ShaderModuleReady {
                    module_id,
                    success: false,
                    spirv_word_count: 0,
                    cache_hit: false,
                    compile_time_us: 0,
                    error: Some(e.to_string()),
                }),
            },
            GpuMessage::CreateBuffer {
                buffer_id,
                size,
                usage_flags,
            } => {
                self.buffers.insert(
                    buffer_id,
                    GpuBuffer {
                        data: vec![0u8; size as usize],
                        _usage_flags: usage_flags,
                    },
                );
                None
            }
            GpuMessage::UploadBuffer {
                buffer_id,
                offset,
                data,
            } => {
                if let Some(mut buf) = self.buffers.get_mut(&buffer_id) {
                    let start = offset as usize;
                    let end = start.saturating_add(data.len()).min(buf.data.len());
                    if start < end {
                        buf.data[start..end].copy_from_slice(&data[..end - start]);
                    }
                }
                None
            }
            GpuMessage::CreateTexture {
                texture_id,
                width,
                height,
                format,
                ..
            } => {
                self.textures.insert(
                    texture_id,
                    GpuTexture {
                        _width: width,
                        _height: height,
                        _format: format,
                        pixels: vec![0u8; (width as usize) * (height as usize) * 4],
                    },
                );
                None
            }
            GpuMessage::SubmitCommandBuffer {
                commands,
                signal_fence,
                ..
            } => {
                let start = Instant::now();
                for cmd in commands {
                    self.execute_command(cmd);
                }
                self.cmd_buffers_executed.fetch_add(1, Ordering::Relaxed);
                Some(GpuMessage::FenceSignaled {
                    fence_id: signal_fence,
                    gpu_time_us: start.elapsed().as_micros() as u64,
                })
            }
            GpuMessage::DestroyResource { resource_id } => {
                self.buffers.remove(&resource_id);
                self.textures.remove(&resource_id);
                None
            }
            GpuMessage::ShaderModuleReady { .. } | GpuMessage::FenceSignaled { .. } => None,
        }
    }

    fn execute_command(&self, cmd: GpuCommand) {
        match cmd {
            GpuCommand::BeginRenderPass {
                target_texture_id,
                clear_color,
            } => {
                if let Some(mut tex) = self.textures.get_mut(&target_texture_id) {
                    let r = (clear_color[0].clamp(0.0, 1.0) * 255.0) as u8;
                    let g = (clear_color[1].clamp(0.0, 1.0) * 255.0) as u8;
                    let b = (clear_color[2].clamp(0.0, 1.0) * 255.0) as u8;
                    let a = (clear_color[3].clamp(0.0, 1.0) * 255.0) as u8;
                    for px in tex.pixels.as_chunks_mut::<4>().0 {
                        px[0] = b;
                        px[1] = g;
                        px[2] = r;
                        px[3] = a;
                    }
                }
            }
            GpuCommand::Draw { .. } => {
                self.draw_calls_executed.fetch_add(1, Ordering::Relaxed);
            }
            GpuCommand::DispatchCompute { .. } => {
                self.compute_dispatches_executed
                    .fetch_add(1, Ordering::Relaxed);
            }
            GpuCommand::CopyBufferToTexture {
                buffer_id,
                texture_id,
                width,
                height,
            } => {
                if let (Some(buf), Some(mut tex)) =
                    (self.buffers.get(&buffer_id), self.textures.get_mut(&texture_id))
                {
                    let len = ((width as usize) * (height as usize) * 4)
                        .min(buf.data.len())
                        .min(tex.pixels.len());
                    tex.pixels[..len].copy_from_slice(&buf.data[..len]);
                }
            }
            GpuCommand::BindPipeline { .. }
            | GpuCommand::BindVertexBuffer { .. }
            | GpuCommand::EndRenderPass
            | GpuCommand::PresentToWindow { .. } => {}
        }
    }

    pub fn stats(&self) -> VgpuStats {
        VgpuStats {
            vulkan: self.vulkan.clone(),
            shader_cache: self.shader_cache.stats(),
            active_buffers: self.buffers.len(),
            active_textures: self.textures.len(),
            command_buffers_executed: self.cmd_buffers_executed.load(Ordering::Relaxed),
            draw_calls_executed: self.draw_calls_executed.load(Ordering::Relaxed),
            compute_dispatches_executed: self.compute_dispatches_executed.load(Ordering::Relaxed),
        }
    }
}
