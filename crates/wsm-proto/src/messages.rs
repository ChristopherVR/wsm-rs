use serde::{Deserialize, Serialize};

/// Multiplexed logical channels over a single VirtIO-vsock / socket / pipe transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u16)]
pub enum Channel {
    Control = 0,
    Compositor = 1,
    Input = 2,
    Gpu = 3,
    Clipboard = 4,
    Audio = 5,
    Filesystem = 6,
}

impl TryFrom<u16> for Channel {
    type Error = u16;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Control),
            1 => Ok(Self::Compositor),
            2 => Ok(Self::Input),
            3 => Ok(Self::Gpu),
            4 => Ok(Self::Clipboard),
            5 => Ok(Self::Audio),
            6 => Ok(Self::Filesystem),
            other => Err(other),
        }
    }
}

/// Top-level message envelope sent across the WSM wire protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WsmMessage {
    Control(ControlMessage),
    Compositor(CompositorMessage),
    Input(InputMessage),
    Gpu(GpuMessage),
    Clipboard(ClipboardMessage),
    Audio(AudioMessage),
    Filesystem(FilesystemMessage),
}

impl WsmMessage {
    pub fn channel(&self) -> Channel {
        match self {
            Self::Control(_) => Channel::Control,
            Self::Compositor(_) => Channel::Compositor,
            Self::Input(_) => Channel::Input,
            Self::Gpu(_) => Channel::Gpu,
            Self::Clipboard(_) => Channel::Clipboard,
            Self::Audio(_) => Channel::Audio,
            Self::Filesystem(_) => Channel::Filesystem,
        }
    }
}

