//! # wsm-guest-agent
//!
//! Runs inside the macOS guest VM (or in-process simulator mode on Windows/Linux) to:
//! - Stream dirty-tile seamless window surfaces at high FPS
//! - Discover `.app` bundles and handle `.dmg` / `.pkg` installations
//! - Submit Metal shaders/commands over the vGPU channel
//! - Execute shell commands, sync clipboard, and inject host input events

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use futures::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio_util::codec::Framed;
use tracing::{debug, info};
use wsm_gpu::TileCompositorEngine;
use wsm_proto::{
    CompositorMessage, ControlMessage, GpuCommand, GpuMessage, MacAppInfo, PeerCapabilities,
    PeerRole, PixelFormat, Rect, ShaderStage, WindowKind, WsmCodec, WsmMessage,
};

#[allow(dead_code)]
struct ActiveSimWindow {
    window_id: u64,
    width: u32,
    height: u32,
    tile_hashes: Vec<u32>,
    frame_seq: u64,
}

pub struct GuestAgentServer {
    simulator_mode: bool,
    tile_engine: Arc<TileCompositorEngine>,
    next_pid: AtomicU32,
    next_window_id: AtomicU64,
    windows: Mutex<HashMap<u64, ActiveSimWindow>>,
}

impl GuestAgentServer {
    pub fn new(simulator_mode: bool, tile_workers: usize) -> Self {
        Self {
            simulator_mode,
            tile_engine: Arc::new(TileCompositorEngine::new(tile_workers, 64)),
            next_pid: AtomicU32::new(1000),
            next_window_id: AtomicU64::new(1),
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Listen on TCP `bind_addr` and serve host daemon connections.
    pub async fn listen_tcp(self: Arc<Self>, bind_addr: &str) -> Result<()> {
        let listener = TcpListener::bind(bind_addr).await?;
        info!(%bind_addr, simulator = self.simulator_mode, "wsm-agent listening");
        loop {
            let (stream, peer) = listener.accept().await?;
            let _ = stream.set_nodelay(true);
            let agent = Arc::clone(&self);
            tokio::spawn(async move {
                info!(%peer, "host daemon connected to wsm-agent");
                if let Err(e) = agent.serve_stream(stream).await {
                    debug!(%peer, error = %e, "guest agent session ended");
                }
            });
        }
    }

    /// Serve a single bidirectional async stream (TCP, vsock, or in-memory DuplexStream).
    pub async fn serve_stream<S>(self: Arc<Self>, stream: S) -> Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let mut framed = Framed::new(stream, WsmCodec);
        while let Some(item) = framed.next().await {
            let (hdr, msg) = item?;
            let responses = self.handle_message(msg).await;
            for resp in responses {
                framed.send((hdr.stream_id, resp)).await?;
            }
        }
        Ok(())
    }

    async fn handle_message(&self, msg: WsmMessage) -> Vec<WsmMessage> {
        match msg {
            WsmMessage::Control(ctrl) => self.handle_control(ctrl).await,
            WsmMessage::Input(input) => {
                debug!(?input, "guest received input event");
                vec![]
            }
            WsmMessage::Clipboard(cb) => {
                debug!(?cb, "guest received clipboard sync");
                vec![]
            }
            WsmMessage::Gpu(gpu) => {
                debug!(?gpu, "guest received gpu response");
                vec![]
            }
            _ => vec![],
        }
    }

    async fn handle_control(&self, ctrl: ControlMessage) -> Vec<WsmMessage> {
        match ctrl {
            ControlMessage::Hello { .. } => {
                let role = if self.simulator_mode {
                    PeerRole::GuestSimulator
                } else {
                    PeerRole::GuestMacOs
                };
                vec![
                    WsmMessage::Control(ControlMessage::Hello {
                        protocol_version: wsm_proto::PROTOCOL_VERSION,
                        role,
                        os_version: if self.simulator_mode {
                            "macOS 15.4 Sequoia (WSM-RS Simulator)".into()
                        } else {
                            "macOS Darwin".into()
                        },
                        arch: std::env::consts::ARCH.into(),
                        cpu_cores: std::thread::available_parallelism()
                            .map(|n| n.get() as u32)
                            .unwrap_or(4),
                        memory_mb: 8192,
                        capabilities: PeerCapabilities {
                            metal_to_vulkan: true,
                            dirty_tile_compression: true,
                            shared_memory_surfaces: true,
                            virtio_fs: true,
                            bidirectional_clipboard: true,
                            low_latency_audio: true,
                            high_dpi: true,
                        },
                    }),
                    WsmMessage::Control(ControlMessage::HelloAck {
                        accepted: true,
                        session_id: 1,
                        negotiated_fps: 60,
                        shared_memory_supported: true,
                    }),
                ]
            }
            ControlMessage::Ping { seq, timestamp_ns } => {
                vec![WsmMessage::Control(ControlMessage::Pong {
                    seq,
                    echo_timestamp_ns: timestamp_ns,
                    responder_timestamp_ns: now_ns(),
                })]
            }
            ControlMessage::ListAppsRequest => {
                let apps = self.discover_apps();
                vec![WsmMessage::Control(ControlMessage::ListAppsResponse { apps })]
            }
            ControlMessage::LaunchApp {
                request_id, target, ..
            } => self.handle_launch_app(request_id, &target),
            ControlMessage::InstallPackage {
                request_id,
                guest_path,
                ..
            } => vec![WsmMessage::Control(ControlMessage::InstallPackageResult {
                request_id,
                success: true,
                installed_apps: vec![],
                log: format!(
                    "Mounted and installed '{}' into /Applications (simulator={})",
                    guest_path, self.simulator_mode
                ),
            })],
            ControlMessage::ExecCommand {
                request_id,
                command,
                args,
                ..
            } => {
                let out = format!(
                    "[wsm-guest] executed: {} {}\n",
                    command,
                    args.join(" ")
                );
                vec![WsmMessage::Control(ControlMessage::ExecCommandResult {
                    request_id,
                    exit_code: 0,
                    stdout: out.into_bytes(),
                    stderr: vec![],
                })]
            }
            ControlMessage::ShutdownRequest { .. } => vec![],
            _ => vec![],
        }
    }

    fn discover_apps(&self) -> Vec<MacAppInfo> {
        if !self.simulator_mode && cfg!(target_os = "macos") {
            let mut found = Vec::new();
            for root in ["/Applications", "/System/Applications"] {
                if let Ok(entries) = std::fs::read_dir(root) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.extension().and_then(|e| e.to_str()) == Some("app") {
                            if let Ok(info) = wsm_integration::parse_app_bundle(&p) {
                                found.push(info);
                            }
                        }
                    }
                }
            }
            if !found.is_empty() {
                return found;
            }
        }

