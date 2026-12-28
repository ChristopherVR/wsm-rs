//! Direct Wayland protocol use next to winit, for what winit 0.30 and softbuffer 0.4 cannot do:
//!
//! - ARGB8888 `wl_shm` presentation. softbuffer always attaches XRGB8888 buffers on Wayland,
//!   so a borderless window can never show the rounded macOS window corners.
//! - `wl_subsurface` popups. Wayland clients cannot position top-level windows and winit has
//!   no `xdg_popup` support, but a sub-surface may be placed anywhere relative to its parent,
//!   including outside it, so macOS menus can hang below a short window like on macOS. Any
//!   output scale works: integer scales through `set_buffer_scale`, fractional ones through
//!   `wp_viewporter` (see [`SubsurfaceGeom`]).
//! - A drop target (`wl_data_device`) and a file drag source: winit has no Wayland DnD.
//!
//! Everything lives on a private event queue of winit's own display connection. The queue is
//! dispatched from `about_to_wait`, which winit runs after every wake-up of its loop, including
//! the reads of the shared Wayland socket that also fill this queue.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer, wl_data_source,
    wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, event_created_child};
use winit::event_loop::OwnedDisplayHandle;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;

use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};

use super::compose::SubsurfaceGeom;
use super::dnd;
use crate::rfb::Rect;

const URI_LIST: &str = "text/uri-list";
const PLAIN_UTF8: &str = "text/plain;charset=utf-8";
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

/// Receives the local paths of a completed drop (called from a reader thread).
pub type DropSink = Arc<dyn Fn(Vec<PathBuf>) + Send + Sync>;

/// Pointer input on one of our own (non-winit) surfaces. Coordinates are surface-local.
#[derive(Debug, Clone, PartialEq)]
pub enum PointerEv {
    Motion { surface: ObjectId, x: f64, y: f64 },
    Leave { surface: ObjectId },
    /// RFB button bit (1 left, 2 middle, 4 right).
    Button { surface: ObjectId, bit: u8, pressed: bool },
    /// Scroll in winit's sign convention (positive y = up): lines when `lines`, else pixels.
    Scroll { surface: ObjectId, dx: f64, dy: f64, lines: bool },
}

struct State {
    events: Vec<PointerEv>,
    pointer: Option<wl_pointer::WlPointer>,
    focus: Option<wl_surface::WlSurface>,
    buttons_down: u32,
    /// Serial and surface of the press that holds the current implicit grab.
    press: Option<(u32, wl_surface::WlSurface)>,
    /// A discrete (wheel click) axis event was seen in this frame, per axis.
    discrete: [bool; 2],
    dnd_offer: Option<wl_data_offer::WlDataOffer>,
    selection_offer: Option<wl_data_offer::WlDataOffer>,
    drop_sink: DropSink,
}

pub struct WlCtx {
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    state: State,
    conn: Connection,
    shm: wl_shm::WlShm,
    compositor: wl_compositor::WlCompositor,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    ddm: Option<wl_data_device_manager::WlDataDeviceManager>,
    data_device: Option<wl_data_device::WlDataDevice>,
    _seat: Option<wl_seat::WlSeat>,
    /// Keeps winit's display connection alive for as long as our proxies exist.
    _display: OwnedDisplayHandle,
}