// ============================================================================
// 1. Control & Lifecycle Messages
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ControlMessage {
    Hello {
        protocol_version: u8,
        role: PeerRole,
        os_version: String,
        arch: String,
        cpu_cores: u32,
        memory_mb: u64,
        capabilities: PeerCapabilities,
    },
    HelloAck {
        accepted: bool,
        session_id: u64,
        negotiated_fps: u32,
        shared_memory_supported: bool,
    },
    Ping {
        seq: u64,
        timestamp_ns: u64,
    },
    Pong {
        seq: u64,
        echo_timestamp_ns: u64,
        responder_timestamp_ns: u64,
    },
    ListAppsRequest,
    ListAppsResponse {
        apps: Vec<MacAppInfo>,
    },
    LaunchApp {
        request_id: u64,
        /// Bundle ID (e.g. "com.apple.Safari") or app name / path.
        target: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        working_dir: Option<String>,
    },
    LaunchAppResult {
        request_id: u64,
        success: bool,
        pid: Option<u32>,
        error: Option<String>,
    },
    TerminateApp {
        pid: u32,
        force: bool,
    },
    InstallPackage {
        request_id: u64,
        /// Guest-visible path to `.dmg`, `.pkg`, or `.app`.
        guest_path: String,
        silent: bool,
    },
    InstallPackageResult {
        request_id: u64,
        success: bool,
        installed_apps: Vec<MacAppInfo>,
        log: String,
    },
    ExecCommand {
        request_id: u64,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
    },
    ExecCommandResult {
        request_id: u64,
        exit_code: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    GuestStats {
        cpu_usage_pct: f32,
        memory_used_mb: u64,
        memory_total_mb: u64,
        active_windows: u32,
        active_apps: u32,
        uptime_secs: u64,
    },
    ShutdownRequest {
        graceful: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PeerRole {
    HostWindows,
    HostLinux,
    GuestMacOs,
    GuestSimulator,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCapabilities {
    pub metal_to_vulkan: bool,
    pub dirty_tile_compression: bool,
    pub shared_memory_surfaces: bool,
    pub virtio_fs: bool,
    pub bidirectional_clipboard: bool,
    pub low_latency_audio: bool,
    pub high_dpi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacAppInfo {
    pub bundle_id: String,
    pub name: String,
    pub display_name: Option<String>,
    pub version: String,
    pub bundle_path: String,
    pub executable: Option<String>,
    pub icon_png: Option<Vec<u8>>,
    pub document_extensions: Vec<String>,
    pub is_background_only: bool,
}

// ============================================================================
// 2. Seamless Window Compositor Messages
// ============================================================================

pub type WindowId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowKind {
    Normal,
    Dialog,
    Sheet,
    PopupMenu,
    Tooltip,
    UtilityPanel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowState {
    Normal,
    Minimized,
    Maximized,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PixelFormat {
    Bgra8Unorm,
    Rgba8Unorm,
}

/// A single dirty 64x64 (or edge-clamped) tile within a window surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceTile {
    pub tile_x: u32,
    pub tile_y: u32,
    pub width: u32,
    pub height: u32,
    /// Raw BGRA8/RGBA8 pixels (wire codec compresses the whole frame with LZ4 when beneficial).
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CompositorMessage {
    WindowCreated {
        window_id: WindowId,
        pid: u32,
        bundle_id: String,
        title: String,
        bounds: Rect,
        scale_factor: f32,
        kind: WindowKind,
        parent_id: Option<WindowId>,
    },
    WindowDestroyed {
        window_id: WindowId,
    },
    WindowTitleChanged {
        window_id: WindowId,
        title: String,
    },
    WindowGeometryChanged {
        window_id: WindowId,
        bounds: Rect,
        scale_factor: f32,
    },
    WindowStateChanged {
        window_id: WindowId,
        state: WindowState,
    },
    WindowFocusChanged {
        window_id: WindowId,
        focused: bool,
    },
    WindowIconUpdated {
        window_id: WindowId,
        png_bytes: Vec<u8>,
    },
    /// Tile-based dirty-rect surface update (significantly lower bandwidth than full frames).
    SurfaceTilesCommit {
        window_id: WindowId,
        frame_seq: u64,
        surface_width: u32,
        surface_height: u32,
        format: PixelFormat,
        tile_size: u32,
        tiles: Vec<SurfaceTile>,
        capture_timestamp_ns: u64,
    },
    /// Zero-copy shared-memory surface notification (offset into shared ring buffer).
    SurfaceShmCommit {
        window_id: WindowId,
        frame_seq: u64,
        shm_offset: u64,
        byte_len: u32,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        dirty_rects: Vec<Rect>,
    },
    /// Host requests guest to resize/move/close/focus a macOS window.
    HostWindowAction {
        window_id: WindowId,
        action: HostWindowActionKind,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostWindowActionKind {
    Focus,
    Close,
    Minimize,
    Maximize,
    Restore,
    MoveResize(Rect),
    RequestRedraw,
}

// ============================================================================
// 3. Input & Gesture Messages
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModifierFlags {
    pub shift: bool,
    pub control: bool,
    pub alt_option: bool,
    pub meta_command: bool,
    pub caps_lock: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InputMessage {
    Key {
        window_id: WindowId,
        /// macOS Carbon virtual keycode (`kVK_*`).
        macos_keycode: u16,
        /// Optional Unicode text produced by key.
        text: Option<String>,
        pressed: bool,
        repeat: bool,
        modifiers: ModifierFlags,
        timestamp_ns: u64,
    },
    PointerMove {
        window_id: WindowId,
        x: f64,
        y: f64,
        modifiers: ModifierFlags,
        timestamp_ns: u64,
    },
    PointerButton {
        window_id: WindowId,
        button: MouseButton,
        pressed: bool,
        x: f64,
        y: f64,
        click_count: u8,
        modifiers: ModifierFlags,
        timestamp_ns: u64,
    },
    Scroll {
        window_id: WindowId,
        delta_x: f64,
        delta_y: f64,
        is_precise_trackpad: bool,
        modifiers: ModifierFlags,
        timestamp_ns: u64,
    },
    GesturePinch {
        window_id: WindowId,
        magnification: f64,
        phase: GesturePhase,
    },
    ImeCommit {
        window_id: WindowId,
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GesturePhase {
    Began,
    Changed,
    Ended,
    Cancelled,
}

// ============================================================================
// 4. Metal-to-Vulkan vGPU Command Stream Messages
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShaderStage {
    Vertex,
    Fragment,
    Compute,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GpuMessage {
    CreateShaderModule {
        module_id: u64,
        stage: ShaderStage,
        entry_point: String,
        /// Metal Shading Language source or intermediate representation.
        msl_source: String,
    },
    ShaderModuleReady {
        module_id: u64,
        success: bool,
        spirv_word_count: u32,
        cache_hit: bool,
        compile_time_us: u64,
        error: Option<String>,
    },
    CreateBuffer {
        buffer_id: u64,
        size: u64,
        usage_flags: u32,
    },
    UploadBuffer {
        buffer_id: u64,
        offset: u64,
        data: Vec<u8>,
    },
    CreateTexture {
        texture_id: u64,
        width: u32,
        height: u32,
        mip_levels: u32,
        format: PixelFormat,
    },
    SubmitCommandBuffer {
        cmd_id: u64,
        commands: Vec<GpuCommand>,
        signal_fence: u64,
    },
    FenceSignaled {
        fence_id: u64,
        gpu_time_us: u64,
    },
    DestroyResource {
        resource_id: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum GpuCommand {
    BeginRenderPass {
        target_texture_id: u64,
        clear_color: [f32; 4],
    },
    BindPipeline {
        vertex_module_id: u64,
        fragment_module_id: u64,
    },
    BindVertexBuffer {
        slot: u32,
        buffer_id: u64,
        offset: u64,
    },
    Draw {
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    EndRenderPass,
    DispatchCompute {
        compute_module_id: u64,
        workgroups: [u32; 3],
    },
    CopyBufferToTexture {
        buffer_id: u64,
        texture_id: u64,
        width: u32,
        height: u32,
    },
    PresentToWindow {
        texture_id: u64,
        window_id: WindowId,
    },
}

// ============================================================================
// 5. Clipboard Messages
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardPayload {
    PlainText(String),
    Html(String),
    Rtf(Vec<u8>),
    PngImage(Vec<u8>),
    FilePaths(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardMessage {
    Update {
        generation: u64,
        /// SHA-256 fingerprint to prevent infinite host<->guest clipboard ping-pong.
        content_hash: [u8; 32],
        items: Vec<ClipboardPayload>,
    },
    RequestSync,
}

// ============================================================================
// 6. Audio Messages
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioDirection {
    PlaybackGuestToHost,
    CaptureHostToGuest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AudioMessage {
    ConfigureStream {
        stream_id: u32,
        direction: AudioDirection,
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
    },
    PcmFrame {
        stream_id: u32,
        sequence: u64,
        timestamp_ns: u64,
        /// Interleaved f32 or i16 PCM samples encoded as raw bytes.
        pcm_bytes: Vec<u8>,
    },
    StopStream {
        stream_id: u32,
    },
}

// ============================================================================
// 7. Filesystem Bridge Messages
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilesystemMessage {
    MountShare {
        tag: String,
        host_path: String,
        guest_mount_point: String,
        read_only: bool,
    },
    UnmountShare {
        tag: String,
    },
    MountStatus {
        tag: String,
        mounted: bool,
        error: Option<String>,
    },
    FileChanged {
        tag: String,
        relative_path: String,
    },
}