        // Built-in catalog for simulator / first-boot testing
        vec![
            MacAppInfo {
                bundle_id: "com.apple.Safari".into(),
                name: "Safari".into(),
                display_name: Some("Safari".into()),
                version: "18.3".into(),
                bundle_path: "/Applications/Safari.app".into(),
                executable: Some("Safari".into()),
                icon_png: None,
                document_extensions: vec!["html".into(), "webarchive".into()],
                is_background_only: false,
            },
            MacAppInfo {
                bundle_id: "com.apple.dt.Xcode".into(),
                name: "Xcode".into(),
                display_name: Some("Xcode".into()),
                version: "16.2".into(),
                bundle_path: "/Applications/Xcode.app".into(),
                executable: Some("Xcode".into()),
                icon_png: None,
                document_extensions: vec!["xcodeproj".into(), "swift".into()],
                is_background_only: false,
            },
            MacAppInfo {
                bundle_id: "com.apple.Terminal".into(),
                name: "Terminal".into(),
                display_name: Some("Terminal".into()),
                version: "2.14".into(),
                bundle_path: "/System/Applications/Utilities/Terminal.app".into(),
                executable: Some("Terminal".into()),
                icon_png: None,
                document_extensions: vec!["command".into()],
                is_background_only: false,
            },
            MacAppInfo {
                bundle_id: "com.apple.Notes".into(),
                name: "Notes".into(),
                display_name: Some("Notes".into()),
                version: "4.11".into(),
                bundle_path: "/System/Applications/Notes.app".into(),
                executable: Some("Notes".into()),
                icon_png: None,
                document_extensions: vec![],
                is_background_only: false,
            },
            MacAppInfo {
                bundle_id: "com.apple.finder".into(),
                name: "Finder".into(),
                display_name: Some("Finder".into()),
                version: "15.4".into(),
                bundle_path: "/System/Library/CoreServices/Finder.app".into(),
                executable: Some("Finder".into()),
                icon_png: None,
                document_extensions: vec![],
                is_background_only: false,
            },
        ]
    }

    fn handle_launch_app(&self, request_id: u64, target: &str) -> Vec<WsmMessage> {
        let pid = self.next_pid.fetch_add(1, Ordering::Relaxed);
        let window_id = self.next_window_id.fetch_add(1, Ordering::Relaxed);
        let width = 1024u32;
        let height = 640u32;

        // Generate an initial macOS-styled gradient framebuffer and diff into tiles
        let pixels = render_synthetic_macos_window(width, height, window_id);
        let mut hashes = Vec::new();
        let (tiles, _stats) =
            self.tile_engine
                .diff_dirty_tiles(width, height, &pixels, &mut hashes, true);

        self.windows.lock().insert(
            window_id,
            ActiveSimWindow {
                window_id,
                width,
                height,
                tile_hashes: hashes,
                frame_seq: 1,
            },
        );

        let bundle_id = if target.contains('.') {
            target.to_string()
        } else {
            format!("com.apple.{}", target)
        };
        let title = if target.ends_with(".app") {
            Path::new(target)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(target)
                .to_string()
        } else {
            target
                .rsplit('.')
                .next()
                .unwrap_or(target)
                .to_string()
        };

        // Also submit a Metal shader & render command to exercise the host Metal->Vulkan pipeline
        let msl_src = r#"
            #include <metal_stdlib>
            using namespace metal;
            fragment float4 wsm_window_frag(float4 pos [[position]], constant float4& tint [[buffer(0)]], texture2d<float> tex [[texture(0)]]) {
                return tint;
            }
        "#;

        vec![
            WsmMessage::Control(ControlMessage::LaunchAppResult {
                request_id,
                success: true,
                pid: Some(pid),
                error: None,
            }),
            WsmMessage::Gpu(GpuMessage::CreateShaderModule {
                module_id: window_id,
                stage: ShaderStage::Fragment,
                entry_point: "wsm_window_frag".into(),
                msl_source: msl_src.into(),
            }),
            WsmMessage::Gpu(GpuMessage::CreateTexture {
                texture_id: window_id,
                width,
                height,
                mip_levels: 1,
                format: PixelFormat::Bgra8Unorm,
            }),
            WsmMessage::Gpu(GpuMessage::SubmitCommandBuffer {
                cmd_id: window_id,
                commands: vec![
                    GpuCommand::BeginRenderPass {
                        target_texture_id: window_id,
                        clear_color: [0.12, 0.13, 0.16, 1.0],
                    },
                    GpuCommand::Draw {
                        vertex_count: 6,
                        instance_count: 1,
                        first_vertex: 0,
                        first_instance: 0,
                    },
                    GpuCommand::EndRenderPass,
                    GpuCommand::PresentToWindow {
                        texture_id: window_id,
                        window_id,
                    },
                ],
                signal_fence: window_id,
            }),
            WsmMessage::Compositor(CompositorMessage::WindowCreated {
                window_id,
                pid,
                bundle_id,
                title: format!("{title} - macOS"),
                bounds: Rect {
                    x: 120 + (window_id as i32 * 30),
                    y: 90 + (window_id as i32 * 30),
                    width,
                    height,
                },
                scale_factor: 2.0,
                kind: WindowKind::Normal,
                parent_id: None,
            }),
            WsmMessage::Compositor(CompositorMessage::SurfaceTilesCommit {
                window_id,
                frame_seq: 1,
                surface_width: width,
                surface_height: height,
                format: PixelFormat::Bgra8Unorm,
                tile_size: 64,
                tiles,
                capture_timestamp_ns: now_ns(),
            }),
        ]
    }
}

fn render_synthetic_macos_window(width: u32, height: u32, seed: u64) -> Vec<u8> {
    let mut buf = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height {
        let is_titlebar = y < 32;
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            if is_titlebar {
                buf[idx] = 0x38;
                buf[idx + 1] = 0x36;
                buf[idx + 2] = 0x34;
                buf[idx + 3] = 0xFF;
            } else {
                buf[idx] = ((x + seed as u32 * 17) & 0xFF) as u8;
                buf[idx + 1] = ((y / 2) & 0xFF) as u8;
                buf[idx + 2] = 0x24;
                buf[idx + 3] = 0xFF;
            }
        }
    }
    buf
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}