impl WlCtx {
    /// Attach to winit's Wayland connection. `None` on X11 or if a required global is missing.
    pub fn new(display: OwnedDisplayHandle, drop_sink: DropSink) -> Option<Self> {
        let raw = display.display_handle().ok()?.as_raw();
        let RawDisplayHandle::Wayland(h) = raw else {
            return None;
        };
        // SAFETY: the pointer is winit's live `wl_display`, kept alive by `_display`, which is
        // dropped after every proxy of this connection.
        let backend = unsafe { Backend::from_foreign_display(h.display.as_ptr().cast()) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
        let qh = queue.handle();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).ok()?;
        let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).ok()?;
        let subcompositor = globals.bind(&qh, 1..=1, ()).ok();
        let viewporter = globals.bind(&qh, 1..=1, ()).ok();
        let ddm: Option<wl_data_device_manager::WlDataDeviceManager> = globals.bind(&qh, 1..=3, ()).ok();
        // Version 7 at most: v8 replaces wheel `axis_discrete` with `axis_value120`.
        let seat: Option<wl_seat::WlSeat> = globals.bind(&qh, 1..=7, ()).ok();
        let data_device = match (&ddm, &seat) {
            (Some(m), Some(s)) => Some(m.get_data_device(s, &qh, ())),
            _ => None,
        };
        let mut state = State {
            events: Vec::new(),
            pointer: None,
            focus: None,
            buttons_down: 0,
            press: None,
            discrete: [false; 2],
            dnd_offer: None,
            selection_offer: None,
            drop_sink,
        };
        // Seat capabilities arrive in this round trip and create our pointer.
        queue.roundtrip(&mut state).ok()?;
        Some(Self {
            queue,
            qh,
            state,
            conn,
            shm,
            compositor,
            subcompositor,
            viewporter,
            ddm,
            data_device,
            _seat: seat,
            _display: display,
        })
    }

    /// Process queued events; returns pointer input for our own surfaces.
    pub fn dispatch(&mut self) -> Vec<PointerEv> {
        let _ = self.queue.dispatch_pending(&mut self.state);
        let _ = self.conn.flush();
        std::mem::take(&mut self.state.events)
    }

    pub fn has_subsurfaces(&self) -> bool {
        self.subcompositor.is_some()
    }

    /// Sub-surface layout of a `w x h` popup at physical window offset `(x, y)` on a window
    /// at `scale`, or `None` if this compositor cannot show it pixel-exact at that scale.
    pub fn popup_geom(&self, x: i32, y: i32, w: u32, h: u32, scale: f64) -> Option<SubsurfaceGeom> {
        SubsurfaceGeom::new(x, y, w, h, scale, self.compositor.version() >= 3, self.viewporter.is_some())
    }

    /// New desynchronized sub-surface of `parent` for a popup, laid out by `geom`.
    pub fn create_popup(&self, parent: &wl_surface::WlSurface, geom: SubsurfaceGeom) -> Option<WlPopup> {
        let sc = self.subcompositor.as_ref()?;
        let surface = self.compositor.create_surface(&self.qh, ());
        let sub = sc.get_subsurface(&surface, parent, &self.qh, ());
        sub.set_desync();
        let mut popup = WlPopup {
            presenter: ShmPresenter::new(surface),
            sub,
            viewport: None,
            pos: None,
            geom,
        };
        popup.configure(self, geom, true);
        Some(popup)
    }

    /// True while a button press on one of our surfaces holds an implicit grab, so a drag
    /// may be started from it.
    pub fn can_start_drag(&self) -> bool {
        self.data_device.is_some() && self.ddm.is_some() && self.state.press.is_some() && self.state.buttons_down > 0
    }

    /// Start a host drag of local files from the surface holding the current press.
    pub fn start_file_drag(&mut self, paths: &[PathBuf]) -> bool {
        let (Some(ddm), Some(dev), Some((serial, origin))) = (&self.ddm, &self.data_device, &self.state.press) else {
            return false;
        };
        let data = SourceData {
            uri_list: dnd::file_uri_list(paths),
            plain: paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n"),
        };
        let source = ddm.create_data_source(&self.qh, data);
        source.offer(URI_LIST.into());
        source.offer(PLAIN_UTF8.into());
        if source.version() >= 3 {
            source.set_actions(DndAction::Copy);
        }
        dev.start_drag(Some(&source), origin, None, *serial);
        // The compositor now owns the pointer: our press is over.
        self.state.press = None;
        self.state.buttons_down = 0;
        let _ = self.conn.flush();
        true
    }
}

/// A popup sub-surface with its own buffers.
pub struct WlPopup {
    pub presenter: ShmPresenter,
    sub: wl_subsurface::WlSubsurface,
    viewport: Option<wp_viewport::WpViewport>,
    pos: Option<(i32, i32)>,
    geom: SubsurfaceGeom,
}

