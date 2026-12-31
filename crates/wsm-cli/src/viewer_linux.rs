//! Native Linux host viewer (Wayland and X11 through winit + softbuffer).
//!
//! - `wsm view`: the whole macOS desktop in one window, scaled to fit (aspect preserving).
//! - `wsm run <app>`: Seamless App-Only Mode. One borderless host window per macOS window,
//!   cropped 1:1 to the window rectangle reported by `orchard-agent`, following moves and
//!   resizes. Detached secondary windows (Web Inspector, second browser window) get their
//!   own `wsm run <app> --window-id <id>` host window, exactly like the Windows viewer.
//!   Other apps' windows on top of ours are masked with the last clean pixels, and the macOS
//!   menu bar appears as a strip at the top of the window when the pointer rests on the top
//!   edge (in-window, so it also works on Wayland where clients cannot position windows).
//! - Rounded window corners (12 px, anti-aliased, premultiplied alpha like the Windows
//!   viewer): Wayland through our own ARGB8888 `wl_shm` presenter (`wl.rs`), X11 through a
//!   32-bit ARGB visual when a compositing manager runs.
//! - macOS menus, dropdowns and context menus as their own surfaces, so they can extend past
//!   the app window: X11 override-redirect popup windows, Wayland `wl_subsurface`s at any
//!   integer scale (`set_buffer_scale`) or fractional scale (`wp_viewporter`). Without the
//!   needed protocol support they are clipped into the window instead.
//! - Input: winit key events -> X11 keysyms (Unicode via `0x01000000 | cp`), the Ctrl <-> Cmd
//!   swap from `compositor.keyboard_remap` with per-bundle exemptions, wheel accumulation,
//!   held-input flush on focus loss.
//! - Two-way text clipboard (arboard, Wayland data-control or X11), macOS file clipboard,
//!   host -> macOS file drops (X11: winit `DroppedFile`; Wayland: our own `wl_data_device`),
//!   macOS -> host file drag-out (Wayland `wl_data_source`, X11 XDND source in `xdnd.rs`),
//!   heartbeats to `wsmd`, automatic
//!   RFB reconnect, app icon from the agent.
//!
//! Addresses can be overridden with `WSM_VNC_ADDR` / `WSM_AGENT_ADDR` (remote displays).

mod compose;
mod dnd;
mod keymap;
mod wl;
mod xdnd;

use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossbeam_channel::{Receiver, Sender, unbounded};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy, OwnedDisplayHandle};
use winit::keyboard::{Key, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::platform::wayland::ActiveEventLoopExtWayland;
use winit::platform::x11::{WindowAttributesExtX11, WindowType};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Fullscreen, Icon, ResizeDirection, Window, WindowId};

use crate::agent_client::{AgentClient, GuestWindowInfo};
use crate::input_steps::{Step, TYPED_REPEAT, Wheel, cancel_drag, typed_char};
use crate::rfb::{self, Framebuffer, Rect, RfbEvent, RfbOptions, RfbWriter};
use crate::viewer::{
    ChildWindowRole, MenuFocus, PopupWin, ViewerOptions, app_popups, classify_same_app_child, compute_desktop_initial_size,
    select_primary_window_index,
};
use crate::corners::{Corner, Surface};
use compose::{CaptionHit, CleanCache, Layer, Placed, Scene, Viewport};
use keymap::WheelAccumulator;

const BACKGROUND: u32 = 0x0000_0000;
/// Distance past the window edge (left button held) that turns a macOS drag into a host drag.
const DRAG_OUT_MARGIN: f64 = 6.0;
/// Borderless edge band (physical px) that starts a host-side resize.
const RESIZE_BORDER: f64 = 6.0;
/// Pointer dwell on the top edge before the macOS menu bar strip appears.
const MENUBAR_DWELL: Duration = Duration::from_millis(300);
const MENUBAR_GRACE: Duration = Duration::from_millis(250);
/// Wait this long after the last user-driven resize before snapping to the macOS window.
const RESIZE_SETTLE: Duration = Duration::from_millis(700);
const PIXELS_PER_WHEEL_CLICK: f64 = 40.0;
/// Look for a free Wayland buffer at least this often while a frame waits for one.
const BUFFER_RETRY: Duration = Duration::from_millis(250);
/// More damage rectangles than this waiting for a frame are joined into one.
const MAX_DAMAGE: usize = 256;

/// Settings read once from `wsm.toml`.
#[derive(Clone)]
struct ViewerConfig {
    remap: wsm_core::KeyboardRemapMode,
    exempt: Vec<String>,
    clipboard_sync: bool,
    control_addr: String,
}

