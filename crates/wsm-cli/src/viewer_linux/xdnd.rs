//! X11 drag source (XDND v5) for macOS -> host file drags.
//!
//! winit has no X11 drag source, so this runs the source side of the XDND protocol on its own
//! x11rb connection and worker thread:
//!
//! - A hidden `InputOnly` window owns `XdndSelection` and answers `SelectionRequest`s with
//!   `text/uri-list` (and plain-text paths) for the dragged files.
//! - The pointer is tracked with `QueryPointer`. The left button that started the drag is
//!   still held and winit's window holds the implicit pointer grab, which another client can
//!   neither take over nor observe through events, so the position and the button state are
//!   polled (about 60 Hz). `QueryPointer` reports them regardless of grabs.
//! - The window under the pointer is found by descending the window tree to the first window
//!   with `XdndAware` (honouring `XdndProxy`), and receives `XdndEnter` / `XdndPosition` /
//!   `XdndLeave` / `XdndDrop`; its `XdndStatus` and `XdndFinished` come back as client
//!   messages to our window.
//!
//! The protocol bookkeeping lives in [`Session`], which does no I/O and is unit tested.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, KeyButMask, PropMode,
    SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

use super::dnd;

/// Highest XDND version we speak, and the lowest target version we accept.
const XDND_VERSION: u32 = 5;
const XDND_MIN_VERSION: u32 = 3;
const POLL: Duration = Duration::from_millis(16);
/// How long to wait for the target's first `XdndStatus` after the button is released.
const STATUS_GRACE: Duration = Duration::from_millis(500);
/// How long to keep serving the data after `XdndDrop` without an `XdndFinished`.
const FINISH_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for the whole drag (a stuck button state must not keep the thread alive).
const DRAG_TIMEOUT: Duration = Duration::from_secs(300);

/// Interned atoms used by the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Atoms {
    pub aware: u32,
    pub proxy: u32,
    pub enter: u32,
    pub position: u32,
    pub status: u32,
    pub leave: u32,
    pub drop: u32,
    pub finished: u32,
    pub selection: u32,
    pub action_copy: u32,
    pub type_list: u32,
    pub targets: u32,
    pub uri_list: u32,
    pub text_utf8: u32,
    pub utf8_string: u32,
    pub text: u32,
}

impl Atoms {
    const NAMES: [&'static str; 16] = [
        "XdndAware",
        "XdndProxy",
        "XdndEnter",
        "XdndPosition",
        "XdndStatus",
        "XdndLeave",
        "XdndDrop",
        "XdndFinished",
        "XdndSelection",
        "XdndActionCopy",
        "XdndTypeList",
        "TARGETS",
        "text/uri-list",
        "text/plain;charset=utf-8",
        "UTF8_STRING",
        "text/plain",
    ];

    fn intern(conn: &impl Connection) -> Option<Self> {
        let cookies: Vec<_> = Self::NAMES
            .iter()
            .map(|n| conn.intern_atom(false, n.as_bytes()).ok())
            .collect::<Option<_>>()?;
        let mut v = Vec::with_capacity(cookies.len());
        for c in cookies {
            v.push(c.reply().ok()?.atom);
        }
        Some(Self {
            aware: v[0],
            proxy: v[1],
            enter: v[2],
            position: v[3],
            status: v[4],
            leave: v[5],
            drop: v[6],
            finished: v[7],
            selection: v[8],
            action_copy: v[9],
            type_list: v[10],
            targets: v[11],
            uri_list: v[12],
            text_utf8: v[13],
            utf8_string: v[14],
            text: v[15],
        })
    }

    /// Data types offered, most preferred first (at most three: no `XdndTypeList` needed).
    fn offered(&self) -> [u32; 3] {
        [self.uri_list, self.text_utf8, self.utf8_string]
    }
}

/// The payloads served for the dragged files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    pub uri_list: String,
    pub plain: String,
}

impl Payload {
    pub fn new(paths: &[PathBuf]) -> Self {
        Self {
            uri_list: dnd::file_uri_list(paths),
            plain: paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n"),
        }
    }
}