impl WlPopup {
    /// Apply a new layout. Buffer scale and viewport apply with the popup's next commit (its
    /// next draw, which must use a `geom.buf` sized buffer); the position applies on the
    /// parent's next commit. Returns true when the position changed (the caller must then
    /// commit the parent).
    pub fn configure(&mut self, ctx: &WlCtx, geom: SubsurfaceGeom, initial: bool) -> bool {
        let surface = &self.presenter.surface;
        if (initial || geom.buffer_scale != self.geom.buffer_scale) && surface.version() >= 3 {
            surface.set_buffer_scale(geom.buffer_scale);
        }
        match (geom.dest, &self.viewport, &ctx.viewporter) {
            (Some((w, h)), Some(vp), _) => vp.set_destination(w, h),
            (Some((w, h)), None, Some(vpr)) => {
                let vp = vpr.get_viewport(surface, &ctx.qh, ());
                vp.set_destination(w, h);
                self.viewport = Some(vp);
            }
            // Unset: the buffer scale alone sizes the surface again.
            (None, Some(vp), _) => vp.set_destination(-1, -1),
            _ => {}
        }
        self.geom = geom;
        let (x, y) = geom.pos;
        if self.pos == Some((x, y)) {
            return false;
        }
        self.pos = Some((x, y));
        self.sub.set_position(x, y);
        true
    }

    pub fn geom(&self) -> SubsurfaceGeom {
        self.geom
    }

    pub fn surface_id(&self) -> ObjectId {
        self.presenter.surface.id()
    }

    pub fn destroy(mut self) {
        self.presenter.bufs.clear();
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
        self.sub.destroy();
        self.presenter.surface.destroy();
    }
}

/// The most buffers one surface gets. Most compositors need two. One may keep the buffer it drew
/// last and the one after it, for example KWin while another window covers ours.
const MAX_BUFFERS: usize = 4;

/// Why [`ShmPresenter::frame`] has no buffer to draw in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFrame {
    /// The compositor holds every buffer. Keep the damage and draw once
    /// [`ShmPresenter::can_draw_again`] says so.
    Busy,
    /// A buffer of this size cannot be made.
    Failed,
}

/// What to draw the next frame in.
#[derive(Debug, PartialEq, Eq)]
enum Pick {
    Reuse(usize),
    New,
    Busy,
}

/// Chooses from a surface's buffers, given as (released by the compositor, age): the free one
/// with the latest frame, which needs the least redrawing, or a new one up to [`MAX_BUFFERS`].
/// Never waits: a compositor may keep a buffer for as long as it likes, and this runs on the
/// thread that handles the window's input (reims-vgpu's desktop app froze that way on KWin).
fn pick_buffer(bufs: impl Iterator<Item = (bool, u8)>) -> Pick {
    let mut count = 0;
    let mut best: Option<(u16, usize)> = None;
    for (i, (released, age)) in bufs.enumerate() {
        count += 1;
        let rank = if age == 0 { u16::MAX } else { u16::from(age) };
        if released && best.is_none_or(|(b, _)| rank < b) {
            best = Some((rank, i));
        }
    }
    match best {
        Some((_, i)) => Pick::Reuse(i),
        None if count < MAX_BUFFERS => Pick::New,
        None => Pick::Busy,
    }
}

/// ARGB8888 (premultiplied) shared-memory presenter for one `wl_surface`, with buffer ages
/// like softbuffer's so partial redraws stay correct.
pub struct ShmPresenter {
    surface: wl_surface::WlSurface,
    bufs: Vec<ShmBuf>,
    cur: Option<usize>,
    /// The last [`Self::frame`] found every buffer busy, so a frame is still to be drawn.
    waiting: bool,
}

impl ShmPresenter {
    fn new(surface: wl_surface::WlSurface) -> Self {
        Self {
            surface,
            bufs: Vec::new(),
            cur: None,
            waiting: false,
        }
    }

    /// Presenter for a winit window's own surface (`None` unless it is a Wayland window).
    pub fn for_window(ctx: &WlCtx, window: &Window) -> Option<Self> {
        let raw = window.window_handle().ok()?.as_raw();
        let RawWindowHandle::Wayland(h) = raw else {
            return None;
        };
        // SAFETY: winit's live `wl_surface`; the window outlives this presenter.
        let id = unsafe { ObjectId::from_ptr(wl_surface::WlSurface::interface(), h.surface.as_ptr().cast()) }.ok()?;
        let surface = wl_surface::WlSurface::from_id(&ctx.conn, id).ok()?;
        Some(Self::new(surface))
    }