impl ViewerConfig {
    fn load() -> Self {
        let cfg = crate::viewer::viewer_config();
        Self {
            remap: cfg.compositor.keyboard_remap,
            exempt: cfg.compositor.remap_exempt_bundles,
            clipboard_sync: cfg.compositor.clipboard_sync,
            control_addr: cfg.daemon.control_addr,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Geometry {
    crop: Rect,
    id: u32,
    order: Vec<(u32, i32, i32, u32, u32)>,
    clear: bool,
    /// Crop-relative regions covered by other apps' windows.
    covers: Vec<Rect>,
    popups: Vec<PopupWin>,
}

enum UserEvent {
    Rfb(RfbEvent),
    Geometry(Geometry, Instant, bool),
    MenuOwnerUnknown,
    /// Agent answered a programmatic resize with the new window rectangle.
    CropHint(Rect),
    AppGone,
    /// SIGINT / SIGTERM / SIGHUP: close cleanly (release inputs, close the macOS side).
    Terminate,
    Reconnected {
        writer: RfbWriter,
        fb: Arc<Mutex<Framebuffer>>,
    },
    /// Files dropped on a Wayland surface (read off the event loop).
    WlDrop(Vec<PathBuf>),
    /// The agent's answer to a drag-out probe: (gesture, host paths of the dragged files).
    DragOutFiles(u64, Vec<String>),
    /// The X11 drag-out worker finished (true: the target reported a completed drop).
    X11DragDone(bool),
    Fatal(String),
}

/// macOS -> host drag-out state for the current left-button gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragOut {
    Idle,
    Pending(u64),
    Done,
}

enum AgentAction {
    Resize(u32, u32),
    Focus,
}

/// State shared with background threads.
struct Shared {
    closed: AtomicBool,
    focused: AtomicBool,
    /// Minimized or fully covered: nobody waits for a new picture.
    hidden: AtomicBool,
    /// Buttons that macOS sees as held, and those the user pressed since.
    held_buttons: AtomicU8,
    handoff_input: crate::handoff::Activation,
    user_resizing: AtomicBool,
    menubar_h: AtomicU32,
    menubar_active: AtomicBool,
    /// Bundle id of the macOS app receiving keys (for the remap exemptions).
    bundle_id: Mutex<Option<String>>,
    writer: Mutex<RfbWriter>,
}

impl Shared {
    fn writer(&self) -> RfbWriter {
        self.writer.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

/// A step and the pointer's place in macOS when it was sent.
type InputEv = (Step, (u16, u16));

/// Send input in order: a pause also holds back what comes after it.
fn play_input(rx: Receiver<InputEv>, send: impl Fn(Step, (u16, u16))) {
    for (step, at) in rx {
        match step {
            Step::DelayMs(ms) => std::thread::sleep(Duration::from_millis(ms)),
            _ => send(step, at),
        }
    }
}

fn spawn_input_sender(shared: Arc<Shared>) -> (Sender<InputEv>, std::thread::JoinHandle<()>) {
    let (tx, rx) = unbounded();
    let thread = std::thread::spawn(move || {
        play_input(rx, |step, (x, y)| {
            let _ = match step {
                Step::Key { down, keysym } => shared.writer().key_event(down, keysym),
                Step::Pointer { mask } => {
                    let sent = shared.writer().pointer_event(mask, x, y);
                    shared.held_buttons.store(mask & 7, Ordering::Relaxed);
                    sent
                }
                Step::DelayMs(_) => Ok(()),
            };
        })
    });
    (tx, thread)
}

/// Have QEMU look for changes often while the window can be seen (see [`rfb::Nudger`]).
fn keep_picture_fresh(shared: &Arc<Shared>, writer: &RfbWriter) {
    let shared = Arc::clone(shared);
    writer.spawn_nudger(move || (!shared.closed()).then(|| !shared.hidden.load(Ordering::Relaxed)));
}

/// Loop-suppression state for the two-way clipboard.
#[derive(Default)]
struct ClipState {
    /// Last host text we observed (or wrote).
    last_host: String,
    /// Last macOS pasteboard change count we observed (or caused).
    mac_count: i64,
    /// Last text that crossed the bridge in either direction.
    synced: String,
}

enum ClipCmd {
    /// A copy shortcut went to macOS: poll its pasteboard quickly.
    PollMacSoon,
}

type SoftSurface = softbuffer::Surface<OwnedDisplayHandle, Rc<Window>>;

/// How a host window's pixels reach the screen.
enum Presenter {
    /// softbuffer (X11, or Wayland without our own presenter): XRGB on Wayland, and ARGB on
    /// X11 when the window has a 32-bit visual.
    Soft(SoftSurface),
    /// Our ARGB8888 `wl_shm` presenter (Wayland).
    Wl(wl::ShmPresenter),
}

struct HostWin {
    window: Rc<Window>,
    presenter: Presenter,
    size: (u32, u32),
    damage: Vec<Rect>,
    full: bool,
    history: VecDeque<Vec<Rect>>,
    shown: bool,
    /// Corners of the last presented frame.
    radius: Corner,
}

/// A same-app popup placed relative to the main window's client origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PopupPlace {
    id: u32,
    menubar_child: bool,
    layer: i32,
    place: Placed,
}

enum PopupKind {
    X11 { window: Rc<Window>, surface: SoftSurface, position: PhysicalPosition<i32> },
    Wl(Box<wl::WlPopup>),
}

// An X11 override-redirect window is positioned in screen coordinates. A move
// of its parent alone changes this position, even with identical guest pixels.
fn x11_popup_position(origin: PhysicalPosition<i32>, place: &Placed) -> PhysicalPosition<i32> {
    PhysicalPosition::new(origin.x.saturating_add(place.x), origin.y.saturating_add(place.y))
}

/// A popup presented as its own surface (so it can extend past the app window).
struct PopupSurface {
    id: u32,
    place: Placed,
    layer: i32,
    menubar_child: bool,
    dirty: bool,
    kind: PopupKind,
}

struct App {
    opts: ViewerOptions,
    cfg: ViewerConfig,
    agent: Option<AgentClient>,
    vnc_addr: String,
    is_seamless: bool,
    /// Major macOS version of the guest, if the agent told it, and its pixels per point.
    macos: Option<u32>,
    density: u32,
    is_child: bool,
    proxy: EventLoopProxy<UserEvent>,
    shared: Arc<Shared>,
    fb: Arc<Mutex<Framebuffer>>,
    icon: Option<Icon>,
    app_id: String,
    win: Option<HostWin>,
    popup_surfaces: Vec<PopupSurface>,
    /// Popup surfaces must be re-synced (geometry, menu bar, focus or window position changed).
    popups_stale: bool,
    context: Option<softbuffer::Context<OwnedDisplayHandle>>,
    /// Windows can show alpha (rounded corners): Wayland with our presenter, or X11 with a
    /// 32-bit visual and a compositing manager.
    alpha_ok: bool,
    is_wayland: bool,

    // Seamless geometry
    crop: Option<Rect>,
    covers: Vec<Rect>,
    popups: Vec<PopupWin>,
    clean: CleanCache,
    candidate: crate::window_sync::Candidate<CleanCache>,
    geometry: Option<Geometry>,
    settling: bool,
    menubar: (u32, u32, u32),
    menubar_visible: bool,
    menubar_dwell_since: Option<Instant>,
    menubar_hide_at: Option<Instant>,
    menubar_click_at: Option<Instant>,

    // Input
    cursor: Option<PhysicalPosition<f64>>,
    buttons: u8,
    modifiers: ModifiersState,
    held: HashMap<PhysicalKey, u32>,
    wheel_acc: WheelAccumulator,
    wheel: Wheel,
    /// When a character that needed another Shift state was last typed.
    last_typed: Option<Instant>,
    /// Queue and thread that send input to macOS. `None` once the viewer closes.
    input: Option<(Sender<InputEv>, std::thread::JoinHandle<()>)>,
    last_ptr: (u16, u16),
    last_caption_click: Option<Instant>,
    menu_focus: MenuFocus,

    // Window management
    expected_size: Option<(u32, u32)>,
    last_user_resize: Option<Instant>,
    agent_tx: Option<Sender<AgentAction>>,
    clip_tx: Option<Sender<ClipCmd>>,
    clip_state: Arc<Mutex<ClipState>>,
    host_clip: Option<arboard::Clipboard>,
    pending_drops: Vec<PathBuf>,
    drag_out: DragOut,
    drag_out_gen: u64,
    /// An X11 XDND drag-out is running on its worker thread.
    x11_drag_active: bool,
    children: Arc<Mutex<Vec<std::process::Child>>>,
    reconnecting: bool,
    fatal: Option<String>,
    shut_down: bool,
    /// Declared last: dropped after every window, presenter and popup that uses it.
    wl: Option<wl::WlCtx>,
}

/// `WSM_VIEWER_DEBUG=1` prints presentation diagnostics to stderr.
fn debug_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WSM_VIEWER_DEBUG").is_some())
}

macro_rules! vdebug {
    ($($t:tt)*) => {
        if debug_enabled() {
            eprintln!("wsm viewer: {}", format!($($t)*));
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayServer {
    Wayland,
    X11,
}

fn display_server(set: impl Fn(&str) -> bool) -> Option<DisplayServer> {
    if set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET") {
        Some(DisplayServer::Wayland)
    } else if set("DISPLAY") {
        Some(DisplayServer::X11)
    } else {
        None
    }
}

fn current_display() -> Option<DisplayServer> {
    display_server(|name| std::env::var(name).is_ok_and(|s| !s.is_empty()))
}

/// winit expects these libraries to be available and panics if the loader fails.
/// Query its shared loader so the result is cached when the event loop opens.
fn check_keyboard(server: DisplayServer) -> Result<()> {
    if xkbcommon_dl::xkbcommon_option().is_none() || xkbcommon_dl::xkbcommon_compose_option().is_none() {
        bail!("{}", tr!("The Linux viewer needs {}. Install the package that provides it ({}).",
            "libxkbcommon.so.0", "libxkbcommon0 / libxkbcommon"));
    }
    if server == DisplayServer::X11 && xkbcommon_dl::x11::xkbcommon_x11_option().is_none() {
        bail!("{}", tr!("The Linux viewer needs {}. Install the package that provides it ({}).",
            "libxkbcommon-x11.so.0", "libxkbcommon-x11-0 / libxkbcommon-x11"));
    }
    Ok(())
}

pub(crate) fn check_desktop() -> Result<()> {
    current_display().map_or(Ok(()), check_keyboard)
}

/// Entry point used by `crate::viewer::run_viewer_with_options` on Linux.
pub fn run_viewer_with_options_linux(mut opts: ViewerOptions) -> Result<()> {
    if let Ok(v) = std::env::var("WSM_VNC_ADDR") {
        opts.vnc_addr = v;
    }
    if let Ok(a) = std::env::var("WSM_AGENT_ADDR") {
        opts.agent_addr = Some(a);
    }
    let server = current_display().with_context(|| tr!(
        "No graphical session found. Set WAYLAND_DISPLAY or DISPLAY, or connect a VNC client to {}.", opts.vnc_addr
    ))?;
    check_keyboard(server)?;
    let cfg = ViewerConfig::load();
    let agent = opts.agent_addr.as_deref().map(AgentClient::new);
    let is_seamless = opts.seamless_app.is_some();
    let is_child = opts.window_id.is_some();

    // Seamless: attach to the requested window id, or launch/focus the app and get its window.
    let mut tracked_win_id = opts.window_id;
    let mut tracked_owner: Option<String> = None;
    let mut initial_crop: Option<(i32, i32, u32, u32)> = None;
    if let (Some(app_name), Some(ag)) = (&opts.seamless_app, &agent) {
        let as_crop = |w: &GuestWindowInfo| (w.x.max(0), w.y.max(0), w.w.max(200), w.h.max(120));
        if let Some(wid) = opts.window_id {
            match crate::handoff::attached_window(ag, wid) {
                Ok(Some(win)) => {
                    tracked_owner = Some(win.owner.clone());
                    initial_crop = Some(as_crop(&win));
                }
                _ => return Ok(()),
            }
        } else {
            match ag.launch_app(app_name, opts.seamless_url.as_deref()) {
                Ok(Some(win)) => {
                    tracked_win_id = Some(win.id);
                    tracked_owner = Some(win.owner.clone());
                    initial_crop = Some(as_crop(&win));
                }
                Ok(None) => {
                    for _ in 0..20 {
                        std::thread::sleep(Duration::from_millis(250));
                        if let Ok(Some(win)) = ag.get_window(app_name) {
                            tracked_win_id = Some(win.id);
                            tracked_owner = Some(win.owner.clone());
                            initial_crop = Some(as_crop(&win));
                            break;
                        }
                    }
                }
                Err(e) => bail!("{}", tr!("Failed to launch '{}': {}", app_name, e)),
            }
        }
    }

    if initial_crop.is_none()
        && opts.window_id.is_none()
        && let (Some(app_name), Some(ag)) = (&opts.seamless_app, &agent)
    {
        crate::app_check::no_window(ag, app_name)?;
    }

    // Connect to the QEMU RFB server (shared session, so other viewers stay connected).
    let rfb_opts = rfb_options_for(&opts.vnc_addr);
    let mut session = None;
    let mut last_err = None;
    for _ in 0..40 {
        match rfb::connect(&opts.vnc_addr, &rfb_opts) {
            Ok(s) => {
                session = Some(s);
                break;
            }
            Err(e) => last_err = Some(e),
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let session = session.with_context(|| {
        tr!(
            "could not connect to the QEMU display at {} ({}). Check `wsm status`.",
            opts.vnc_addr,
            last_err.map(|e| format!("{e:#}")).unwrap_or_default()
        )
    })?;

    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .build()
        .context(tr!("could not open the Wayland/X11 display"))?;
    let proxy = event_loop.create_proxy();

    let fb = Arc::clone(&session.fb);
    let (fb_w, fb_h) = {
        let g = fb.lock().unwrap_or_else(|e| e.into_inner());
        (g.width, g.height)
    };
    let shared = Arc::new(Shared {
        closed: AtomicBool::new(false),
        focused: AtomicBool::new(false),
        hidden: AtomicBool::new(false),
        held_buttons: AtomicU8::new(0),
        handoff_input: crate::handoff::Activation::default(),
        user_resizing: AtomicBool::new(false),
        menubar_h: AtomicU32::new(25),
        menubar_active: AtomicBool::new(false),
        bundle_id: Mutex::new(None),
        writer: Mutex::new(session.writer.clone()),
    });
    keep_picture_fresh(&shared, &session.writer);
    let rp = proxy.clone();
    session.spawn_reader(move |ev| {
        let _ = rp.send_event(UserEvent::Rfb(ev));
    });

    let crop = initial_crop.map(|(x, y, w, h)| clamp_crop(x, y, w, h, fb_w, fb_h));
    let icon = load_icon(&opts, agent.as_ref());
    let app_id = wsm_integration::linux_launchers::host_app_id(opts.seamless_app.as_deref());

    let mut app = App {
        cfg: cfg.clone(),
        vnc_addr: opts.vnc_addr.clone(),
        agent: agent.clone(),
        is_seamless,
        macos: is_seamless.then(|| crate::agent_client::guest_macos_major(opts.agent_addr.as_deref())).flatten(),
        density: crate::agent_client::display_density(opts.agent_addr.as_deref().filter(|_| is_seamless), fb_w),
        is_child,
        proxy: proxy.clone(),
        shared: Arc::clone(&shared),
        fb,
        icon,
        app_id,
        win: None,
        popup_surfaces: Vec::new(),
        popups_stale: false,
        context: None,
        alpha_ok: false,
        is_wayland: false,
        crop,
        covers: Vec::new(),
        popups: Vec::new(),
        clean: CleanCache::default(),
        candidate: Default::default(),
        geometry: None,
        settling: true,
        menubar: (36, 560, 25),
        menubar_visible: false,
        menubar_dwell_since: None,
        menubar_hide_at: None,
        menubar_click_at: None,
        cursor: None,
        buttons: 0,
        modifiers: ModifiersState::empty(),
        held: HashMap::new(),
        wheel_acc: WheelAccumulator::default(),
        wheel: Wheel::default(),
        last_typed: None,
        input: Some(spawn_input_sender(Arc::clone(&shared))),
        last_ptr: (0, 0),
        last_caption_click: None,
        menu_focus: MenuFocus::default(),
        expected_size: None,
        last_user_resize: None,
        agent_tx: None,
        clip_tx: None,
        clip_state: Arc::new(Mutex::new(ClipState {
            mac_count: -1,
            ..Default::default()
        })),
        host_clip: None,
        pending_drops: Vec::new(),
        drag_out: DragOut::Idle,
        drag_out_gen: 0,
        x11_drag_active: false,
        children: Arc::new(Mutex::new(Vec::new())),
        reconnecting: false,
        fatal: None,
        shut_down: false,
        wl: None,
        opts,
    };

    spawn_heartbeat(Arc::clone(&shared), cfg.control_addr.clone());
    spawn_signal_watcher(proxy.clone());
    if let Some(ag) = agent.clone() {
        spawn_bundle_resolver(
            Arc::clone(&shared),
            ag.clone(),
            app.opts.seamless_app.clone(),
            tracked_owner.clone(),
        );
        if let Some(app_name) = app.opts.seamless_app.clone() {
            spawn_tracker(TrackerCtx {
                shared: Arc::clone(&shared),
                proxy: proxy.clone(),
                agent: ag.clone(),
                app_name: app_name.clone(),
                current_wid: tracked_win_id,
                owner: tracked_owner.clone(),
                is_child,
                handoff: app.opts.handoff,
                windows_frame: app.opts.windows_frame,
                instance_addr: app.opts.vnc_addr.clone(),
                fb: Arc::clone(&app.fb),
                children: Arc::clone(&app.children),
            });
            // Detached windows also need to activate their owner in macOS.
            // Resize requests remain restricted to the primary window.
            app.agent_tx = Some(spawn_agent_worker(Arc::clone(&shared), proxy.clone(), ag.clone(), app_name));
        }
        if !is_child && cfg.clipboard_sync {
            app.clip_tx = Some(spawn_clipboard_sync(Arc::clone(&shared), ag, Arc::clone(&app.clip_state)));
        }
    }

    event_loop.run_app(&mut app).context(tr!("Linux viewer event loop failed"))?;
    app.shutdown_inner();
    match app.fatal.take() {
        Some(e) => bail!("{e}"),
        None => Ok(()),
    }
}

/// Loopback servers get uncompressed rects (cheapest there); remote ones get zlib too.
fn rfb_options_for(addr: &str) -> RfbOptions {
    if addr.starts_with("127.") || addr.starts_with("localhost:") || addr.starts_with("[::1]") {
        RfbOptions::loopback()
    } else {
        RfbOptions::default()
    }
}

fn clamp_crop(x: i32, y: i32, w: u32, h: u32, fw: u32, fh: u32) -> Rect {
    let x = (x.max(0) as u32).min(fw.saturating_sub(1));
    let y = (y.max(0) as u32).min(fh.saturating_sub(1));
    Rect::new(x, y, w.max(120).min(fw - x), h.max(80).min(fh - y))
}

fn load_icon(opts: &ViewerOptions, agent: Option<&AgentClient>) -> Option<Icon> {
    let ag = agent?;
    let (size, bgra) = match &opts.seamless_app {
        Some(app) => ag.get_app_icon_bgra(app, 64),
        None => ag
            .get_app_icon_bgra("Finder", 64)
            .or_else(|| ag.get_app_icon_bgra("/System/Library/CoreServices/Finder.app", 64)),
    }?;
    let rgba = wsm_integration::linux_launchers::bgra_to_rgba(&bgra);
    Icon::from_rgba(rgba, size, size).ok()
}

impl App {
    fn writer(&self) -> RfbWriter {
        self.shared.writer()
    }

    fn fb_size(&self) -> (u32, u32) {
        let g = self.fb.lock().unwrap_or_else(|e| e.into_inner());
        (g.width, g.height)
    }

    fn create_window(&mut self, el: &ActiveEventLoop) -> Result<()> {
        let (fb_w, fb_h) = self.fb_size();
        let (w, h) = match (self.is_seamless, self.crop) {
            (true, Some(c)) => (c.w, c.h),
            _ => {
                let mon = el.primary_monitor().or_else(|| el.available_monitors().next());
                let (sw, sh) = mon
                    .map(|m| (m.size().width as i32, m.size().height as i32))
                    .unwrap_or((1920, 1080));
                let (w, h) = compute_desktop_initial_size(fb_w, fb_h, sw, sh);
                (w as u32, h as u32)
            }
        };
        let borderless = self.is_seamless && !self.opts.windows_frame;
        self.is_wayland = el.is_wayland();
        // `WSM_VIEWER_SOFTBUFFER=1`: plain softbuffer on Wayland (square corners, in-window
        // popups, no DnD), as an escape hatch for compositors that mishandle our surfaces.
        let wl_extras = std::env::var_os("WSM_VIEWER_SOFTBUFFER").is_none();
        if self.is_wayland && wl_extras && self.wl.is_none() {
            let proxy = self.proxy.clone();
            let sink: wl::DropSink = Arc::new(move |paths| {
                let _ = proxy.send_event(UserEvent::WlDrop(paths));
            });
            self.wl = wl::WlCtx::new(el.owned_display_handle(), sink);
            if self.wl.is_none() {
                vdebug!("Wayland extras unavailable: no rounded corners, popups stay in-window, no DnD");
            }
        }
        // Rounded corners need per-pixel alpha: always with our Wayland presenter, on X11 only
        // when a compositing manager blends ARGB windows (otherwise corners would be black).
        let alpha_ok = borderless && if self.is_wayland { self.wl.is_some() } else { x11_compositing() };
        self.alpha_ok = alpha_ok;
        let mut attrs = Window::default_attributes()
            .with_title(self.opts.title.clone())
            .with_inner_size(PhysicalSize::new(w.max(1), h.max(1)))
            .with_min_inner_size(PhysicalSize::new(160u32, 100u32))
            .with_decorations(!borderless)
            .with_transparent(alpha_ok)
            .with_visible(false)
            .with_window_icon(self.icon.clone());
        let instance = self.app_id.to_ascii_lowercase();
        attrs = WindowAttributesExtX11::with_name(attrs, self.app_id.clone(), instance.clone());
        attrs = winit::platform::wayland::WindowAttributesExtWayland::with_name(attrs, self.app_id.clone(), instance);
        let window = Rc::new(el.create_window(attrs).context(tr!("could not create the viewer window"))?);
        let wl_presenter = self
            .wl
            .as_ref()
            .and_then(|ctx| wl::ShmPresenter::for_window(ctx, &window));
        let presenter = match wl_presenter {
            Some(p) => Presenter::Wl(p),
            None => {
                self.alpha_ok = alpha_ok && !self.is_wayland;
                Presenter::Soft(self.soft_surface(el, &window)?)
            }
        };
        vdebug!(
            "window {w}x{h} wayland={} argb_presenter={} alpha={} scale={}",
            self.is_wayland,
            matches!(presenter, Presenter::Wl(_)),
            self.alpha_ok,
            window.scale_factor()
        );
        self.expected_size = Some((w, h));
        self.win = Some(HostWin {
            window,
            presenter,
            size: (0, 0),
            damage: Vec::new(),
            full: true,
            history: VecDeque::new(),
            shown: false,
            radius: Corner::SQUARE,
        });
        self.request_redraw();
        Ok(())
    }

    fn soft_surface(&mut self, el: &ActiveEventLoop, window: &Rc<Window>) -> Result<SoftSurface> {
        if self.context.is_none() {
            self.context = Some(
                softbuffer::Context::new(el.owned_display_handle())
                    .map_err(|e| anyhow::anyhow!("softbuffer context: {e}"))?,
            );
        }
        let ctx = self.context.as_ref().expect("context");
        softbuffer::Surface::new(ctx, Rc::clone(window)).map_err(|e| anyhow::anyhow!("softbuffer surface: {e}"))
    }

    /// Corners of the main window right now.
    fn window_radius(&self) -> Corner {
        let Some(hw) = &self.win else {
            return Corner::SQUARE;
        };
        if !self.alpha_ok || hw.window.is_maximized() || hw.window.fullscreen().is_some() {
            Corner::SQUARE
        } else {
            Corner::of(self.macos, Surface::Window, self.density, false)
        }
    }

    fn request_redraw(&self) {
        if let Some(w) = &self.win {
            w.window.request_redraw();
        }
    }

    fn mark_full(&mut self) {
        if let Some(w) = self.win.as_mut() {
            w.full = true;
            w.window.request_redraw();
        }
    }

    /// 1:1 base layer for the seamless crop.
    fn base_layer(&self, win_w: u32, win_h: u32) -> Option<Layer> {
        let c = self.crop?;
        Some(Layer {
            dst: Rect::new(0, 0, c.w.min(win_w), c.h.min(win_h)),
            src_x: c.x,
            src_y: c.y,
        })
    }

    /// Same-app popups relative to the window origin, bottom to top: app popups first, then
    /// (while the menu bar strip is shown) the menu bar's dropdowns.
    fn popup_places(&self) -> Vec<PopupPlace> {
        let Some(c) = self.crop else {
            return Vec::new();
        };
        if !self.menu_focus.allowed {
            return Vec::new();
        }
        let fb = self.fb_size();
        let mb_x0 = self.menubar.0 as i64;
        let place = |p: &PopupWin, dx: i64, dy: i64| {
            Placed::new((dx, dy), (p.x as i64, p.y as i64, p.w as i64, p.h as i64), fb).map(|place| PopupPlace {
                id: p.id,
                menubar_child: p.menubar_child,
                layer: p.layer,
                place,
            })
        };
        let mut out: Vec<PopupPlace> = self
            .popups
            .iter()
            .filter(|p| !p.menubar_child)
            .filter_map(|p| place(p, p.x as i64 - c.x as i64, p.y as i64 - c.y as i64))
            .collect();
        if self.menubar_visible {
            out.extend(
                self.popups
                    .iter()
                    .filter(|p| p.menubar_child)
                    .filter_map(|p| place(p, p.x as i64 - mb_x0, p.y as i64)),
            );
        }
        out
    }

    /// The macOS menu bar strip at the top of the window, while shown.
    fn menubar_place(&self, win_w: u32) -> Option<Placed> {
        if !self.menubar_visible || self.crop.is_none() {
            return None;
        }
        let (mb_x0, mb_x1, mb_h) = self.menubar;
        let bar_w = mb_x1.saturating_sub(mb_x0).clamp(120, win_w.max(120));
        Placed::new((0, 0), (mb_x0 as i64, 0, bar_w as i64, mb_h.clamp(18, 44) as i64), self.fb_size())
    }

    /// Popups get their own surfaces (X11 popup windows, Wayland sub-surfaces when the
    /// compositor can show them pixel-exact at the window's scale) instead of being clipped
    /// into the app window.
    fn popups_separate(&self) -> bool {
        if !self.is_seamless {
            return false;
        }
        let Some(hw) = &self.win else {
            return false;
        };
        if self.is_wayland {
            let scale = hw.window.scale_factor();
            matches!(hw.presenter, Presenter::Wl(_))
                && self
                    .wl
                    .as_ref()
                    .is_some_and(|w| w.has_subsurfaces() && w.popup_geom(0, 0, 1, 1, scale).is_some())
        } else {
            self.context.is_some()
        }
    }

    /// In-window overlays (menu bar strip, and popups unless they have their own surfaces),
    /// bottom to top.
    fn overlays(&self, win_w: u32, win_h: u32) -> Vec<Layer> {
        let separate = self.popups_separate();
        let places = if separate { Vec::new() } else { self.popup_places() };
        let mut out: Vec<Layer> = places
            .iter()
            .filter(|p| !p.menubar_child)
            .filter_map(|p| p.place.clip_to_window(win_w, win_h))
            .collect();
        if let Some(l) = self.menubar_place(win_w).and_then(|p| p.clip_to_window(win_w, win_h)) {
            out.push(l);
        }
        out.extend(
            places
                .iter()
                .filter(|p| p.menubar_child)
                .filter_map(|p| p.place.clip_to_window(win_w, win_h)),
        );
        out
    }

    /// Guest point under window point `(px, py)` if it hits a popup or the menu bar strip
    /// (popups may lie outside the window when they have their own surfaces).
    fn hit_overlay(&self, px: i64, py: i64, win_w: u32, win_h: u32) -> Option<(i64, i64)> {
        let places = self.popup_places();
        let separate = self.popups_separate();
        let visible = |p: &Placed| {
            p.contains(px, py) && (separate || (px >= 0 && py >= 0 && px < win_w as i64 && py < win_h as i64))
        };
        let strip = self.menubar_place(win_w).filter(|p| {
            p.contains(px, py) && px >= 0 && py >= 0 && px < win_w as i64 && py < win_h as i64
        });
        places
            .iter()
            .rev()
            .filter(|p| p.menubar_child)
            .map(|p| p.place)
            .chain(strip)
            .chain(places.iter().rev().filter(|p| !p.menubar_child).map(|p| p.place))
            .find(visible)
            .map(|p| p.to_guest(px, py))
    }

    /// A frame of the window or of a popup waits for the Wayland compositor to give a buffer back.
    fn waits_for_buffer(&self) -> bool {
        let main = matches!(&self.win, Some(HostWin { presenter: Presenter::Wl(p), .. }) if p.is_waiting());
        main || self
            .popup_surfaces
            .iter()
            .any(|ps| matches!(&ps.kind, PopupKind::Wl(p) if p.presenter.is_waiting()))
    }

    fn redraw(&mut self) {
        let Some(hw) = self.win.as_ref() else {
            return;
        };
        let size = hw.window.inner_size();
        let (w, h) = (size.width.max(1), size.height.max(1));
        let base = if self.is_seamless { self.base_layer(w, h) } else { None };
        let overlays = if self.is_seamless { self.overlays(w, h) } else { Vec::new() };
        let radius = self.window_radius();
        let fb_arc = Arc::clone(&self.fb);
        let fb = fb_arc.lock().unwrap_or_else(|e| e.into_inner());
        let vp = Viewport::fit(w, h, fb.width, fb.height);

        let hw = self.win.as_mut().expect("window");
        // ARGB targets need the alpha byte set on every pixel (and the corners cut).
        let needs_alpha = self.alpha_ok || matches!(hw.presenter, Presenter::Wl(_));
        if radius != hw.radius {
            hw.radius = radius;
            hw.full = true;
        }
        if (w, h) != hw.size {
            if let Presenter::Soft(s) = &mut hw.presenter
                && let Err(e) = s.resize(NonZeroU32::new(w).expect("w"), NonZeroU32::new(h).expect("h")) {
                    vdebug!("surface resize to {w}x{h} failed: {e}");
                    return;
                }
            hw.size = (w, h);
            hw.full = true;
            hw.history.clear();
        }
        let mut soft_buf = None;
        let (buffer, age): (&mut [u32], usize) = match &mut hw.presenter {
            Presenter::Soft(s) => match s.buffer_mut() {
                Ok(b) => {
                    let b = soft_buf.insert(b);
                    let age = b.age() as usize;
                    (&mut b[..], age)
                }
                Err(e) => {
                    vdebug!("buffer_mut failed: {e}");
                    return;
                }
            },
            // Without a buffer the damage stays, and `about_to_wait` draws it once one is back.
            Presenter::Wl(p) => match self.wl.as_mut().ok_or(wl::NoFrame::Failed).and_then(|ctx| p.frame(ctx, w, h)) {
                Ok((b, age)) => (b, age as usize),
                Err(e) => {
                    vdebug!("no Wayland buffer for {w}x{h}: {e:?}");
                    return;
                }
            },
        };
        let full_rect = Rect::new(0, 0, w, h);
        let mut regions: Vec<Rect> = if hw.full || age == 0 || age > hw.history.len() + 1 {
            vec![full_rect]
        } else {
            let mut v: Vec<Rect> = hw.damage.iter().filter_map(|r| r.clip_to(w, h)).collect();
            for past in hw.history.iter().take(age - 1) {
                v.extend(past.iter().copied());
            }
            v
        };
        if regions.len() > 48 {
            let u = regions.iter().fold(Rect::default(), |a, r| a.union(r));
            regions = vec![u];
        }
        let current: Vec<Rect> = if hw.full {
            vec![full_rect]
        } else {
            hw.damage.iter().filter_map(|r| r.clip_to(w, h)).collect()
        };
        if regions.is_empty() {
            return;
        }

        // Capture at most one proposal per poll. A later matching geometry
        // report promotes it by swapping buffers, never from a stale cover list.
        if let Some(b) = &base
            && self.geometry.as_ref().is_some_and(|g| g.clear && Some(g.crop) == self.crop)
            && !self.settling && self.candidate.begin()
        {
            self.candidate.pixels.update(&fb, b, &b.dst);
            self.candidate.pixels.valid = true;
        }
        for r in &regions {
            if self.is_seamless && base.is_some() {
                let scene = Scene {
                    base,
                    covers: &self.covers,
                    clean: Some(&self.clean),
                    overlays: &overlays,
                    background: BACKGROUND,
                };
                compose::compose_1to1(buffer, w, h, *r, &fb, &scene);
            } else {
                compose::compose_scaled(buffer, w, h, *r, &fb, &vp, BACKGROUND);
            }
            if needs_alpha {
                compose::finish_alpha(buffer, w, h, *r, radius);
            }
        }
        drop(fb);
        vdebug!(
            "present {w}x{h} age={age} regions={} radius={radius:?} centre=0x{:08x}",
            regions.len(),
            buffer.get((h / 2 * w + w / 2) as usize).copied().unwrap_or(0)
        );
        let is_soft = soft_buf.is_some();
        if let Some(b) = soft_buf.take() {
            let sb_rects: Vec<softbuffer::Rect> = regions
                .iter()
                .filter_map(|r| {
                    Some(softbuffer::Rect {
                        x: r.x,
                        y: r.y,
                        width: NonZeroU32::new(r.w)?,
                        height: NonZeroU32::new(r.h)?,
                    })
                })
                .collect();
            if let Err(e) = b.present_with_damage(&sb_rects) {
                vdebug!("present failed: {e}");
                return;
            }
        }
        // Ends the softbuffer borrow of `hw.presenter` before the Wayland present below.
        drop(soft_buf);
        if let (false, Presenter::Wl(p), Some(ctx)) = (is_soft, &mut hw.presenter, self.wl.as_mut()) {
            p.present(ctx, &regions);
        }
        hw.history.push_front(current);
        hw.history.truncate(4);
        hw.damage.clear();
        hw.full = false;
        if !hw.shown {
            hw.shown = true;
            hw.window.set_visible(true);
            hw.window.focus_window();
        }
    }

    /// Map framebuffer damage into window damage for the current presentation mode.
    fn on_damage(&mut self, rects: &[Rect]) {
        let Some(hw) = self.win.as_ref() else {
            return;
        };
        let size = hw.window.inner_size();
        let (w, h) = (size.width.max(1), size.height.max(1));
        let (fb_w, fb_h) = self.fb_size();
        let mut out = Vec::new();
        if self.is_seamless && self.crop.is_some() {
            let base = self.base_layer(w, h);
            let overlays = self.overlays(w, h);
            for r in rects {
                if let Some(b) = &base {
                    out.extend(b.map_damage(r));
                }
                for o in &overlays {
                    out.extend(o.map_damage(r));
                }
            }
            if rects.iter().any(|r| r.y < 48) {
                let detected = compose::detect_menubar(&self.fb.lock().unwrap_or_else(|e| e.into_inner()));
                if let Some(mb) = detected
                    && mb != self.menubar {
                        self.menubar = mb;
                        self.shared.menubar_h.store(mb.2, Ordering::Relaxed);
                        if self.menubar_visible {
                            self.popups_stale = true;
                            out.push(Rect::new(0, 0, w, 48));
                        }
                    }
            }
        } else {
            let vp = Viewport::fit(w, h, fb_w, fb_h);
            for r in rects {
                out.push(vp.map_damage(r, fb_w, fb_h));
            }
        }
        for ps in &mut self.popup_surfaces {
            let src = ps.place.src_rect();
            if !ps.dirty && rects.iter().any(|r| r.intersect(&src).is_some()) {
                ps.dirty = true;
                if let PopupKind::X11 { window, .. } = &ps.kind {
                    window.request_redraw();
                }
            }
        }
        if out.is_empty() {
            return;
        }
        let hw = self.win.as_mut().expect("window");
        hw.damage.extend(out);
        // Damage piles up while no frame can be drawn (see `wl::NoFrame::Busy`).
        join_damage(&mut hw.damage);
        hw.window.request_redraw();
    }

    fn apply_crop(&mut self, crop: Rect) {
        if self.crop == Some(crop) {
            return;
        }
        let size_changed = self.crop.map(|c| (c.w, c.h)) != Some((crop.w, crop.h));
        self.crop = Some(crop);
        self.popups_stale = true;
        self.candidate.cancel();
        self.clean.reset(crop.w, crop.h);
        if size_changed {
            self.snap_window_to_crop();
        }
        self.mark_full();
    }

    /// Resize the host window to the macOS window, unless the user is resizing or the
    /// window is maximized / fullscreen (then the macOS window follows the host instead).
    fn snap_window_to_crop(&mut self) {
        let Some(c) = self.crop else {
            return;
        };
        if self.last_user_resize.map(|t| t.elapsed() < RESIZE_SETTLE).unwrap_or(false) {
            return;
        }
        let Some(hw) = self.win.as_ref() else {
            return;
        };
        if hw.window.is_maximized() || hw.window.fullscreen().is_some() {
            return;
        }
        let cur = hw.window.inner_size();
        if (cur.width, cur.height) != (c.w, c.h) {
            self.expected_size = Some((c.w, c.h));
            let _ = hw.window.request_inner_size(PhysicalSize::new(c.w, c.h));
        }
    }

    // ----- Popup surfaces -----

    /// Create, move or remove popup surfaces to match the tracked macOS popups.
    fn sync_popups(&mut self, el: &ActiveEventLoop) {
        self.popups_stale = false;
        let want: Vec<PopupPlace> = if self.popups_separate() {
            self.popup_places()
        } else {
            Vec::new()
        };
        let mut parent_commit = false;
        let mut i = 0;
        while i < self.popup_surfaces.len() {
            let ps = &self.popup_surfaces[i];
            // A popup that changed size is recreated (menus are small and short-lived).
            if want.iter().any(|p| p.id == ps.id && (p.place.w, p.place.h) == (ps.place.w, ps.place.h)) {
                i += 1;
                continue;
            }
            if let PopupKind::Wl(p) = self.popup_surfaces.remove(i).kind {
                p.destroy();
                parent_commit = true;
            }
        }
        let origin = if self.is_wayland || want.is_empty() {
            None
        } else {
            self.win.as_ref().and_then(|hw| hw.window.inner_position().ok())
        };
        let scale = self.win.as_ref().map_or(1.0, |hw| hw.window.scale_factor());
        for p in want {
            if let Some(ps) = self.popup_surfaces.iter_mut().find(|ps| ps.id == p.id) {
                let geom = match (&ps.kind, self.wl.as_ref()) {
                    (PopupKind::Wl(_), Some(ctx)) => ctx.popup_geom(p.place.x, p.place.y, p.place.w, p.place.h, scale),
                    _ => None,
                };
                let geom_same = match &mut ps.kind {
                    PopupKind::Wl(w) => geom.is_none_or(|g| g == w.geom()),
                    PopupKind::X11 { window, position, .. } => {
                        if let Some(o) = origin {
                            let target = x11_popup_position(o, &p.place);
                            if *position != target {
                                window.set_outer_position(target);
                                *position = target;
                            }
                        }
                        // A host-only move reuses the surface without another upload.
                        true
                    }
                };
                if ps.place == p.place && geom_same {
                    continue;
                }
                ps.place = p.place;
                ps.dirty = true;
                match &mut ps.kind {
                    PopupKind::X11 { window, .. } => window.request_redraw(),
                    PopupKind::Wl(w) => {
                        if let (Some(g), Some(ctx)) = (geom, self.wl.as_ref()) {
                            parent_commit |= w.configure(ctx, g, false);
                        }
                    }
                }
                continue;
            }
            let kind = if self.is_wayland {
                self.create_wl_popup(&p.place, scale)
            } else {
                origin.and_then(|o| self.create_x11_popup(el, o, &p.place))
            };
            vdebug!(
                "popup {} {}x{} at ({}, {}) own surface: {}",
                p.id,
                p.place.w,
                p.place.h,
                p.place.x,
                p.place.y,
                kind.is_some()
            );
            if let Some(kind) = kind {
                parent_commit |= matches!(kind, PopupKind::Wl(_));
                self.popup_surfaces.push(PopupSurface {
                    id: p.id,
                    place: p.place,
                    layer: p.layer,
                    menubar_child: p.menubar_child,
                    dirty: true,
                    kind,
                });
            }
        }
        // Sub-surface creation, moves and removal apply on the parent's next commit.
        if parent_commit
            && let Some(hw) = self.win.as_mut() {
                hw.damage.push(Rect::new(0, 0, 1, 1));
                hw.window.request_redraw();
            }
    }

    fn create_x11_popup(&mut self, el: &ActiveEventLoop, origin: PhysicalPosition<i32>, place: &Placed) -> Option<PopupKind> {
        let position = x11_popup_position(origin, place);
        let attrs = Window::default_attributes()
            .with_title(self.opts.title.clone())
            .with_decorations(false)
            .with_resizable(false)
            .with_inner_size(PhysicalSize::new(place.w, place.h))
            .with_position(position)
            .with_transparent(self.alpha_ok)
            .with_active(false)
            .with_override_redirect(true)
            .with_x11_window_type(vec![WindowType::PopupMenu]);
        let window = Rc::new(el.create_window(attrs).ok()?);
        let surface = self.soft_surface(el, &window).ok()?;
        window.request_redraw();
        Some(PopupKind::X11 { window, surface, position })
    }

    fn create_wl_popup(&self, place: &Placed, scale: f64) -> Option<PopupKind> {
        let Presenter::Wl(main) = &self.win.as_ref()?.presenter else {
            return None;
        };
        let ctx = self.wl.as_ref()?;
        let geom = ctx.popup_geom(place.x, place.y, place.w, place.h, scale)?;
        Some(PopupKind::Wl(Box::new(ctx.create_popup(main.surface(), geom)?)))
    }

    /// Draw one popup surface (1:1 guest pixels with rounded, anti-aliased corners).
    fn draw_popup(&mut self, idx: usize) {
        let fb_arc = Arc::clone(&self.fb);
        let fb = fb_arc.lock().unwrap_or_else(|e| e.into_inner());
        let alpha_ok = self.alpha_ok;
        let (macos, density) = (self.macos, self.density);
        let Some(ps) = self.popup_surfaces.get_mut(idx) else {
            return;
        };
        ps.dirty = false;
        let corner = Corner::of(macos, Surface::popup(ps.layer, ps.menubar_child), density, false);
        let (w, h) = (ps.place.w, ps.place.h);
        let full = Rect::new(0, 0, w, h);
        let scene = Scene {
            base: Some(ps.place.own_surface_layer()),
            covers: &[],
            clean: None,
            overlays: &[],
            background: BACKGROUND,
        };
        match &mut ps.kind {
            PopupKind::X11 { surface, .. } => {
                let (Some(nw), Some(nh)) = (NonZeroU32::new(w), NonZeroU32::new(h)) else {
                    return;
                };
                if surface.resize(nw, nh).is_err() {
                    return;
                }
                let Ok(mut buf) = surface.buffer_mut() else {
                    return;
                };
                compose::compose_1to1(&mut buf, w, h, full, &fb, &scene);
                if alpha_ok {
                    compose::finish_alpha(&mut buf, w, h, full, corner);
                }
                let _ = buf.present();
            }
            PopupKind::Wl(p) => {
                let Some(ctx) = self.wl.as_mut() else {
                    return;
                };
                // The content sits at its exact physical offset inside a buffer padded to
                // the scale (transparent padding; background 0 is transparent black).
                let g = p.geom();
                let (bw, bh) = g.buf;
                let content = g.content_rect(w, h);
                let buf_rect = Rect::new(0, 0, bw, bh);
                let scene = Scene {
                    base: Some(Layer {
                        dst: content,
                        src_x: ps.place.src_x,
                        src_y: ps.place.src_y,
                    }),
                    ..scene
                };
                let buf = match p.presenter.frame(ctx, bw, bh) {
                    Ok((buf, _)) => buf,
                    Err(e) => {
                        // Drawn by `about_to_wait` once the compositor gives a buffer back.
                        ps.dirty = e == wl::NoFrame::Busy;
                        return;
                    }
                };
                compose::compose_1to1(buf, bw, bh, buf_rect, &fb, &scene);
                compose::finish_alpha_in(buf, bw, bh, buf_rect, content, corner);
                p.presenter.present(ctx, &[buf_rect]);
            }
        }
    }

    /// Input on an X11 popup window, mapped back into main-window coordinates.
    fn popup_window_event(&mut self, idx: usize, event: WindowEvent) {
        if !self.menu_focus.allowed && !matches!(&event, WindowEvent::MouseInput { state: ElementState::Released, .. }) {
            return;
        }
        let place = self.popup_surfaces[idx].place;
        let to_main = |p: PhysicalPosition<f64>| PhysicalPosition::new(p.x + place.x as f64, p.y + place.y as f64);
        match event {
            WindowEvent::RedrawRequested => self.draw_popup(idx),
            WindowEvent::CursorMoved { position, .. } => self.on_cursor_moved(to_main(position), false),
            WindowEvent::MouseInput { state, button, .. } => self.on_mouse_button(state, button),
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(delta),
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => self.on_key(event),
            WindowEvent::DroppedFile(path) => self.pending_drops.push(path),
            _ => {}
        }
    }

    /// Pointer input on a Wayland popup sub-surface, mapped back into main-window coordinates.
    fn on_wl_pointer(&mut self, ev: wl::PointerEv) {
        if !self.menu_focus.allowed && !matches!(&ev, wl::PointerEv::Button { pressed: false, .. }) {
            return;
        }
        let sid = match &ev {
            wl::PointerEv::Motion { surface, .. }
            | wl::PointerEv::Leave { surface }
            | wl::PointerEv::Button { surface, .. }
            | wl::PointerEv::Scroll { surface, .. } => surface.clone(),
        };
        let Some(geom) = self.popup_surfaces.iter().find_map(|ps| match &ps.kind {
            PopupKind::Wl(p) if p.surface_id() == sid => Some(p.geom()),
            _ => None,
        }) else {
            return;
        };
        match ev {
            wl::PointerEv::Motion { x, y, .. } => {
                // Surface-local logical coordinates -> physical main-window pixels.
                let (wx, wy) = geom.window_point(x, y);
                self.on_cursor_moved(PhysicalPosition::new(wx, wy), false)
            }
            wl::PointerEv::Button { bit, pressed, .. } => {
                let button = match bit {
                    1 => MouseButton::Left,
                    2 => MouseButton::Middle,
                    _ => MouseButton::Right,
                };
                let state = if pressed { ElementState::Pressed } else { ElementState::Released };
                self.on_mouse_button(state, button);
            }
            wl::PointerEv::Scroll { dx, dy, lines: true, .. } => self.on_wheel(MouseScrollDelta::LineDelta(dx as f32, dy as f32)),
            wl::PointerEv::Scroll { dx, dy, .. } => self.on_wheel(MouseScrollDelta::PixelDelta(PhysicalPosition::new(dx, dy))),
            wl::PointerEv::Leave { .. } => {}
        }
    }

    // ----- macOS -> host drag-out -----

    /// Left button held past the window edge: ask macOS (once per gesture, off the event
    /// loop) for the dragged files, like the Windows viewer's OLE drag-out.
    fn probe_drag_out(&mut self, p: PhysicalPosition<f64>) {
        if self.buttons & 1 == 0 || self.drag_out != DragOut::Idle || !self.can_host_drag() {
            return;
        }
        let Some(hw) = &self.win else {
            return;
        };
        let s = hw.window.inner_size();
        if !outside_window(p, s.width, s.height, DRAG_OUT_MARGIN)
            || self.hit_overlay(p.x.floor() as i64, p.y.floor() as i64, s.width, s.height).is_some()
        {
            return;
        }
        let Some(ag) = self.agent.clone() else {
            return;
        };
        self.drag_out_gen += 1;
        let gesture = self.drag_out_gen;
        self.drag_out = DragOut::Pending(gesture);
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let files = ag.export_drag_files().unwrap_or_default();
            let _ = proxy.send_event(UserEvent::DragOutFiles(gesture, files));
        });
    }

    /// A host drag can start now: Wayland while our surface holds the press's implicit grab,
    /// X11 while the left button is held and no other X11 drag runs.
    fn can_host_drag(&self) -> bool {
        match &self.wl {
            Some(w) => w.can_start_drag(),
            None => !self.is_wayland && !self.x11_drag_active && self.buttons & 1 != 0,
        }
    }

    /// Our own X11 windows (main window and popup windows): never drop targets.
    fn own_x11_windows(&self) -> Vec<u32> {
        let popups = self.popup_surfaces.iter().filter_map(|ps| match &ps.kind {
            PopupKind::X11 { window, .. } => Some(window.as_ref()),
            PopupKind::Wl(_) => None,
        });
        self.win
            .as_ref()
            .map(|hw| hw.window.as_ref())
            .into_iter()
            .chain(popups)
            .filter_map(x11_window_id)
            .collect()
    }

    /// The agent answered: cancel the macOS drag and continue it as a host drag.
    fn finish_drag_out(&mut self, gesture: u64, files: Vec<String>) {
        if self.drag_out != DragOut::Pending(gesture) {
            return;
        }
        self.drag_out = DragOut::Done;
        let paths: Vec<PathBuf> = files
            .into_iter()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.exists())
            .collect();
        if paths.is_empty() || self.buttons & 1 == 0 || !self.can_host_drag() {
            return;
        }
        // Cleanly cancel the macOS drag ghost, then release the button, as on Windows.
        let keys: Vec<u32> = self.held.drain().map(|(_, ks)| ks).collect();
        self.send_steps(cancel_drag(&keys));
        self.buttons &= !1;
        self.send_steps([Step::Pointer { mask: self.buttons }]);
        if let Some(w) = self.wl.as_mut() {
            let started = w.start_file_drag(&paths);
            vdebug!("drag-out of {} file(s) started={started}", paths.len());
            return;
        }
        // X11: the XDND source runs on a worker thread until the button is released.
        let proxy = self.proxy.clone();
        let n = paths.len();
        let started = xdnd::start_drag(paths, self.own_x11_windows(), move |ok| {
            let _ = proxy.send_event(UserEvent::X11DragDone(ok));
        });
        vdebug!("X11 drag-out of {n} file(s) started={started}");
        if started {
            self.x11_drag_active = true;
            // The cursor of winit's window shows while it holds the implicit pointer grab.
            if let Some(hw) = &self.win {
                hw.window.set_cursor(CursorIcon::Copy);
            }
        }
    }

    // ----- Input -----

    fn on_cursor_moved(&mut self, position: PhysicalPosition<f64>, on_main: bool) {
        self.cursor = Some(position);
        if on_main {
            if self.buttons == 0 && !self.x11_drag_active {
                self.update_cursor_icon(position);
            }
            self.probe_drag_out(position);
        }
        self.send_pointer();
    }

    /// Window pixel -> guest pixel. Overlays win over the base layer.
    fn map_point(&self, p: PhysicalPosition<f64>) -> Option<(u16, u16, bool)> {
        let (fb_w, fb_h) = self.fb_size();
        let hw = self.win.as_ref()?;
        let size = hw.window.inner_size();
        let (w, h) = (size.width.max(1), size.height.max(1));
        if self.is_seamless
            && let Some(c) = self.crop {
                let (px, py) = (p.x.floor() as i64, p.y.floor() as i64);
                if let Some((gx, gy)) = self.hit_overlay(px, py, w, h) {
                    return Some((
                        gx.clamp(0, fb_w as i64 - 1) as u16,
                        gy.clamp(0, fb_h as i64 - 1) as u16,
                        true,
                    ));
                }
                // Keep the guest pointer inside our window so other macOS windows never
                // receive hover / clicks meant for this one.
                let pad = 3i64;
                let rx = px.clamp(pad, (c.w as i64 - 1 - pad).max(pad));
                let ry = py.clamp(pad, (c.h as i64 - 1 - pad).max(pad));
                let gx = (c.x as i64 + rx).clamp(0, fb_w as i64 - 1) as u16;
                let gy = (c.y as i64 + ry).clamp(0, fb_h as i64 - 1) as u16;
                return Some((gx, gy, false));
            }
        let vp = Viewport::fit(w, h, fb_w, fb_h);
        let (gx, gy) = vp.to_fb(p.x, p.y, fb_w, fb_h);
        Some((gx as u16, gy as u16, false))
    }

    fn send_pointer(&mut self) {
        let Some(p) = self.cursor else {
            return;
        };
        if let Some((gx, gy, _)) = self.map_point(p) {
            self.last_ptr = (gx, gy);
            self.shared.held_buttons.fetch_or(self.buttons, Ordering::Relaxed);
            self.send_steps([Step::Pointer { mask: self.buttons }]);
        }
    }

    /// Queue `steps` at the pointer's last place in macOS.
    fn send_steps(&self, steps: impl IntoIterator<Item = Step>) {
        if let Some((tx, _)) = &self.input {
            for step in steps {
                let _ = tx.send((step, self.last_ptr));
            }
        }
    }

    fn send_key(&self, down: bool, keysym: u32) {
        self.send_steps([Step::Key { down, keysym }]);
    }

    /// Press a macOS shortcut as a chord (keys down in order, released in reverse).
    fn send_chord(&self, keysyms: &[u32]) {
        self.send_key(false, keymap::XK_CONTROL_L);
        for &ks in keysyms {
            self.send_key(true, ks);
        }
        for &ks in keysyms.iter().rev() {
            self.send_key(false, ks);
        }
    }

    fn flush_held_inputs(&mut self) {
        for (_, ks) in std::mem::take(&mut self.held) {
            self.send_key(false, ks);
        }
        if self.buttons != 0 {
            self.buttons = 0;
            self.send_steps([Step::Pointer { mask: 0 }]);
        }
        self.wheel_acc.reset();
    }

    fn held_shifts(&self) -> Vec<u32> {
        self.held
            .values()
            .copied()
            .filter(|k| matches!(*k, keymap::XK_SHIFT_L | keymap::XK_SHIFT_R))
            .collect()
    }

    fn guest_cmd_held(&self) -> bool {
        self.held
            .values()
            .any(|&k| k == keymap::XK_SUPER_L || k == keymap::XK_SUPER_R)
    }

    fn swap_active(&self) -> bool {
        let bundle = self.shared.bundle_id.lock().unwrap_or_else(|e| e.into_inner()).clone();
        keymap::swap_active(self.cfg.remap, &self.cfg.exempt, bundle.as_deref())
    }

    fn toggle_fullscreen(&self) {
        if let Some(hw) = &self.win {
            if hw.window.fullscreen().is_some() {
                hw.window.set_fullscreen(None);
            } else {
                hw.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }
    }

    fn on_key(&mut self, ev: KeyEvent) {
        let down = ev.state == ElementState::Pressed;
        let m = self.modifiers;
        let unmodified = ev.key_without_modifiers();
        let is_fullscreen = self.win.as_ref().map(|w| w.window.fullscreen().is_some()).unwrap_or(false);

        // Host-side shortcuts, matching the Windows viewer.
        if down && !self.held.contains_key(&ev.physical_key) {
            let named = match &ev.logical_key {
                Key::Named(n) => Some(*n),
                _ => None,
            };
            let is_i = matches!(&unmodified, Key::Character(s) if s.eq_ignore_ascii_case("i"));
            if !ev.repeat {
                if named == Some(NamedKey::F11) || (m.alt_key() && named == Some(NamedKey::Enter)) {
                    self.toggle_fullscreen();
                    return;
                }
                if named == Some(NamedKey::Escape) && is_fullscreen {
                    self.toggle_fullscreen();
                    return;
                }
                if named == Some(NamedKey::F12) || (m.control_key() && m.shift_key() && is_i) {
                    self.send_chord(&[keymap::XK_SUPER_L, keymap::XK_ALT_L, b'i' as u32]);
                    return;
                }
                if named == Some(NamedKey::F5) {
                    self.send_chord(&[keymap::XK_SUPER_L, b'r' as u32]);
                    return;
                }
            } else if matches!(named, Some(NamedKey::F11 | NamedKey::F12 | NamedKey::F5)) {
                return;
            }
        }

        if !down {
            if let Some(ks) = self.held.remove(&ev.physical_key) {
                self.send_key(false, ks);
            }
            return;
        }
        // macOS generates its own auto-repeat for held keys.
        if ev.repeat && self.held.contains_key(&ev.physical_key) {
            return;
        }
        let chord = m.control_key() || m.alt_key() || m.super_key();
        let Some(ks) = keymap::resolve_keysym(ev.physical_key, &ev.logical_key, &unmodified, chord) else {
            return;
        };
        let ks = keymap::remap_keysym(ks, self.swap_active());
        // Typed at once instead of held, so Shift is right again for the next key. Repeats come
        // from the host then.
        if !chord
            && let Some(steps) = char::from_u32(ks).and_then(|c| typed_char(c, &self.held_shifts()))
        {
            if !ev.repeat || self.last_typed.is_none_or(|t| t.elapsed() >= TYPED_REPEAT) {
                self.last_typed = Some(Instant::now());
                self.send_steps(steps);
            }
            return;
        }
        let cmd = self.guest_cmd_held();
        if cmd && (ks == b'v' as u32 || ks == b'V' as u32) {
            if !m.shift_key() && self.type_into_password_prompt() {
                return;
            }
            self.push_host_clipboard_now();
        }
        if matches!(ks, 0xff0d | 0xff8d | 0x20) {
            self.shared.handoff_input.record();
        }
        self.held.insert(ev.physical_key, ks);
        self.send_key(true, ks);
        if cmd && matches!(ks, 0x63 | 0x43 | 0x78 | 0x58)
            && let Some(tx) = &self.clip_tx {
                let _ = tx.send(ClipCmd::PollMacSoon);
            }
    }

    /// Password prompts can ignore Cmd+V, so the host clipboard is typed into them instead.
    fn type_into_password_prompt(&mut self) -> bool {
        if self.clip_tx.is_none() {
            return false;
        }
        let Some(ag) = self.agent.clone() else {
            return false;
        };
        if self.host_clip.is_none() {
            self.host_clip = arboard::Clipboard::new().ok();
        }
        let Some(steps) = self
            .host_clip
            .as_mut()
            .and_then(|c| c.get_text().ok())
            .and_then(|text| crate::paste::typed_for_prompt(&ag, &text))
        else {
            return false;
        };
        self.send_steps(steps);
        true
    }

    /// Cmd+V pre-sync: make sure the host clipboard is in the macOS pasteboard first.
    fn push_host_clipboard_now(&mut self) {
        if self.clip_tx.is_none() {
            return;
        }
        let Some(ag) = self.agent.clone() else {
            return;
        };
        if self.host_clip.is_none() {
            self.host_clip = arboard::Clipboard::new().ok();
        }
        let Some(txt) = self.host_clip.as_mut().and_then(|c| c.get_text().ok()) else {
            return;
        };
        if txt.is_empty() {
            return;
        }
        let need = self
            .clip_state
            .lock()
            .map(|g| g.synced != txt)
            .unwrap_or(true);
        if need
            && let Ok(mc) = ag.set_clipboard_text(&txt)
                && let Ok(mut st) = self.clip_state.lock() {
                    st.mac_count = mc;
                    st.last_host = txt.clone();
                    st.synced = txt;
                }
    }

    fn resize_direction(&self, p: PhysicalPosition<f64>) -> Option<ResizeDirection> {
        if !self.is_seamless || self.opts.windows_frame {
            return None;
        }
        let hw = self.win.as_ref()?;
        if hw.window.is_maximized() || hw.window.fullscreen().is_some() {
            return None;
        }
        let s = hw.window.inner_size();
        // Menus and the menu bar strip win over the resize band.
        if self.hit_overlay(p.x.floor() as i64, p.y.floor() as i64, s.width, s.height).is_some() {
            return None;
        }
        let (w, h) = (s.width as f64, s.height as f64);
        let left = p.x < RESIZE_BORDER;
        let right = p.x >= w - RESIZE_BORDER;
        let top = p.y < 2.0;
        let bottom = p.y >= h - RESIZE_BORDER;
        Some(match (left, right, top, bottom) {
            (true, _, true, _) => ResizeDirection::NorthWest,
            (_, true, true, _) => ResizeDirection::NorthEast,
            (true, _, _, true) => ResizeDirection::SouthWest,
            (_, true, _, true) => ResizeDirection::SouthEast,
            (true, _, _, _) => ResizeDirection::West,
            (_, true, _, _) => ResizeDirection::East,
            (_, _, true, _) => ResizeDirection::North,
            (_, _, _, true) => ResizeDirection::South,
            _ => return None,
        })
    }

    fn update_cursor_icon(&self, p: PhysicalPosition<f64>) {
        let Some(hw) = &self.win else {
            return;
        };
        let icon = match self.resize_direction(p) {
            Some(ResizeDirection::East | ResizeDirection::West) => CursorIcon::EwResize,
            Some(ResizeDirection::North | ResizeDirection::South) => CursorIcon::NsResize,
            Some(ResizeDirection::NorthWest | ResizeDirection::SouthEast) => CursorIcon::NwseResize,
            Some(ResizeDirection::NorthEast | ResizeDirection::SouthWest) => CursorIcon::NeswResize,
            None => CursorIcon::Default,
        };
        hw.window.set_cursor(icon);
    }

    fn on_mouse_button(&mut self, state: ElementState, button: MouseButton) {
        let bit = match button {
            MouseButton::Left => 1u8,
            MouseButton::Middle => 2,
            MouseButton::Right => 4,
            _ => return,
        };
        let pressed = state == ElementState::Pressed;
        if pressed {
            self.shared.handoff_input.record();
        }
        if button == MouseButton::Left {
            // Each left press / release starts a new drag-out gesture.
            self.drag_out = DragOut::Idle;
        }
        if pressed && button == MouseButton::Left && self.buttons == 0
            && let Some(p) = self.cursor {
                let in_overlay = self.map_point(p).map(|(_, _, o)| o).unwrap_or(false);
                if !in_overlay
                    && let Some(dir) = self.resize_direction(p) {
                        self.last_user_resize = Some(Instant::now());
                        self.shared.user_resizing.store(true, Ordering::Relaxed);
                        if let Some(hw) = &self.win {
                            let _ = hw.window.drag_resize_window(dir);
                        }
                        return;
                    }
                if in_overlay {
                    self.menubar_click_at = Some(Instant::now());
                } else if self.is_seamless && !self.opts.windows_frame
                    && let Some(c) = self.crop {
                        let hit = {
                            let fb = self.fb.lock().unwrap_or_else(|e| e.into_inner());
                            compose::classify_caption(&fb, &c, p.x as i32, p.y as i32)
                        };
                        if self.on_caption_hit(hit) {
                            return;
                        }
                    }
            }
        if pressed {
            self.buttons |= bit;
        } else {
            if self.buttons & bit == 0 {
                return;
            }
            self.buttons &= !bit;
        }
        self.send_pointer();
    }

    /// Handle a press on the macOS title bar. Returns true when consumed by the host.
    fn on_caption_hit(&mut self, hit: CaptionHit) -> bool {
        let Some(hw) = self.win.as_ref() else {
            return false;
        };
        match hit {
            CaptionHit::Client => false,
            CaptionHit::Caption => {
                let now = Instant::now();
                let double = self
                    .last_caption_click
                    .map(|t| now.duration_since(t) < Duration::from_millis(400))
                    .unwrap_or(false);
                self.last_caption_click = Some(now);
                if double {
                    self.last_caption_click = None;
                    hw.window.set_maximized(!hw.window.is_maximized());
                } else {
                    let _ = hw.window.drag_window();
                }
                true
            }
            CaptionHit::Close => {
                self.shared.closed.store(true, Ordering::Relaxed);
                true
            }
            CaptionHit::Minimize => {
                hw.window.set_minimized(true);
                true
            }
            CaptionHit::Zoom => {
                hw.window.set_maximized(!hw.window.is_maximized());
                true
            }
        }
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        let notches = match delta {
            MouseScrollDelta::LineDelta(x, y) => self.wheel_acc.push(x as f64, y as f64),
            MouseScrollDelta::PixelDelta(p) => self
                .wheel_acc
                .push(p.x / PIXELS_PER_WHEEL_CLICK, p.y / PIXELS_PER_WHEEL_CLICK),
        };
        if notches.is_empty() {
            return;
        }
        let Some(p) = self.cursor else {
            return;
        };
        if let Some((gx, gy, _)) = self.map_point(p) {
            self.last_ptr = (gx, gy);
            let shift = !self.held_shifts().is_empty();
            for run in notches.chunk_by(|a, b| a == b) {
                let steps = self.wheel.steps(Instant::now(), run[0], run.len() as u32, self.buttons, shift);
                self.send_steps(steps);
            }
        }
    }

    fn reset_menus(&mut self) {
        self.menubar_visible = false;
        self.menubar_click_at = None;
        self.menubar_hide_at = None;
        self.menubar_dwell_since = None;
        self.shared.menubar_active.store(false, Ordering::Relaxed);
        self.popups_stale = true;
        self.mark_full();
    }

    /// Menu bar strip hover logic. Returns the next deadline to wake up for, if any.
    fn update_menubar(&mut self) -> Option<Instant> {
        if !self.is_seamless || !self.menu_focus.allowed || self.crop.is_none() {
            return None;
        }
        let now = Instant::now();
        let (mb_x0, mb_x1, mb_h) = self.menubar;
        let bar_w = mb_x1.saturating_sub(mb_x0).max(120) as f64;
        let bar_h = mb_h.clamp(18, 44) as f64;
        let at_top = self.cursor.map(|p| p.y < 3.0).unwrap_or(false);
        let over_bar = self.menubar_visible
            && self.cursor.map(|p| p.x < bar_w && p.y < bar_h).unwrap_or(false);
        let over_menu = self.menubar_visible
            && self.cursor
                .and_then(|p| self.map_point(p))
                .map(|(_, _, o)| o)
                .unwrap_or(false);
        let has_dropdown = self.popups.iter().any(|p| p.menubar_child);
        let recent_click = self
            .menubar_click_at
            .map(|t| now.duration_since(t) < Duration::from_millis(650))
            .unwrap_or(false);

        let mut wake = None;
        if at_top && !self.menubar_visible {
            let since = *self.menubar_dwell_since.get_or_insert(now);
            if now.duration_since(since) >= MENUBAR_DWELL {
                self.menubar_visible = true;
                self.popups_stale = true;
                self.shared.menubar_active.store(true, Ordering::Relaxed);
                self.menubar_hide_at = None;
                self.mark_full();
            } else {
                wake = Some(since + MENUBAR_DWELL);
            }
        } else if !at_top {
            self.menubar_dwell_since = None;
        }
        if self.menubar_visible {
            if at_top || over_bar || over_menu || has_dropdown || recent_click {
                self.menubar_hide_at = Some(now + MENUBAR_GRACE);
            }
            match self.menubar_hide_at {
                Some(t) if now >= t => {
                    self.menubar_visible = false;
                    self.popups_stale = true;
                    self.shared.menubar_active.store(false, Ordering::Relaxed);
                    self.menubar_hide_at = None;
                    self.mark_full();
                }
                Some(t) => wake = Some(wake.map_or(t, |w: Instant| w.min(t))),
                None => {}
            }
        }
        wake
    }

    fn start_reconnect(&mut self, reason: String) {
        if self.reconnecting || self.shared.closed() {
            return;
        }
        self.reconnecting = true;
        let addr = self.vnc_addr.clone();
        let proxy = self.proxy.clone();
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            let opts = rfb_options_for(&addr);
            for _ in 0..30 {
                if shared.closed() {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
                if let Ok(sess) = rfb::connect(&addr, &opts) {
                    let writer = sess.writer.clone();
                    keep_picture_fresh(&shared, &writer);
                    let fb = Arc::clone(&sess.fb);
                    let rp = proxy.clone();
                    sess.spawn_reader(move |ev| {
                        let _ = rp.send_event(UserEvent::Rfb(ev));
                    });
                    let _ = proxy.send_event(UserEvent::Reconnected { writer, fb });
                    return;
                }
            }
            let _ = proxy.send_event(UserEvent::Fatal(tr!(
                "lost the macOS display at {} ({}) and could not reconnect", addr, reason
            )));
        });
    }

    /// Release inputs, stop child viewers, and close the macOS side (once).
    fn shutdown_inner(&mut self) {
        if self.shut_down {
            return;
        }
        self.shut_down = true;
        self.flush_held_inputs();
        if let Some((tx, thread)) = self.input.take() {
            drop(tx);
            let _ = thread.join();
        }
        if !self.is_child
            && let Ok(mut procs) = self.children.lock() {
                for mut p in procs.drain(..) {
                    let _ = p.kill();
                    let _ = p.wait();
                }
            }
        if self.fatal.is_none() {
            if self.is_child {
                if let (Some(ag), Some(id)) = (&self.agent, self.opts.window_id)
                    && let Some((x, y)) = crate::handoff::close_point(ag, id)
                {
                    let w = self.writer();
                    let _ = w.pointer_event(0, x, y);
                    std::thread::sleep(Duration::from_millis(35));
                    let _ = w.pointer_event(1, x, y);
                    std::thread::sleep(Duration::from_millis(20));
                    let _ = w.pointer_event(0, x, y);
                    std::thread::sleep(Duration::from_millis(120));
                }
            } else if let (Some(app), Some(ag)) = (&self.opts.seamless_app, &self.agent) {
                let _ = ag.close_app(app);
            }
        }
        self.shared.closed.store(true, Ordering::Relaxed);
        self.writer().shutdown();
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.win.is_none()
            && let Err(e) = self.create_window(el) {
                self.fatal = Some(format!("{e:#}"));
                el.exit();
            }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, ev: UserEvent) {
        match ev {
            UserEvent::Rfb(RfbEvent::Damage(rects)) => {
                vdebug!("damage {} rects, first {:?}", rects.len(), rects.first());
                self.on_damage(&rects)
            }
            UserEvent::Rfb(RfbEvent::Resized { width, height }) => {
                if let Some(c) = self.crop {
                    self.crop = Some(clamp_crop(c.x as i32, c.y as i32, c.w, c.h, width, height));
                }
                self.candidate.cancel();
                self.geometry = None;
                self.clean.valid = false;
                self.mark_full();
            }
            UserEvent::Rfb(RfbEvent::Disconnected(reason)) => {
                vdebug!("display disconnected: {reason}");
                self.start_reconnect(reason)
            }
            UserEvent::Rfb(_) => {}
            UserEvent::Reconnected { writer, fb } => {
                self.reconnecting = false;
                *self.shared.writer.lock().unwrap_or_else(|e| e.into_inner()) = writer;
                self.fb = fb;
                self.candidate.cancel();
                self.geometry = None;
                self.clean.valid = false;
                self.mark_full();
            }
            UserEvent::MenuOwnerUnknown => {
                if self.menu_focus.allowed {
                    self.menu_focus.observe(Instant::now(), false);
                    self.reset_menus();
                }
            }
            UserEvent::Geometry(g, poll_started, owns_menu) => {
                let allowed = self.menu_focus.allowed;
                self.menu_focus.observe(poll_started, owns_menu);
                if allowed != self.menu_focus.allowed {
                    self.reset_menus();
                }
                let changed = self.geometry.as_ref() != Some(&g);
                if self.geometry.as_ref().is_some_and(|prev| prev.id != g.id) {
                    self.clean.valid = false;
                }
                self.candidate.confirm(poll_started, !changed && g.clear, &mut self.clean);
                let repaint = changed || self.settling;
                self.settling = changed;
                if changed {
                    self.popups.clone_from(&g.popups);
                    self.covers.clone_from(&g.covers);
                    self.popups_stale = true;
                    self.apply_crop(g.crop);
                    self.geometry = Some(g);
                } else if !self.is_wayland && !self.popup_surfaces.is_empty() {
                    // Without a window manager X11 can move the parent without
                    // a winit Moved event. Recheck its screen origin on this
                    // existing poll. Unchanged popup pixels need no new upload.
                    self.popups_stale = true;
                }
                if repaint {
                    self.mark_full();
                }
            }
            UserEvent::CropHint(c) => self.apply_crop(c),
            UserEvent::WlDrop(paths) => self.pending_drops.extend(paths),
            UserEvent::DragOutFiles(gesture, files) => self.finish_drag_out(gesture, files),
            UserEvent::X11DragDone(ok) => {
                vdebug!("X11 drag-out finished, dropped={ok}");
                self.x11_drag_active = false;
                if let (Some(hw), Some(p)) = (&self.win, self.cursor) {
                    hw.window.set_cursor(CursorIcon::Default);
                    if self.buttons == 0 {
                        self.update_cursor_icon(p);
                    }
                }
            }
            UserEvent::AppGone | UserEvent::Terminate => el.exit(),
            UserEvent::Fatal(e) => {
                self.fatal = Some(e);
                el.exit();
            }
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.win.as_ref().is_some_and(|hw| hw.window.id() != id) {
            let popup = self.popup_surfaces.iter().position(|ps| match &ps.kind {
                PopupKind::X11 { window, .. } => window.id() == id,
                PopupKind::Wl(_) => false,
            });
            if let Some(idx) = popup {
                self.popup_window_event(idx, event);
            }
            return;
        }
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::Resized(size) => {
                let user = self.expected_size != Some((size.width, size.height));
                self.expected_size = None;
                if user && self.is_seamless && !self.is_child && self.crop.is_some() {
                    self.last_user_resize = Some(Instant::now());
                    self.shared.user_resizing.store(true, Ordering::Relaxed);
                    if let Some(tx) = &self.agent_tx {
                        let _ = tx.send(AgentAction::Resize(size.width.max(160), size.height.max(100)));
                    }
                }
                self.popups_stale = true;
                self.mark_full();
            }
            WindowEvent::Moved(_) => self.popups_stale = true,
            WindowEvent::ScaleFactorChanged { mut inner_size_writer, .. } => {
                // Guest pixels stay 1:1 with physical pixels on every monitor.
                if let (true, Some(c)) = (self.is_seamless, self.crop) {
                    self.expected_size = Some((c.w, c.h));
                    let _ = inner_size_writer.request_inner_size(PhysicalSize::new(c.w, c.h));
                }
                // Popup sub-surfaces are laid out for the scale (or fall back in-window).
                self.popups_stale = true;
                self.mark_full();
            }
            WindowEvent::Occluded(hidden) => self.shared.hidden.store(hidden, Ordering::Relaxed),
            WindowEvent::Focused(f) => {
                self.shared.focused.store(f, Ordering::Relaxed);
                if !f {
                    self.shared.handoff_input.cancel();
                }
                self.menu_focus.set_focus(f);
                if f {
                    if let Some(tx) = &self.agent_tx {
                        let _ = tx.send(AgentAction::Focus);
                    }
                } else {
                    self.flush_held_inputs();
                }
                // Clipped in-window menus also follow keyboard focus.
                if self.is_seamless {
                    self.reset_menus();
                }
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                if !is_synthetic {
                    self.on_key(event);
                }
            }
            WindowEvent::CursorMoved { position, .. } => self.on_cursor_moved(position, true),
            WindowEvent::CursorLeft { .. } => {
                if self.buttons == 0 {
                    self.menubar_dwell_since = None;
                }
            }
            WindowEvent::MouseInput { state, button, .. } => self.on_mouse_button(state, button),
            WindowEvent::MouseWheel { delta, .. } => self.on_wheel(delta),
            WindowEvent::DroppedFile(path) => self.pending_drops.push(path),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.shared.closed() {
            el.exit();
            return;
        }
        if !self.pending_drops.is_empty() {
            let paths = std::mem::take(&mut self.pending_drops);
            let app = self.opts.seamless_app.clone();
            let ag = self.agent.clone();
            std::thread::spawn(move || handle_host_to_macos_drop(&paths, app.as_deref(), ag.as_ref()));
        }
        let mut wake = self.update_menubar();
        if let Some(ctx) = self.wl.as_mut() {
            for ev in ctx.dispatch() {
                self.on_wl_pointer(ev);
            }
        }
        if self.popups_stale {
            self.sync_popups(el);
        }
        // Wayland popups draw here; X11 popup windows draw on their own RedrawRequested.
        for idx in 0..self.popup_surfaces.len() {
            let ps = &self.popup_surfaces[idx];
            if ps.dirty && matches!(ps.kind, PopupKind::Wl(_)) {
                self.draw_popup(idx);
            }
        }
        if let Some(HostWin { window, presenter: Presenter::Wl(p), .. }) = &self.win
            && p.can_draw_again()
        {
            window.request_redraw();
        }
        // With no deadline, winit does not run this function for events of our own queue alone,
        // such as a buffer coming back. With one, any event wakes it at once.
        if self.waits_for_buffer() {
            let retry = Instant::now() + BUFFER_RETRY;
            wake = Some(wake.map_or(retry, |w: Instant| w.min(retry)));
        }
        if let Some(t) = self.last_user_resize {
            let settle = t + RESIZE_SETTLE;
            if Instant::now() >= settle {
                self.last_user_resize = None;
                self.shared.user_resizing.store(false, Ordering::Relaxed);
                self.snap_window_to_crop();
            } else {
                wake = Some(wake.map_or(settle, |w: Instant| w.min(settle)));
            }
        }
        el.set_control_flow(match wake {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.shutdown_inner();
    }
}

/// Replaces a long list of damage by its bounds, so that it cannot grow without end.
fn join_damage(damage: &mut Vec<Rect>) {
    if damage.len() > MAX_DAMAGE {
        let all = damage.iter().fold(Rect::default(), |a, r| a.union(r));
        *damage = vec![all];
    }
}

/// X11 window id (XID) of a winit window, `None` on Wayland.
fn x11_window_id(window: &Window) -> Option<u32> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok(),
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        _ => None,
    }
}

/// True when `p` lies more than `margin` px outside a `w x h` window.
fn outside_window(p: PhysicalPosition<f64>, w: u32, h: u32, margin: f64) -> bool {
    p.x < -margin || p.y < -margin || p.x > w as f64 + margin || p.y > h as f64 + margin
}

/// Whether an X11 compositing manager owns `_NET_WM_CM_S<screen>`: only then are ARGB
/// windows blended, so rounded corners would otherwise show as black squares.
fn x11_compositing() -> bool {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    let Ok((conn, screen)) = x11rb::connect(None) else {
        return false;
    };
    let name = format!("_NET_WM_CM_S{screen}");
    let atom = match conn.intern_atom(true, name.as_bytes()).ok().and_then(|c| c.reply().ok()) {
        Some(r) if r.atom != 0 => r.atom,
        _ => return false,
    };
    let owner = conn.get_selection_owner(atom).ok().and_then(|c| c.reply().ok());
    let _ = conn.flush();
    owner.is_some_and(|r| r.owner != 0)
}

/// Copy host files into the drops staging folder served to macOS and ask the agent to drop
/// them on the target app (same flow as the Windows viewer).
fn handle_host_to_macos_drop(paths: &[PathBuf], target_app: Option<&str>, agent: Option<&AgentClient>) {
    let drop_dir = wsm_core::default_data_dir().join("drops").join("to-macos");
    let _ = std::fs::create_dir_all(&drop_dir);
    let mut names = Vec::new();
    for src in paths {
        let Some(name) = src.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let dst = drop_dir.join(name);
        if copy_recursively(src, &dst).is_ok() {
            names.push(name.to_string());
        }
    }
    if let Some(ag) = agent
        && !names.is_empty() {
            let _ = ag.drop_files(target_app, &names);
        }
}

fn copy_recursively(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_recursively(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        std::fs::copy(src, dst).map(|_| ())
    } else {
        Ok(())
    }
}

static SIGNAL_PIPE_W: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn on_terminate_signal(_sig: libc::c_int) {
    let fd = SIGNAL_PIPE_W.load(Ordering::Relaxed);
    if fd >= 0 {
        let b = [1u8];
        // Async-signal-safe: a single write to the self-pipe.
        unsafe {
            libc::write(fd, b.as_ptr().cast(), 1);
        }
    }
}

/// Turn Ctrl+C / SIGTERM / SIGHUP into a clean close (so the macOS app is closed and held
/// keys are released, like closing the window). A second signal uses the default action.
fn spawn_signal_watcher(proxy: EventLoopProxy<UserEvent>) {
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    let (rfd, wfd) = (fds[0], fds[1]);
    unsafe {
        libc::fcntl(rfd, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(wfd, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(wfd, libc::F_SETFL, libc::O_NONBLOCK);
    }
    SIGNAL_PIPE_W.store(wfd, Ordering::Relaxed);
    const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
    unsafe {
        for sig in SIGNALS {
            libc::signal(sig, on_terminate_signal as *const () as libc::sighandler_t);
        }
    }
    std::thread::spawn(move || {
        let mut b = [0u8; 8];
        loop {
            let n = unsafe { libc::read(rfd, b.as_mut_ptr().cast(), b.len()) };
            if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        unsafe {
            for sig in SIGNALS {
                libc::signal(sig, libc::SIG_DFL);
            }
        }
        let _ = proxy.send_event(UserEvent::Terminate);
    });
}

/// Keep `wsmd` from auto-pausing the VM while a viewer is open.
fn spawn_heartbeat(shared: Arc<Shared>, control_addr: String) {
    std::thread::spawn(move || {
        use std::io::Write;
        use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
        let addr: Option<SocketAddr> = control_addr
            .to_socket_addrs()
            .ok()
            .and_then(|mut a| a.next());
        let send = || {
            if let Some(a) = addr
                && let Ok(mut s) = TcpStream::connect_timeout(&a, Duration::from_millis(400)) {
                    let _ = s.set_write_timeout(Some(Duration::from_millis(400)));
                    if let Ok(line) =
                        wsm_daemon::request_line(&wsm_daemon::DaemonRequest::Heartbeat)
                    {
                        let _ = s.write_all(line.as_bytes());
                    }
                }
        };
        send();
        let mut ticks = 0u32;
        while !shared.closed() {
            std::thread::sleep(Duration::from_secs(1));
            ticks += 1;
            if ticks >= 15 {
                ticks = 0;
                send();
            }
        }
    });
}

/// Resolve the bundle id of the macOS app receiving our keys, for the remap exemptions.
/// Seamless: the tracked app. Desktop: the frontmost app, polled.
fn spawn_bundle_resolver(shared: Arc<Shared>, agent: AgentClient, app: Option<String>, owner: Option<String>) {
    std::thread::spawn(move || {
        let looks_like_bundle = |s: &str| s.contains('.') && !s.contains(' ') && !s.contains('/');
        let mut map: HashMap<String, String> = HashMap::new();
        if let Ok(apps) = agent.list_installed_apps() {
            for a in apps {
                map.insert(a.name.to_ascii_lowercase(), a.bundle_id.clone());
                map.insert(a.display_name.to_ascii_lowercase(), a.bundle_id);
            }
        }
        let lookup = |name: &str| -> Option<String> {
            if looks_like_bundle(name) {
                return Some(name.to_string());
            }
            let n = name.trim_end_matches(".app").to_ascii_lowercase();
            let n = n.rsplit('/').next().unwrap_or(&n).to_string();
            map.get(&n).cloned()
        };
        if let Some(app) = app {
            let b = owner.as_deref().and_then(lookup).or_else(|| lookup(&app));
            *shared.bundle_id.lock().unwrap_or_else(|e| e.into_inner()) = b;
            return;
        }
        while !shared.closed() {
            if let Ok(wins) = agent.list_windows() {
                let front = wins.iter().find(|w| w.layer == 0).map(|w| w.owner.clone());
                let b = front.as_deref().and_then(lookup);
                *shared.bundle_id.lock().unwrap_or_else(|e| e.into_inner()) = b;
            }
            std::thread::sleep(Duration::from_millis(1500));
        }
    });
}

/// Programmatic resize / focus requests to the agent, coalesced.
fn spawn_agent_worker(
    shared: Arc<Shared>,
    proxy: EventLoopProxy<UserEvent>,
    agent: AgentClient,
    app: String,
) -> Sender<AgentAction> {
    let (tx, rx): (Sender<AgentAction>, Receiver<AgentAction>) = unbounded();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            if shared.closed() {
                break;
            }
            let mut resize = None;
            let mut focus = false;
            let mut handle = |a: AgentAction| match a {
                AgentAction::Resize(w, h) => resize = Some((w, h)),
                AgentAction::Focus => focus = true,
            };
            handle(first);
            // Let a burst of resize steps settle, then apply only the latest.
            std::thread::sleep(Duration::from_millis(60));
            while let Ok(more) = rx.try_recv() {
                handle(more);
            }
            if focus && shared.focused.load(Ordering::Relaxed) {
                let _ = agent.focus_app(&app);
            }
            if let Some((w, h)) = resize
                && let Ok(Some(win)) = agent.resize_window(&app, w, h) {
                    let _ = proxy.send_event(UserEvent::CropHint(Rect::new(
                        win.x.max(0) as u32,
                        win.y.max(0) as u32,
                        win.w.max(120),
                        win.h.max(80),
                    )));
                }
        }
    });
    tx
}

/// Two-way text clipboard (every 350 ms) plus macOS exported files (every 3 s).
fn spawn_clipboard_sync(shared: Arc<Shared>, agent: AgentClient, state: Arc<Mutex<ClipState>>) -> Sender<ClipCmd> {
    let (tx, rx) = unbounded::<ClipCmd>();
    std::thread::spawn(move || {
        let mut cb = match arboard::Clipboard::new() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{}", tr!("wsm: host clipboard unavailable, clipboard sync disabled ({})", e));
                return;
            }
        };
        // Initial handshake: seed macOS with host text, otherwise adopt the macOS baseline.
        let host = cb.get_text().unwrap_or_default();
        if !host.is_empty() {
            if let Ok(mc) = agent.set_clipboard_text(&host)
                && let Ok(mut st) = state.lock() {
                    *st = ClipState {
                        last_host: host.clone(),
                        mac_count: mc,
                        synced: host,
                    };
                }
        } else if let Ok((mc, _)) = agent.get_clipboard_text()
            && let Ok(mut st) = state.lock() {
                st.mac_count = mc;
            }

        let mac_to_host = |cb: &mut arboard::Clipboard| {
            if let Ok((mc, mtxt)) = agent.get_clipboard_text() {
                let Ok(mut st) = state.lock() else { return };
                if mc != st.mac_count {
                    st.mac_count = mc;
                    if !mtxt.is_empty() && mtxt != st.synced && cb.set_text(mtxt.clone()).is_ok() {
                        st.last_host = mtxt.clone();
                        st.synced = mtxt;
                    }
                }
            }
        };
        let mut last_files: Vec<String> = Vec::new();
        let mut last_file_poll = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(350)) {
                Ok(ClipCmd::PollMacSoon) => {
                    for _ in 0..2 {
                        std::thread::sleep(Duration::from_millis(90));
                        mac_to_host(&mut cb);
                    }
                    continue;
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
            if shared.closed() {
                break;
            }
            // 1. Host -> macOS
            if let Ok(htxt) = cb.get_text() {
                let push = state
                    .lock()
                    .map(|st| htxt != st.last_host && !htxt.is_empty() && htxt != st.synced)
                    .unwrap_or(false);
                if let Ok(mut st) = state.lock() {
                    st.last_host = htxt.clone();
                }
                if push
                    && let Ok(mc) = agent.set_clipboard_text(&htxt) {
                        if let Ok(mut st) = state.lock() {
                            st.mac_count = mc;
                            st.synced = htxt;
                        }
                        continue;
                    }
            }
            // 2. macOS -> host
            mac_to_host(&mut cb);
            // 3. macOS exported file clipboard
            if last_file_poll.elapsed() >= Duration::from_secs(3) {
                last_file_poll = Instant::now();
                if let Ok(files) = agent.get_clipboard_files() {
                    let existing: Vec<String> =
                        files.into_iter().filter(|f| Path::new(f).exists()).collect();
                    if !existing.is_empty() && existing != last_files {
                        let _ = cb.set().file_list(&existing);
                        if let Ok(mut st) = state.lock() {
                            st.last_host = cb.get_text().unwrap_or_default();
                        }
                        last_files = existing;
                    }
                }
            }
        }
    });
    tx
}

struct TrackerCtx {
    shared: Arc<Shared>,
    proxy: EventLoopProxy<UserEvent>,
    agent: AgentClient,
    app_name: String,
    current_wid: Option<u32>,
    owner: Option<String>,
    is_child: bool,
    handoff: bool,
    windows_frame: bool,
    instance_addr: String,
    fb: Arc<Mutex<Framebuffer>>,
    children: Arc<Mutex<Vec<std::process::Child>>>,
}

/// Seamless window geometry, occlusion, popup and child-window tracker (port of the
/// Windows viewer's tracker thread).
fn spawn_tracker(ctx: TrackerCtx) {
    std::thread::spawn(move || {
        let TrackerCtx {
            shared,
            proxy,
            agent,
            app_name,
            mut current_wid,
            owner,
            is_child,
            handoff,
            windows_frame,
            instance_addr,
            fb,
            children,
        } = ctx;
        let mut missing = 0u32;
        let mut handoffs = crate::handoff::Handoffs::new(crate::viewer::viewer_config().interop);
        let mut spawned: HashSet<u32> = HashSet::new();
        let mut last_geom: Option<Geometry> = None;
        let mut last_fs_escape = Instant::now() - Duration::from_secs(10);
        let mut last_clamp = Instant::now() - Duration::from_secs(10);
        let mut last_tile = Instant::now() - Duration::from_secs(10);
        let mut app_lower = owner.unwrap_or_else(|| app_name.clone()).to_ascii_lowercase();
        let mut menu_recent_until = Instant::now();

        while !shared.closed() {
            let fast = shared.user_resizing.load(Ordering::Relaxed)
                || shared.menubar_active.load(Ordering::Relaxed)
                || Instant::now() < menu_recent_until;
            std::thread::sleep(Duration::from_millis(if fast { 60 } else { 180 }));
            let poll_started = Instant::now();
            let Ok(stack) = agent.window_stack() else {
                let _ = proxy.send_event(UserEvent::MenuOwnerUnknown);
                continue;
            };
            let all = &stack.windows;
            if let Some(id) = current_wid {
                handoffs.poll(&stack, id, &app_lower, &shared.handoff_input, windows_frame, &instance_addr);
            }
            let normal: Vec<&GuestWindowInfo> = all.iter()
                .filter(|w| crate::handoff::track_window(w, current_wid)).collect();
            let my_pos = match current_wid {
                Some(wid) => normal.iter().position(|w| w.id == wid).or_else(|| {
                    if is_child { None } else { select_primary_window_index(&normal, &app_lower) }
                }),
                None => select_primary_window_index(&normal, &app_lower),
            };
            let Some(my_idx) = my_pos else {
                let _ = proxy.send_event(UserEvent::MenuOwnerUnknown);
                missing += 1;
                if missing >= if is_child { 2 } else { 3 } {
                    let _ = proxy.send_event(UserEvent::AppGone);
                    break;
                }
                continue;
            };
            missing = 0;
            let win = normal[my_idx];
            current_wid = Some(win.id);
            app_lower = win.owner.to_ascii_lowercase();
            let (fw, fh) = {
                let g = fb.lock().unwrap_or_else(|e| e.into_inner());
                (g.width, g.height)
            };

            // Higher-z windows of other apps (never same-app attached sheets) become covers.
            let mut covers = Vec::new();
            let (my_x, my_y) = (win.x.max(0), win.y.max(0));
            let (my_w, my_h) = (win.w.max(120) as i32, win.h.max(80) as i32);
            for higher in &normal[..my_idx] {
                if higher.id == win.id {
                    continue;
                }
                if higher.owner.eq_ignore_ascii_case(&win.owner)
                    && classify_same_app_child(higher, win, true) != ChildWindowRole::DetachedWindow
                {
                    continue;
                }
                let (side, below) = (24, 38);
                let x0 = (higher.x - side - my_x).clamp(0, my_w);
                let y0 = (higher.y - side - my_y).clamp(0, my_h);
                let x1 = (higher.x + higher.w as i32 + side - my_x).clamp(0, my_w);
                let y1 = (higher.y + higher.h as i32 + below - my_y).clamp(0, my_h);
                if x0 < x1 && y0 < y1 {
                    covers.push(Rect::new(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32));
                }
            }

            let mb_h = shared.menubar_h.load(Ordering::Relaxed) as i32;
            let menu_open = shared.menubar_active.load(Ordering::Relaxed);
            let popups = app_popups(all, win, is_child && !handoff, mb_h, menu_open);
            if !popups.is_empty() {
                menu_recent_until = Instant::now() + Duration::from_secs(3);
            }

            // Accidental macOS native fullscreen (Ctrl+Cmd+F): leave it again.
            if win.x == 0 && win.y == 0 && win.w >= fw && win.h >= fh && last_fs_escape.elapsed() > Duration::from_secs(4) {
                last_fs_escape = Instant::now();
                let w = shared.writer();
                for (down, ks) in [(true, 0xFFE3), (true, 0xFFEB), (true, 0x66), (false, 0x66), (false, 0xFFEB), (false, 0xFFE3)] {
                    let _ = w.key_event(down, ks);
                }
            }

            let off_screen = win.x < 0 || win.y < 25 || (win.x as i64 + win.w as i64) > fw as i64 || (win.y as i64 + win.h as i64) > fh as i64;
            if off_screen && !is_child && !shared.user_resizing.load(Ordering::Relaxed) && last_clamp.elapsed() > Duration::from_millis(400) {
                last_clamp = Instant::now();
                let _ = agent.clamp_window(&app_name);
            }
            let crop = clamp_crop(win.x, win.y, win.w, win.h, fw, fh);
            let prev_crop = last_geom.as_ref().map(|g| g.crop);
            let geom = Geometry {
                id: win.id,
                order: all.iter().map(|w| (w.id, w.x, w.y, w.w, w.h)).collect(),
                clear: !off_screen && my_idx == 0 && covers.is_empty() && popups.is_empty(),
                // Keep the last clean crop while the window is (transiently) off-screen.
                crop: if off_screen { prev_crop.unwrap_or(crop) } else { crop },
                covers,
                popups,
            };
            last_geom = Some(geom.clone());
            let _ = proxy.send_event(UserEvent::Geometry(geom, poll_started, stack.owns_menu(win)));

            if is_child {
                continue;
            }
            // Detached secondary windows get their own host window process.
            let app_wins: Vec<&GuestWindowInfo> = normal
                .iter()
                .enumerate()
                .filter(|(idx, w)| {
                    w.owner.eq_ignore_ascii_case(&app_lower)
                        && (w.id == win.id || classify_same_app_child(w, win, *idx < my_idx) == ChildWindowRole::DetachedWindow)
                })
                .map(|(_, w)| *w)
                .collect();
            let active: HashSet<u32> = app_wins.iter().map(|w| w.id).collect();
            spawned.retain(|id| active.contains(id));
            let mut new_child = false;
            for child in app_wins.iter().filter(|w| w.id != win.id) {
                if spawned.insert(child.id) {
                    new_child = true;
                    if let Ok(exe) = std::env::current_exe() {
                        let mut cmd = crate::viewer::detached_command(
                            &exe, crate::CONFIG_PATH.get().map(|p| p.as_path()),
                            &app_name, crate::viewer::BoundWindow { id: child.id, handoff: false }, windows_frame,
                        );
                        if let Ok(p) = cmd.spawn() {
                            children.lock().unwrap_or_else(|e| e.into_inner()).push(p);
                        }
                    }
                }
            }
            let overlap = app_wins.iter().enumerate().any(|(i, a)| {
                app_wins[i + 1..].iter().any(|b| {
                    a.x < b.x + b.w as i32 && a.x + a.w as i32 > b.x && a.y < b.y + b.h as i32 && a.y + a.h as i32 > b.y
                })
            });
            let has_overlap = overlap || (new_child && app_wins.len() >= 2);
            let busy = shared.user_resizing.load(Ordering::Relaxed) || shared.held_buttons.load(Ordering::Relaxed) != 0;
            if has_overlap && !busy && (new_child || last_tile.elapsed() >= Duration::from_millis(1800)) {
                last_tile = Instant::now();
                if let Ok(moves) = agent.tile_app_windows(&app_name) {
                    hid_tile(&shared.writer(), &moves, fw, fh);
                    if !moves.is_empty() {
                        std::thread::sleep(Duration::from_millis((moves.len() as u64 * 450).min(1500)));
                        last_tile = Instant::now();
                    }
                }
            }
        }
    });
}

/// Perform the agent's tiling plan with real HID drags (macOS ignores AX moves for some apps).
fn hid_tile(w: &RfbWriter, moves: &[wsm_integration::agent::HidTileMove], fw: u32, fh: u32) {
    let max_x = (fw as i32 - 1).max(1);
    let max_y = (fh as i32 - 1).max(1);
    let drag = |sx: i32, sy: i32, ex: i32, ey: i32, hover_ms: u64| {
        let p = |x: i32, y: i32| (x.clamp(0, max_x) as u16, y.clamp(25, max_y) as u16);
        let (a, b) = p(sx, sy);
        let _ = w.pointer_event(0, a, b);
        std::thread::sleep(Duration::from_millis(hover_ms));
        let _ = w.pointer_event(1, a, b);
        std::thread::sleep(Duration::from_millis(20));
        for s in 1..=8 {
            let (x, y) = p(sx + (ex - sx) * s / 8, sy + (ey - sy) * s / 8);
            let _ = w.pointer_event(1, x, y);
            std::thread::sleep(Duration::from_millis(14));
        }
        std::thread::sleep(Duration::from_millis(25));
        let (x, y) = p(ex, ey);
        let _ = w.pointer_event(0, x, y);
        std::thread::sleep(Duration::from_millis(90));
    };
    for m in moves {
        let mut cur_x = m.fx;
        let mut cur_w = m.fw;
        let need_w = (m.fw - m.tw).abs() > 16;
        let need_h = (m.fh - m.th).abs() > 16;
        if need_w || need_h {
            if !need_w {
                let sx = m.fx + m.fw / 2;
                drag(sx, m.fy + m.fh - 1, sx, m.fy + m.th - 1, 75);
            } else if m.fx + m.fw >= max_x - 3 && m.tw < m.fw {
                drag(m.fx + 2, m.fy + m.fh - 2, m.fx + (m.fw - m.tw) + 2, m.fy + m.th - 2, 75);
                cur_x = m.fx + (m.fw - m.tw);
                cur_w = m.tw;
            } else {
                drag(m.fx + m.fw - 2, m.fy + m.fh - 2, m.fx + m.tw - 2, m.fy + m.th - 2, 75);
                cur_w = m.tw;
            }
        }
        if (cur_x - m.tx).abs() > 16 || (m.fy - m.ty).abs() > 16 {
            drag(cur_x + cur_w / 2, m.fy + 14, m.tx + m.tw / 2, m.ty + 14, 50);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_does_not_require_the_x11_keyboard_library() {
        let select = |vars: &[&str]| display_server(|key| vars.contains(&key));
        assert_eq!(select(&[]), None);
        assert_eq!(select(&["DISPLAY"]), Some(DisplayServer::X11));
        assert_eq!(select(&["DISPLAY", "WAYLAND_DISPLAY"]), Some(DisplayServer::Wayland));
        assert_eq!(select(&["WAYLAND_SOCKET"]), Some(DisplayServer::Wayland));
    }

    #[test]
    fn x11_popup_tracks_parent_across_monitors_without_guest_damage() {
        let p = Placed::new((-15, 35), (120, 100, 200, 80), (1920, 1080)).unwrap();
        let pos = PhysicalPosition::new;
        assert_eq!(x11_popup_position(pos(100, 120), &p), pos(85, 155));
        assert_eq!(x11_popup_position(pos(-1024, 40), &p), pos(-1039, 75));
        assert_eq!(p.to_guest(-15, 35), (120, 100));
    }

    #[test]
    fn damage_of_frames_not_drawn_yet_is_joined_and_none_is_lost() {
        let mut damage = Vec::new();
        for i in 0..10 * MAX_DAMAGE as u32 {
            damage.push(Rect::new(i, 2 * i, 3, 4));
            join_damage(&mut damage);
            assert!(damage.len() <= MAX_DAMAGE);
        }
        let all = damage.iter().fold(Rect::default(), |a, r| a.union(r));
        let last = 10 * MAX_DAMAGE as u32 - 1;
        assert_eq!(all, Rect::new(0, 0, last + 3, 2 * last + 4));
    }

    #[test]
    fn crop_is_clamped_inside_the_framebuffer() {
        assert_eq!(clamp_crop(-20, 10, 500, 400, 1920, 1080), Rect::new(0, 10, 500, 400));
        assert_eq!(clamp_crop(1800, 1000, 500, 400, 1920, 1080), Rect::new(1800, 1000, 120, 80));
        assert_eq!(clamp_crop(5000, 5000, 10, 10, 1920, 1080), Rect::new(1919, 1079, 1, 1));
    }

    #[test]
    fn drag_out_starts_only_past_the_margin() {
        let p = |x, y| PhysicalPosition::new(x, y);
        assert!(!outside_window(p(-5.0, 10.0), 400, 300, 6.0));
        assert!(!outside_window(p(405.0, 305.0), 400, 300, 6.0));
        assert!(outside_window(p(-7.0, 10.0), 400, 300, 6.0));
        assert!(outside_window(p(100.0, 307.0), 400, 300, 6.0));
    }

    #[test]
    fn the_button_is_released_after_the_drag_is_cancelled() {
        let (tx, rx) = unbounded();
        let release = Step::Pointer { mask: 0 };
        for step in cancel_drag(&[keymap::XK_SHIFT_L]).into_iter().chain([release]) {
            tx.send((step, (5, 5))).unwrap();
        }
        // A move right after it must not overtake the release.
        tx.send((release, (9, 9))).unwrap();
        drop(tx);
        let sent = std::cell::RefCell::new(Vec::new());
        play_input(rx, |step, at| sent.borrow_mut().push((step, at, Instant::now())));
        let sent = sent.into_inner();
        assert_eq!(sent.len(), 5);
        assert_eq!(sent[2].0, Step::Key { down: false, keysym: keymap::XK_ESCAPE });
        assert_eq!((sent[3].0, sent[3].1), (release, (5, 5)));
        assert!(sent[3].2 - sent[2].2 >= Duration::from_millis(100));
        assert_eq!(sent[4].1, (9, 9));
    }

    #[test]
    fn loopback_addresses_skip_zlib() {
        assert!(!rfb_options_for("127.0.0.1:5900").encodings.contains(&rfb::ENC_ZLIB));
        assert!(rfb_options_for("172.20.0.1:5900").encodings.contains(&rfb::ENC_ZLIB));
    }

    #[test]
    fn drops_copy_directories_recursively() {
        let root = std::env::temp_dir().join(format!("orchard-drop-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src/sub")).unwrap();
        std::fs::write(root.join("src/sub/a.txt"), b"hi").unwrap();
        copy_recursively(&root.join("src"), &root.join("dst")).unwrap();
        assert_eq!(std::fs::read(root.join("dst/sub/a.txt")).unwrap(), b"hi");
        let _ = std::fs::remove_dir_all(&root);
    }
}