/// Property contents answering a selection request for `target`: `(type, format, bytes)`,
/// or `None` to refuse the conversion.
pub fn selection_reply(target: u32, atoms: &Atoms, payload: &Payload) -> Option<(u32, u8, Vec<u8>)> {
    if target == atoms.targets {
        let mut list = vec![atoms.targets];
        list.extend(atoms.offered());
        list.push(atoms.text);
        let bytes = list.iter().flat_map(|a| a.to_ne_bytes()).collect();
        return Some((AtomEnum::ATOM.into(), 32, bytes));
    }
    if target == atoms.uri_list {
        return Some((atoms.uri_list, 8, payload.uri_list.as_bytes().to_vec()));
    }
    if target == atoms.text_utf8 || target == atoms.utf8_string || target == atoms.text {
        return Some((target, 8, payload.plain.as_bytes().to_vec()));
    }
    None
}

/// A drop target: `window` is the XdndAware top-level the messages are about, `deliver_to`
/// the window they are sent to (its `XdndProxy`, or itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub window: u32,
    pub deliver_to: u32,
    pub version: u32,
}

/// One client message to send: `data` goes to `to`, with `window` as the event window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Msg {
    pub to: u32,
    pub window: u32,
    pub kind: u32,
    pub data: [u32; 5],
}

/// What to do on button release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// No target: the drag is over.
    Nothing,
    /// The target has not answered the last position yet: wait for its status, then ask again.
    WaitStatus,
    /// Send this `XdndDrop` and wait for `XdndFinished`.
    Drop(Msg),
    /// The target refused: send this `XdndLeave`; the drag is over.
    Leave(Msg),
}

/// Source-side XDND state machine (no I/O).
#[derive(Debug)]
pub struct Session {
    src: u32,
    atoms: Atoms,
    time: u32,
    cur: Option<Target>,
    /// An `XdndPosition` is in flight: the next one waits for its `XdndStatus`.
    waiting: bool,
    pending: Option<(i16, i16)>,
    last_pos: Option<(i16, i16)>,
    accepted: bool,
    dropped: bool,
}

/// Root coordinates packed as XDND does: `x << 16 | y`.
pub fn pack_xy(x: i16, y: i16) -> u32 {
    ((x as u16 as u32) << 16) | (y as u16 as u32)
}

impl Session {
    /// `src`: our source window. `time`: the server time `XdndSelection` was acquired at.
    pub fn new(src: u32, atoms: Atoms, time: u32) -> Self {
        Self {
            src,
            atoms,
            time,
            cur: None,
            waiting: false,
            pending: None,
            last_pos: None,
            accepted: false,
            dropped: false,
        }
    }

    fn msg(&self, t: Target, kind: u32, data: [u32; 5]) -> Msg {
        Msg {
            to: t.deliver_to,
            window: t.window,
            kind,
            data,
        }
    }

    fn position(&mut self, t: Target, (x, y): (i16, i16)) -> Msg {
        self.waiting = true;
        self.last_pos = Some((x, y));
        let action = if t.version >= 2 { self.atoms.action_copy } else { 0 };
        self.msg(t, self.atoms.position, [self.src, 0, pack_xy(x, y), self.time, action])
    }

    fn leave(&mut self, t: Target) -> Msg {
        self.cur = None;
        self.waiting = false;
        self.pending = None;
        self.last_pos = None;
        self.accepted = false;
        self.msg(t, self.atoms.leave, [self.src, 0, 0, 0, 0])
    }