    pub fn surface(&self) -> &wl_surface::WlSurface {
        &self.surface
    }

    /// A free `w x h` back buffer and its age (0: undefined content, n: holds the frame
    /// presented n frames ago). Never waits for the compositor: see [`NoFrame::Busy`].
    pub fn frame(&mut self, ctx: &mut WlCtx, w: u32, h: u32) -> Result<(&mut [u32], u8), NoFrame> {
        self.waiting = false;
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return Err(NoFrame::Failed);
        }
        let _ = ctx.queue.dispatch_pending(&mut ctx.state);
        let idx = match pick_buffer(self.bufs.iter().map(|b| (b.released.load(Ordering::SeqCst), b.age))) {
            Pick::Reuse(i) => i,
            Pick::New => {
                self.bufs.push(ShmBuf::new(ctx, w, h).ok_or(NoFrame::Failed)?);
                self.bufs.len() - 1
            }
            Pick::Busy => {
                self.waiting = true;
                return Err(NoFrame::Busy);
            }
        };
        if (self.bufs[idx].w, self.bufs[idx].h) != (w, h) {
            self.bufs[idx] = ShmBuf::new(ctx, w, h).ok_or(NoFrame::Failed)?;
        }
        self.cur = Some(idx);
        let b = &mut self.bufs[idx];
        let age = b.age;
        Ok((b.pixels_mut(), age))
    }

    /// A frame is still to be drawn because the compositor held every buffer.
    pub fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// The frame that waits can be drawn now: the compositor gave a buffer back. Its events must
    /// have been dispatched ([`WlCtx::dispatch`]).
    pub fn can_draw_again(&self) -> bool {
        self.waiting && self.bufs.iter().any(|b| b.released.load(Ordering::SeqCst))
    }

    /// Attach and commit the buffer returned by the last [`Self::frame`].
    pub fn present(&mut self, ctx: &mut WlCtx, damage: &[Rect]) {
        let Some(idx) = self.cur.take() else {
            return;
        };
        for (i, b) in self.bufs.iter_mut().enumerate() {
            if i == idx {
                b.age = 1;
            } else if b.age > 0 {
                b.age = b.age.saturating_add(1);
            }
        }
        let b = &self.bufs[idx];
        b.released.store(false, Ordering::SeqCst);
        self.surface.attach(Some(&b.buffer), 0, 0);
        if self.surface.version() >= 4 {
            for r in damage {
                let c = |v: u32| v.min(i32::MAX as u32) as i32;
                self.surface.damage_buffer(c(r.x), c(r.y), c(r.w), c(r.h));
            }
        } else {
            self.surface.damage(0, 0, i32::MAX, i32::MAX);
        }
        self.surface.commit();
        let _ = ctx.conn.flush();
    }
}

struct ShmBuf {
    pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    map: *mut libc::c_void,
    len: usize,
    w: u32,
    h: u32,
    released: Arc<AtomicBool>,
    age: u8,
    _file: File,
}

