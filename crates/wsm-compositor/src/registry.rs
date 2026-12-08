use std::sync::Arc;

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use tracing::debug;
use wsm_core::WsmTelemetry;
use wsm_gpu::FramebufferSurface;
use wsm_proto::{CompositorMessage, PixelFormat, Rect, WindowId, WindowKind, WindowState};

use crate::backend::PlatformCompositor;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowSummary {
    pub window_id: WindowId,
    pub pid: u32,
    pub bundle_id: String,
    pub title: String,
    pub bounds: Rect,
    pub state: WindowState,
    pub focused: bool,
    pub frames_presented: u64,
}

#[derive(Debug, Clone)]
pub struct RemoteWindowSnapshot {
    pub summary: WindowSummary,
    pub width: u32,
    pub height: u32,
    pub surface_bytes_len: usize,
}

struct ManagedWindow {
    pid: u32,
    bundle_id: String,
    title: String,
    bounds: Rect,
    scale_factor: f32,
    _kind: WindowKind,
    state: WindowState,
    focused: bool,
    frames_presented: u64,
    surface: FramebufferSurface,
}

/// Concurrent seamless window registry bridging guest compositor events to the host OS backend.
pub struct CompositorManager {
    windows: DashMap<WindowId, ManagedWindow>,
    backend: Arc<dyn PlatformCompositor>,
    telemetry: Arc<WsmTelemetry>,
    tile_size: u32,
}

impl CompositorManager {
    pub fn new(
        backend: Arc<dyn PlatformCompositor>,
        telemetry: Arc<WsmTelemetry>,
        tile_size: u32,
    ) -> Self {
        Self {
            windows: DashMap::new(),
            backend,
            telemetry,
            tile_size,
        }
    }

    pub fn handle_message(&self, msg: CompositorMessage) {
        match msg {
            CompositorMessage::WindowCreated {
                window_id,
                pid,
                bundle_id,
                title,
                bounds,
                scale_factor,
                kind,
                ..
            } => {
                let surface = FramebufferSurface::new(
                    bounds.width.max(1),
                    bounds.height.max(1),
                    PixelFormat::Bgra8Unorm,
                    self.tile_size,
                );
                self.windows.insert(
                    window_id,
                    ManagedWindow {
                        pid,
                        bundle_id: bundle_id.clone(),
                        title: title.clone(),
                        bounds,
                        scale_factor,
                        _kind: kind,
                        state: WindowState::Normal,
                        focused: true,
                        frames_presented: 0,
                        surface,
                    },
                );
                let _ = self
                    .backend
                    .create_window(window_id, &bundle_id, &title, bounds, kind);
                debug!(window_id, %bundle_id, %title, "seamless macOS window created");
            }
            CompositorMessage::WindowDestroyed { window_id } => {
                self.windows.remove(&window_id);
                let _ = self.backend.destroy_window(window_id);
            }
            CompositorMessage::WindowTitleChanged { window_id, title } => {
                if let Some(mut w) = self.windows.get_mut(&window_id) {
                    w.title = title.clone();
                }
                let _ = self.backend.set_title(window_id, &title);
            }
            CompositorMessage::WindowGeometryChanged {
                window_id,
                bounds,
                scale_factor,
            } => {
                if let Some(mut w) = self.windows.get_mut(&window_id) {
                    w.bounds = bounds;
                    w.scale_factor = scale_factor;
                    w.surface.resize(bounds.width.max(1), bounds.height.max(1));
                }
                let _ = self.backend.set_bounds(window_id, bounds);
            }
            CompositorMessage::WindowStateChanged { window_id, state } => {
                if let Some(mut w) = self.windows.get_mut(&window_id) {
                    w.state = state;
                }
            }
            CompositorMessage::WindowFocusChanged { window_id, focused } => {
                if let Some(mut w) = self.windows.get_mut(&window_id) {
                    w.focused = focused;
                }
            }
            CompositorMessage::SurfaceTilesCommit {
                window_id,
                surface_width,
                surface_height,
                tiles,
                ..
            } => {
                let tile_count = tiles.len() as u64;
                if let Some(mut w) = self.windows.get_mut(&window_id) {
                    w.surface.resize(surface_width.max(1), surface_height.max(1));
                    w.surface.apply_tiles(&tiles);
                    w.frames_presented += 1;
                    let _ = self.backend.present_surface(
                        window_id,
                        w.surface.width,
                        w.surface.height,
                        &w.surface.pixels,
                    );
                }
                self.telemetry
                    .tiles_decoded
                    .fetch_add(tile_count, std::sync::atomic::Ordering::Relaxed);
                self.telemetry.record_frame_latency_us(120);
            }
            CompositorMessage::WindowIconUpdated { .. }
            | CompositorMessage::SurfaceShmCommit { .. }
            | CompositorMessage::HostWindowAction { .. } => {}
        }
    }

    pub fn list_windows(&self) -> Vec<WindowSummary> {
        self.windows
            .iter()
            .map(|entry| {
                let id = *entry.key();
                let w = entry.value();
                WindowSummary {
                    window_id: id,
                    pid: w.pid,
                    bundle_id: w.bundle_id.clone(),
                    title: w.title.clone(),
                    bounds: w.bounds,
                    state: w.state,
                    focused: w.focused,
                    frames_presented: w.frames_presented,
                }
            })
            .collect()
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    pub fn snapshot_window(&self, window_id: WindowId) -> Option<RemoteWindowSnapshot> {
        self.windows.get(&window_id).map(|w| RemoteWindowSnapshot {
            summary: WindowSummary {
                window_id,
                pid: w.pid,
                bundle_id: w.bundle_id.clone(),
                title: w.title.clone(),
                bounds: w.bounds,
                state: w.state,
                focused: w.focused,
                frames_presented: w.frames_presented,
            },
            width: w.surface.width,
            height: w.surface.height,
            surface_bytes_len: w.surface.pixels.len(),
        })
    }
}