    /// The pointer is at root `pos` over `target` (`None`: no XDND-aware window).
    pub fn motion(&mut self, target: Option<Target>, pos: (i16, i16)) -> Vec<Msg> {
        let mut out = Vec::new();
        if self.cur.map(|c| c.window) != target.map(|t| t.window) {
            if let Some(old) = self.cur {
                out.push(self.leave(old));
            }
            if let Some(t) = target {
                self.cur = Some(t);
                let [a, b, c] = self.atoms.offered();
                let version = t.version.min(XDND_VERSION);
                out.push(self.msg(t, self.atoms.enter, [self.src, version << 24, a, b, c]));
                out.push(self.position(t, pos));
            }
            return out;
        }
        let Some(t) = self.cur else {
            return out;
        };
        if self.last_pos == Some(pos) && self.pending.is_none() {
            return out;
        }
        if self.waiting {
            self.pending = Some(pos);
        } else {
            out.push(self.position(t, pos));
        }
        out
    }

    /// An `XdndStatus` arrived; may release a queued position.
    pub fn status(&mut self, data: [u32; 5]) -> Vec<Msg> {
        let Some(t) = self.cur.filter(|t| t.window == data[0]) else {
            return Vec::new();
        };
        self.waiting = false;
        self.accepted = data[1] & 1 != 0;
        match self.pending.take() {
            Some(pos) if !self.dropped => vec![self.position(t, pos)],
            _ => Vec::new(),
        }
    }

    /// The button was released.
    pub fn release(&mut self) -> Release {
        let Some(t) = self.cur else {
            return Release::Nothing;
        };
        if self.waiting {
            return Release::WaitStatus;
        }
        if self.accepted {
            self.dropped = true;
            let time = if t.version >= 1 { self.time } else { 0 };
            Release::Drop(self.msg(t, self.atoms.drop, [self.src, 0, time, 0, 0]))
        } else {
            Release::Leave(self.leave(t))
        }
    }

    /// Give up on the current target (no status in time, or an error).
    pub fn abort(&mut self) -> Option<Msg> {
        let t = self.cur?;
        Some(self.leave(t))
    }

    /// An `XdndFinished` arrived: true when it ends our drop.
    pub fn finished(&self, data: [u32; 5]) -> bool {
        self.dropped && self.cur.is_some_and(|t| t.window == data[0])
    }
}