impl ShmBuf {
    fn new(ctx: &WlCtx, w: u32, h: u32) -> Option<Self> {
        let len = w as usize * h as usize * 4;
        // SAFETY: plain memfd creation; the returned descriptor is owned by `file`.
        let fd = unsafe { libc::memfd_create(c"orchard-viewer".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd` is a fresh descriptor we own.
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(len as u64).ok()?;
        // SAFETY: shared read/write mapping of the whole memfd we just sized.
        let map = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0)
        };
        if map == libc::MAP_FAILED {
            return None;
        }
        let pool = ctx.shm.create_pool(file.as_fd(), len as i32, &ctx.qh, ());
        let released = Arc::new(AtomicBool::new(true));
        let buffer = pool.create_buffer(
            0,
            w as i32,
            h as i32,
            w as i32 * 4,
            wl_shm::Format::Argb8888,
            &ctx.qh,
            Arc::clone(&released),
        );
        Some(Self {
            pool,
            buffer,
            map,
            len,
            w,
            h,
            released,
            age: 0,
            _file: file,
        })
    }

    fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: `map` is a live, page-aligned mapping of `len` bytes owned by this buffer.
        unsafe { std::slice::from_raw_parts_mut(self.map.cast::<u32>(), self.len / 4) }
    }
}

impl Drop for ShmBuf {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
        // SAFETY: unmapping our own mapping exactly once.
        unsafe {
            libc::munmap(self.map, self.len);
        }
    }
}

fn offer_mimes(offer: &wl_data_offer::WlDataOffer) -> Vec<String> {
    offer
        .data::<OfferData>()
        .map(|d| d.mimes.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_default()
}

/// Read a dropped `text/uri-list` on a worker thread, then finish the offer.
fn receive_drop(offer: wl_data_offer::WlDataOffer, sink: DropSink, conn: Connection) {
    if !offer_mimes(&offer).iter().any(|m| m == URI_LIST) {
        offer.destroy();
        return;
    }
    let mut fds = [0i32; 2];
    // SAFETY: pipe2 fills two fresh descriptors on success.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        offer.destroy();
        return;
    }
    // SAFETY: both descriptors were just created and are owned here.
    let (rd, wr) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    offer.receive(URI_LIST.into(), wr.as_fd());
    drop(wr);
    let _ = conn.flush();
    std::thread::spawn(move || {
        let mut data = Vec::new();
        let _ = File::from(rd).take(4 << 20).read_to_end(&mut data);
        let paths = dnd::parse_uri_list(&data);
        if offer.version() >= 3 {
            offer.finish();
        }
        offer.destroy();
        let _ = conn.flush();
        if !paths.is_empty() {
            sink(paths);
        }
    });
}

#[derive(Default)]
struct OfferData {
    mimes: Mutex<Vec<String>>,
}

struct SourceData {
    uri_list: String,
    plain: String,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

macro_rules! ignore_events {
    ($($iface:ident :: $ty:ident),* $(,)?) => {
        $(
            impl Dispatch<$iface::$ty, ()> for State {
                fn event(_: &mut Self, _: &$iface::$ty, _: $iface::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
            }
        )*
    };
}

ignore_events!(
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_compositor::WlCompositor,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
    wl_data_device_manager::WlDataDeviceManager,
    wp_viewporter::WpViewporter,
    wp_viewport::WpViewport,
);

impl Dispatch<wl_buffer::WlBuffer, Arc<AtomicBool>> for State {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        released: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            released.store(true, Ordering::SeqCst);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event {
            let has_pointer = caps.contains(wl_seat::Capability::Pointer);
            if has_pointer && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            } else if !has_pointer
                && let Some(p) = state.pointer.take()
                    && p.version() >= 3 {
                        p.release();
                    }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let focus_id = || state.focus.as_ref().map(|s| s.id());
        match event {
            wl_pointer::Event::Enter { surface, surface_x, surface_y, .. } => {
                state.events.push(PointerEv::Motion {
                    surface: surface.id(),
                    x: surface_x,
                    y: surface_y,
                });
                state.focus = Some(surface);
            }
            wl_pointer::Event::Leave { surface, .. } => {
                state.events.push(PointerEv::Leave { surface: surface.id() });
                state.focus = None;
                state.buttons_down = 0;
                state.press = None;
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                if let Some(surface) = focus_id() {
                    state.events.push(PointerEv::Motion {
                        surface,
                        x: surface_x,
                        y: surface_y,
                    });
                }
            }
            wl_pointer::Event::Button { serial, button, state: bstate, .. } => {
                let pressed = matches!(bstate, WEnum::Value(wl_pointer::ButtonState::Pressed));
                if pressed {
                    state.buttons_down += 1;
                    if let Some(s) = state.focus.clone() {
                        state.press = Some((serial, s));
                    }
                } else {
                    state.buttons_down = state.buttons_down.saturating_sub(1);
                    if state.buttons_down == 0 {
                        state.press = None;
                    }
                }
                let bit = match button {
                    BTN_LEFT => 1,
                    BTN_MIDDLE => 2,
                    BTN_RIGHT => 4,
                    _ => 0,
                };
                if let (Some(surface), true) = (focus_id(), bit != 0) {
                    state.events.push(PointerEv::Button { surface, bit, pressed });
                }
            }
            wl_pointer::Event::AxisDiscrete { axis, discrete } => {
                let Some(surface) = focus_id() else { return };
                let (dx, dy, i) = match axis {
                    WEnum::Value(wl_pointer::Axis::HorizontalScroll) => (-(discrete as f64), 0.0, 1),
                    WEnum::Value(wl_pointer::Axis::VerticalScroll) => (0.0, -(discrete as f64), 0),
                    _ => return,
                };
                state.discrete[i] = true;
                state.events.push(PointerEv::Scroll { surface, dx, dy, lines: true });
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                let Some(surface) = focus_id() else { return };
                let (dx, dy, i) = match axis {
                    WEnum::Value(wl_pointer::Axis::HorizontalScroll) => (-value, 0.0, 1),
                    WEnum::Value(wl_pointer::Axis::VerticalScroll) => (0.0, -value, 0),
                    _ => return,
                };
                // Wheels send `axis_discrete` before `axis` in the same frame: use the clicks.
                if !std::mem::take(&mut state.discrete[i]) {
                    state.events.push(PointerEv::Scroll { surface, dx, dy, lines: false });
                }
            }
            wl_pointer::Event::Frame => state.discrete = [false; 2],
            _ => {}
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter { serial, id, .. } => {
                if let Some(old) = state.dnd_offer.take() {
                    old.destroy();
                }
                if let Some(offer) = id {
                    let files = offer_mimes(&offer).iter().any(|m| m == URI_LIST);
                    offer.accept(serial, files.then(|| URI_LIST.to_string()));
                    if offer.version() >= 3 {
                        let a = if files { DndAction::Copy } else { DndAction::empty() };
                        offer.set_actions(a, a);
                    }
                    state.dnd_offer = Some(offer);
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(old) = state.dnd_offer.take() {
                    old.destroy();
                }
            }
            wl_data_device::Event::Drop => {
                if let Some(offer) = state.dnd_offer.take() {
                    receive_drop(offer, Arc::clone(&state.drop_sink), conn.clone());
                }
            }
            wl_data_device::Event::Selection { id } => {
                // The clipboard is bridged by arboard; just do not leak offers.
                if let Some(old) = std::mem::replace(&mut state.selection_offer, id) {
                    old.destroy();
                }
            }
            _ => {}
        }
    }

    event_created_child!(State, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, OfferData::default()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, OfferData> for State {
    fn event(
        _: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        data: &OfferData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            data.mimes.lock().unwrap_or_else(|e| e.into_inner()).push(mime_type);
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, SourceData> for State {
    fn event(
        _: &mut Self,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        data: &SourceData,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                let payload = if mime_type == URI_LIST { &data.uri_list } else { &data.plain };
                let _ = File::from(fd).write_all(payload.as_bytes());
            }
            wl_data_source::Event::Cancelled | wl_data_source::Event::DndFinished => source.destroy(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_never_waits_for_the_compositor_to_give_a_buffer_back() {
        // The latest free frame wins, and content that is unknown (age 0) comes last.
        assert_eq!(pick_buffer([(false, 1), (true, 3), (true, 2), (true, 0)].into_iter()), Pick::Reuse(2));
        assert_eq!(pick_buffer([(false, 1), (true, 0)].into_iter()), Pick::Reuse(1));
        // Another buffer while the compositor holds them all, then none: the caller draws later.
        for held in 0..MAX_BUFFERS {
            assert_eq!(pick_buffer((0..held).map(|i| (false, i as u8 + 1))), Pick::New);
        }
        assert_eq!(pick_buffer((0..MAX_BUFFERS).map(|i| (false, i as u8 + 1))), Pick::Busy);
        // One that comes back is used again.
        assert_eq!(pick_buffer([(false, 1), (false, 2), (false, 3), (true, 4)].into_iter()), Pick::Reuse(3));
    }
}