/// Start an X11 drag of `paths` on a worker thread. `own` lists our own X11 windows (never
/// drop targets: dropping back on the viewer would send the files back into macOS). `done`
/// runs when the drag is over. Returns false if the X server cannot be reached.
pub fn start_drag(paths: Vec<PathBuf>, own: Vec<u32>, done: impl FnOnce(bool) + Send + 'static) -> bool {
    let Ok((conn, screen)) = x11rb::connect(None) else {
        return false;
    };
    std::thread::spawn(move || {
        let ok = run_drag(&conn, screen, &Payload::new(&paths), &own).unwrap_or(false);
        done(ok);
    });
    true
}

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// The drag loop. Returns whether the target reported a finished drop.
fn run_drag(conn: &impl Connection, screen: usize, payload: &Payload, own: &[u32]) -> Res<bool> {
    let root = conn.setup().roots.get(screen).ok_or("no X11 screen")?.root;
    let atoms = Atoms::intern(conn).ok_or("interning XDND atoms failed")?;
    let src = conn.generate_id()?;
    conn.create_window(
        0,
        src,
        root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    let result = drag_with_window(conn, root, src, &atoms, payload, own);
    let _ = conn.destroy_window(src);
    let _ = conn.flush();
    result
}

fn drag_with_window(conn: &impl Connection, root: Window, src: Window, atoms: &Atoms, payload: &Payload, own: &[u32]) -> Res<bool> {
    // A real server timestamp for the selection (a zero-length append yields PropertyNotify).
    conn.change_property8(PropMode::APPEND, src, atoms.type_list, AtomEnum::ATOM, &[])?;
    conn.flush()?;
    let time = wait_for(conn, Duration::from_secs(2), |ev| match ev {
        Event::PropertyNotify(p) if p.window == src => Some(p.time),
        _ => None,
    })?
    .ok_or("no timestamp from the X server")?;
    conn.set_selection_owner(src, atoms.selection, time)?;
    if conn.get_selection_owner(atoms.selection)?.reply()?.owner != src {
        return Err("could not own XdndSelection".into());
    }

    let mut s = Session::new(src, *atoms, time);
    let started = Instant::now();
    let mut released_at: Option<Instant> = None;
    let mut dropped_at: Option<Instant> = None;
    loop {
        // Events: status / finished from the target, data requests.
        while let Some(ev) = conn.poll_for_event()? {
            match ev {
                Event::ClientMessage(m) if m.window == src && m.format == 32 => {
                    let data = m.data.as_data32();
                    if m.type_ == atoms.status {
                        send_all(conn, &s.status(data))?;
                    } else if m.type_ == atoms.finished && s.finished(data) {
                        return Ok(true);
                    }
                }
                Event::SelectionRequest(r) => answer_request(conn, atoms, payload, &r)?,
                _ => {}
            }
        }
        if let Some(t) = dropped_at {
            if t.elapsed() > FINISH_TIMEOUT {
                return Ok(false);
            }
        } else if let Some(t) = released_at {
            match s.release() {
                Release::Nothing => return Ok(false),
                Release::WaitStatus if t.elapsed() < STATUS_GRACE => {}
                Release::WaitStatus => {
                    if let Some(m) = s.abort() {
                        send_all(conn, &[m])?;
                    }
                    return Ok(false);
                }
                Release::Drop(m) => {
                    send_all(conn, &[m])?;
                    dropped_at = Some(Instant::now());
                }
                Release::Leave(m) => {
                    send_all(conn, &[m])?;
                    return Ok(false);
                }
            }
        } else {
            let p = conn.query_pointer(root)?.reply()?;
            let held = u16::from(p.mask) & u16::from(KeyButMask::BUTTON1) != 0;
            if !held || started.elapsed() > DRAG_TIMEOUT {
                released_at = Some(Instant::now());
                continue;
            }
            let target = find_target(conn, root, atoms, own)?;
            send_all(conn, &s.motion(target, (p.root_x, p.root_y)))?;
        }
        std::thread::sleep(POLL);
    }
}

/// Wait up to `timeout` for an event `f` maps to `Some`.
fn wait_for<T>(conn: &impl Connection, timeout: Duration, mut f: impl FnMut(&Event) -> Option<T>) -> Res<Option<T>> {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        while let Some(ev) = conn.poll_for_event()? {
            if let Some(v) = f(&ev) {
                return Ok(Some(v));
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(None)
}

fn send_all(conn: &impl Connection, msgs: &[Msg]) -> Res<()> {
    for m in msgs {
        let ev = ClientMessageEvent::new(32, m.window, m.kind, m.data);
        conn.send_event(false, m.to, EventMask::NO_EVENT, ev)?;
    }
    conn.flush()?;
    Ok(())
}

fn answer_request(conn: &impl Connection, atoms: &Atoms, payload: &Payload, r: &SelectionRequestEvent) -> Res<()> {
    // Obsolete clients pass `None` as the property: use the target then (ICCCM).
    let property = if r.property == 0 { r.target } else { r.property };
    let reply = (r.selection == atoms.selection)
        .then(|| selection_reply(r.target, atoms, payload))
        .flatten();
    let property = match reply {
        Some((ty, format, bytes)) => {
            conn.change_property(PropMode::REPLACE, r.requestor, property, ty, format, bytes.len() as u32 / (format as u32 / 8), &bytes)?;
            property
        }
        None => 0,
    };
    let ev = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: r.time,
        requestor: r.requestor,
        selection: r.selection,
        target: r.target,
        property,
    };
    conn.send_event(false, r.requestor, EventMask::NO_EVENT, ev)?;
    conn.flush()?;
    Ok(())
}

/// XDND version of `w` from its `XdndAware` property, if it accepts drops we can talk to.
fn aware_version(conn: &impl Connection, w: Window, atoms: &Atoms) -> Res<Option<u32>> {
    let r = conn.get_property(false, w, atoms.aware, AtomEnum::ATOM, 0, 1)?.reply()?;
    Ok(r.value32().and_then(|mut v| v.next()).filter(|&v| v >= XDND_MIN_VERSION))
}

/// `XdndProxy` of `w`, if set and valid (the proxy must point at itself).
fn proxy_of(conn: &impl Connection, w: Window, atoms: &Atoms) -> Res<Option<Window>> {
    let read = |w: Window| -> Res<Option<Window>> {
        let r = conn.get_property(false, w, atoms.proxy, AtomEnum::WINDOW, 0, 1)?.reply()?;
        Ok(r.value32().and_then(|mut v| v.next()).filter(|&v| v != 0))
    };
    let Some(p) = read(w)? else {
        return Ok(None);
    };
    // A stale proxy (destroyed window) makes the read fail: treat as no proxy.
    Ok(read(p).ok().flatten().filter(|&pp| pp == p).map(|_| p))
}

/// The XDND-aware window under the pointer: descend from the root through the children
/// under the pointer (WM frames, then the client) to the first one with `XdndAware`.
fn find_target(conn: &impl Connection, root: Window, atoms: &Atoms, own: &[u32]) -> Res<Option<Target>> {
    let mut w = root;
    for _ in 0..16 {
        let child = conn.query_pointer(w)?.reply()?.child;
        if child == 0 {
            return Ok(None);
        }
        if own.contains(&child) {
            return Ok(None);
        }
        // The proxy (on the window or the root) carries `XdndAware` for the target.
        let proxy = proxy_of(conn, child, atoms).unwrap_or(None);
        let version = match proxy {
            Some(p) => aware_version(conn, p, atoms).unwrap_or(None),
            None => aware_version(conn, child, atoms).unwrap_or(None),
        };
        if let Some(version) = version {
            return Ok(Some(Target {
                window: child,
                deliver_to: proxy.unwrap_or(child),
                version,
            }));
        }
        w = child;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atoms() -> Atoms {
        Atoms {
            aware: 1,
            proxy: 2,
            enter: 3,
            position: 4,
            status: 5,
            leave: 6,
            drop: 7,
            finished: 8,
            selection: 9,
            action_copy: 10,
            type_list: 11,
            targets: 12,
            uri_list: 13,
            text_utf8: 14,
            utf8_string: 15,
            text: 16,
        }
    }

    const SRC: u32 = 0x100;
    const TIME: u32 = 4242;

    fn target(w: u32) -> Target {
        Target {
            window: w,
            deliver_to: w,
            version: 5,
        }
    }

    #[test]
    fn packs_root_coordinates_like_xdnd() {
        assert_eq!(pack_xy(0x12, 0x34), 0x0012_0034);
        assert_eq!(pack_xy(1920, 1080), (1920 << 16) | 1080);
        // Negative root coordinates (multi-monitor) keep their 16-bit two's complement.
        assert_eq!(pack_xy(-1, 5), 0xFFFF_0005);
    }

    #[test]
    fn enter_then_throttled_positions_then_drop() {
        let a = atoms();
        let mut s = Session::new(SRC, a, TIME);
        let t = target(0x500);
        let out = s.motion(Some(t), (10, 20));
        assert_eq!(
            out,
            vec![
                Msg { to: 0x500, window: 0x500, kind: a.enter, data: [SRC, 5 << 24, a.uri_list, a.text_utf8, a.utf8_string] },
                Msg { to: 0x500, window: 0x500, kind: a.position, data: [SRC, 0, pack_xy(10, 20), TIME, a.action_copy] },
            ]
        );
        // No status yet: the next position is queued, an unchanged one is dropped.
        assert!(s.motion(Some(t), (11, 20)).is_empty());
        assert!(s.motion(Some(t), (12, 21)).is_empty());
        // A status for another window is ignored.
        assert!(s.status([0x999, 1, 0, 0, a.action_copy]).is_empty());
        // The status releases the latest queued position.
        let out = s.status([0x500, 1, 0, 0, a.action_copy]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data[2], pack_xy(12, 21));
        assert_eq!(s.release(), Release::WaitStatus);
        assert!(s.status([0x500, 1, 0, 0, a.action_copy]).is_empty());
        assert!(s.motion(Some(t), (12, 21)).is_empty(), "same position is not resent");
        match s.release() {
            Release::Drop(m) => {
                assert_eq!(m.kind, a.drop);
                assert_eq!(m.data, [SRC, 0, TIME, 0, 0]);
            }
            other => panic!("expected a drop, got {other:?}"),
        }
        assert!(!s.finished([0x501, 1, a.action_copy, 0, 0]));
        assert!(s.finished([0x500, 1, a.action_copy, 0, 0]));
    }

    #[test]
    fn switching_targets_leaves_the_old_one_and_refusals_leave() {
        let a = atoms();
        let mut s = Session::new(SRC, a, TIME);
        s.motion(Some(target(0x500)), (1, 1));
        s.status([0x500, 1, 0, 0, a.action_copy]);
        // Moving onto a proxied window: leave the old one, enter the new one via its proxy.
        let proxied = Target {
            window: 0x600,
            deliver_to: 0x700,
            version: 4,
        };
        let out = s.motion(Some(proxied), (50, 50));
        assert_eq!(out.len(), 3);
        assert_eq!((out[0].kind, out[0].to), (a.leave, 0x500));
        assert_eq!((out[1].kind, out[1].to, out[1].window), (a.enter, 0x700, 0x600));
        assert_eq!(out[1].data[1] >> 24, 4, "version is the target's when lower");
        assert_eq!(out[2].kind, a.position);
        // The new target refuses: release sends a leave and ends the drag.
        s.status([0x600, 0, 0, 0, 0]);
        match s.release() {
            Release::Leave(m) => assert_eq!((m.kind, m.to, m.window), (a.leave, 0x700, 0x600)),
            other => panic!("expected a leave, got {other:?}"),
        }
        assert_eq!(s.release(), Release::Nothing);
    }

    #[test]
    fn leaving_every_target_and_abort() {
        let a = atoms();
        let mut s = Session::new(SRC, a, TIME);
        assert!(s.motion(None, (0, 0)).is_empty());
        assert_eq!(s.release(), Release::Nothing);
        s.motion(Some(target(0x500)), (5, 5));
        let out = s.motion(None, (6, 6));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, a.leave);
        assert_eq!(out[0].data, [SRC, 0, 0, 0, 0]);
        s.motion(Some(target(0x500)), (5, 5));
        assert_eq!(s.abort().map(|m| m.kind), Some(a.leave));
        assert_eq!(s.abort(), None);
    }

    #[test]
    fn selection_replies_serve_uri_list_text_and_targets() {
        let a = atoms();
        let p = Payload::new(&[PathBuf::from("/tmp/Orchard Drops/a b.txt"), PathBuf::from("/tmp/c")]);
        assert_eq!(p.uri_list, "file:///tmp/Orchard%20Drops/a%20b.txt\r\nfile:///tmp/c\r\n");
        assert_eq!(p.plain, "/tmp/Orchard Drops/a b.txt\n/tmp/c");
        let (ty, fmt, bytes) = selection_reply(a.uri_list, &a, &p).unwrap();
        assert_eq!((ty, fmt), (a.uri_list, 8));
        assert_eq!(bytes, p.uri_list.as_bytes());
        let (ty, fmt, bytes) = selection_reply(a.utf8_string, &a, &p).unwrap();
        assert_eq!((ty, fmt, bytes.as_slice()), (a.utf8_string, 8, p.plain.as_bytes()));
        let (ty, fmt, bytes) = selection_reply(a.targets, &a, &p).unwrap();
        assert_eq!((ty, fmt), (u32::from(AtomEnum::ATOM), 32));
        let list: Vec<u32> = bytes.chunks(4).map(|c| u32::from_ne_bytes(c.try_into().unwrap())).collect();
        assert_eq!(list, vec![a.targets, a.uri_list, a.text_utf8, a.utf8_string, a.text]);
        assert_eq!(selection_reply(999, &a, &p), None);
    }

    /// End-to-end drag against a real X server with a fake XDND target in this process.
    /// Needs `DISPLAY` (e.g. Xvfb, no window manager) and `xdotool` to hold the button:
    /// `WSM_XDND_E2E=1 cargo test -p wsm-cli xdnd -- --ignored`.
    #[test]
    #[ignore = "needs an X server and xdotool (set WSM_XDND_E2E=1)"]
    fn e2e_drag_to_a_fake_target_on_a_real_x_server() {
        if std::env::var_os("WSM_XDND_E2E").is_none() {
            return;
        }
        let xdotool = |args: &[&str]| {
            let ok = std::process::Command::new("xdotool").args(args).status().map(|s| s.success());
            assert_eq!(ok.ok(), Some(true), "xdotool {args:?}");
        };
        let (conn, screen) = x11rb::connect(None).expect("X server");
        let root = conn.setup().roots[screen].root;
        let a = Atoms::intern(&conn).unwrap();
        let data_prop = conn.intern_atom(false, b"WSM_XDND_TEST").unwrap().reply().unwrap().atom;
        let tgt = conn.generate_id().unwrap();
        conn.create_window(
            0,
            tgt,
            root,
            0,
            0,
            300,
            300,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .unwrap();
        conn.change_property32(PropMode::REPLACE, tgt, a.aware, AtomEnum::ATOM, &[5]).unwrap();
        conn.map_window(tgt).unwrap();
        conn.flush().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        xdotool(&["mousemove", "150", "150", "mousedown", "1"]);

        let (tx, rx) = std::sync::mpsc::channel();
        let paths = vec![PathBuf::from("/tmp/Orchard Drops/report 1.pdf"), PathBuf::from("/tmp/b")];
        assert!(start_drag(paths.clone(), vec![], move |ok| tx.send(ok).unwrap()));

        let mut entered_types = None;
        let mut positions = 0;
        let mut received = None;
        let end = Instant::now() + Duration::from_secs(20);
        while received.is_none() && Instant::now() < end {
            let Some(ev) = conn.poll_for_event().unwrap() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            match ev {
                Event::ClientMessage(m) if m.window == tgt => {
                    let d = m.data.as_data32();
                    if m.type_ == a.enter {
                        assert_eq!(d[1] >> 24, 5);
                        entered_types = Some([d[2], d[3], d[4]]);
                    } else if m.type_ == a.position {
                        positions += 1;
                        assert_eq!(d[2], pack_xy(150, 150));
                        assert_eq!(d[4], a.action_copy);
                        let st = ClientMessageEvent::new(32, d[0], a.status, [tgt, 1, 0, 0, a.action_copy]);
                        conn.send_event(false, d[0], EventMask::NO_EVENT, st).unwrap();
                        conn.flush().unwrap();
                        if positions == 1 {
                            xdotool(&["mouseup", "1"]);
                        }
                    } else if m.type_ == a.drop {
                        conn.convert_selection(tgt, a.selection, a.uri_list, data_prop, d[2]).unwrap();
                        conn.flush().unwrap();
                        let source = d[0];
                        let notify = wait_for(&conn, Duration::from_secs(5), |ev| match ev {
                            Event::SelectionNotify(n) if n.requestor == tgt => Some(n.property),
                            _ => None,
                        })
                        .unwrap()
                        .expect("SelectionNotify");
                        assert_eq!(notify, data_prop);
                        let r = conn.get_property(true, tgt, data_prop, a.uri_list, 0, 1 << 16).unwrap().reply().unwrap();
                        received = Some(String::from_utf8(r.value).unwrap());
                        let fin = ClientMessageEvent::new(32, source, a.finished, [tgt, 1, a.action_copy, 0, 0]);
                        conn.send_event(false, source, EventMask::NO_EVENT, fin).unwrap();
                        conn.flush().unwrap();
                    }
                }
                _ => {}
            }
        }
        assert_eq!(entered_types, Some([a.uri_list, a.text_utf8, a.utf8_string]));
        assert!(positions >= 1);
        assert_eq!(received.as_deref(), Some(dnd::file_uri_list(&paths).as_str()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true), "source saw XdndFinished");
    }
}
