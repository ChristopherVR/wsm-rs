//! Host desktop for macOS: a small VNC (RFB 3.3 to 3.8) server that shows the host desktop to macOS
//! Screen Sharing and takes its mouse and keyboard input.
//!
//! With it, a macOS app that operates the Mac screen (Shortcuts, automation
//! tools) can also operate host applications: Screen Sharing shows the host desktop in a
//! macOS window. It runs only on request (`wsm host-desktop`), binds loopback (macOS reaches
//! it as 10.0.2.2), and uses VNC authentication with a random password made for each start.
//! It has the same reach as interop, which already lets macOS run host programs as you, so it
//! is refused while interop is off.
//!
//! Frames are captured at most 10 times a second; only 64x64 tiles that changed are sent
//! (Raw encoding).

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use tracing::{debug, info, warn};

const TILE: usize = 64;

/// `dwExtraInfo` of the mouse and keyboard input macOS sends to the host, so Orchard's own
/// windows can tell it from the user's.
pub const INPUT_MARK: usize = 0x4F72_6368;

/// The main display without Orchard's windows, as macOS gets it while it is shared.
#[cfg(windows)]
pub struct MainDisplay(platform::Screen);

#[cfg(windows)]
impl MainDisplay {
    /// Makes the calling thread per-monitor DPI aware: use one of its own.
    pub fn new() -> Result<Self> {
        Ok(Self(platform::Screen::new(false)?))
    }

    /// Width and height in physical pixels.
    pub fn size(&self) -> (usize, usize) {
        self.0.size()
    }

    /// BGRA pixels of the part at `(x, y)`, which must lie on the display.
    pub fn part(&mut self, x: usize, y: usize, w: usize, h: usize) -> Result<Vec<u8>> {
        let (sw, sh) = self.size();
        if x + w > sw || y + h > sh {
            bail!("{w}x{h} at {x},{y} is not on the display");
        }
        self.0.part(x, y, w, h)
    }
}

const FRAME_INTERVAL: Duration = Duration::from_millis(100);

/// A running host-desktop server.
pub struct HostDesktop {
    pub port: u16,
    pub password: String,
    /// Share every display instead of the main one. Read when a viewer connects.
    pub all_displays: Arc<AtomicBool>,
    _shared: platform::SharedSignal,
    stop: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl HostDesktop {
    /// Bind `127.0.0.1:port` and serve one Screen Sharing client at a time.
    pub fn start(port: u16, all_displays: bool) -> Result<Self> {
        platform::check_supported()?;
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port)))
            .with_context(|| format!("binding the host desktop server on 127.0.0.1:{port}"))?;
        let password = random_password()?;
        let shared = platform::SharedSignal::new(port)?;
        let stop = Arc::new(AtomicBool::new(false));
        let generation = Arc::new(AtomicU64::new(0));
        let all_displays = Arc::new(AtomicBool::new(all_displays));
        let all = Arc::clone(&all_displays);
        let (pw, st, gen_) = (password.clone(), Arc::clone(&stop), Arc::clone(&generation));
        std::thread::Builder::new().name("wsm-host-desktop".into()).spawn(move || {
            for conn in listener.incoming() {
                if st.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = conn else { continue };
                // A new viewer replaces the previous one.
                let mine = gen_.fetch_add(1, Ordering::SeqCst) + 1;
                let (pw, st, gen_) = (pw.clone(), Arc::clone(&st), Arc::clone(&gen_));
                let all = all.load(Ordering::Relaxed);
                let _ = std::thread::Builder::new().name("wsm-host-desktop-client".into()).spawn(move || {
                    let live = || !st.load(Ordering::Relaxed) && gen_.load(Ordering::SeqCst) == mine;
                    match serve_client(stream, &pw, all, &live) {
                        Ok(()) => debug!("host desktop viewer disconnected"),
                        Err(e) => debug!(error = %e, "host desktop viewer ended"),
                    }
                });
            }
        })?;
        info!(port, "host desktop server listening");
        Ok(Self { port, password, all_displays, _shared: shared, stop, generation })
    }
}

impl Drop for HostDesktop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::SeqCst);
        // Wake the accept loop so it sees the stop flag.
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.port)), Duration::from_millis(200));
    }
}

/// Whether a wsmd on this PC is sharing the host desktop on `port`. Orchard's own windows use it
/// to stay out of the picture macOS gets, which would otherwise show macOS inside itself.
pub fn is_shared(port: u16) -> bool {
    platform::SharedSignal::exists(port)
}

/// 8 characters (VNC passwords are at most 8 bytes) from a 62-letter alphabet.
fn random_password() -> Result<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no random source: {e}"))?;
    Ok(bytes.iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect())
}

/// VNC authentication: DES-encrypt the challenge with the password, each key byte's bits
/// reversed (RFB 3.8, section 7.2.2).
pub fn vnc_auth_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    use des::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
    let mut key = [0u8; 8];
    for (k, b) in key.iter_mut().zip(password.bytes()) {
        *k = b.reverse_bits();
    }
    let cipher = des::Des::new_from_slice(&key).expect("DES takes an 8-byte key");
    let mut out = *challenge;
    for block in out.chunks_exact_mut(8) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PixelFormat {
    bpp: u8,
    depth: u8,
    big_endian: bool,
    true_color: bool,
    max: [u16; 3],
    shift: [u8; 3],
}

impl PixelFormat {
    const DEFAULT: PixelFormat =
        PixelFormat { bpp: 32, depth: 24, big_endian: false, true_color: true, max: [255; 3], shift: [16, 8, 0] };

    fn to_bytes(self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.bpp;
        b[1] = self.depth;
        b[2] = self.big_endian as u8;
        b[3] = self.true_color as u8;
        for i in 0..3 {
            b[4 + 2 * i..6 + 2 * i].copy_from_slice(&self.max[i].to_be_bytes());
            b[10 + i] = self.shift[i];
        }
        b
    }

    fn parse(b: &[u8; 16]) -> Self {
        let max = |i: usize| u16::from_be_bytes([b[4 + 2 * i], b[5 + 2 * i]]);
        PixelFormat {
            bpp: b[0],
            depth: b[1],
            big_endian: b[2] != 0,
            true_color: b[3] != 0,
            max: [max(0), max(1), max(2)],
            shift: [b[10], b[11], b[12]],
        }
    }

    /// Append BGRA pixels in this format.
    fn encode(&self, bgra: &[u8], out: &mut Vec<u8>) {
        if *self == Self::DEFAULT {
            out.extend_from_slice(bgra);
            return;
        }
        for px in bgra.chunks_exact(4) {
            let c = [px[2], px[1], px[0]];
            let mut v = 0u32;
            for i in 0..3 {
                v |= ((c[i] as u32 * self.max[i] as u32 + 127) / 255) << self.shift[i];
            }
            match (self.bpp, self.big_endian) {
                (32, false) => out.extend_from_slice(&v.to_le_bytes()),
                (32, true) => out.extend_from_slice(&v.to_be_bytes()),
                (16, false) => out.extend_from_slice(&(v as u16).to_le_bytes()),
                (16, true) => out.extend_from_slice(&(v as u16).to_be_bytes()),
                _ => out.push(v as u8),
            }
        }
    }
}

/// Changed 64x64 tiles between two equally sized BGRA frames (all tiles when `prev` is None).
fn dirty_tiles(prev: Option<&[u8]>, cur: &[u8], w: usize, h: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut tiles = Vec::new();
    for ty in (0..h).step_by(TILE) {
        let th = TILE.min(h - ty);
        for tx in (0..w).step_by(TILE) {
            let tw = TILE.min(w - tx);
            let changed = match prev {
                None => true,
                Some(p) => (ty..ty + th).any(|y| {
                    let a = (y * w + tx) * 4;
                    p[a..a + tw * 4] != cur[a..a + tw * 4]
                }),
            };
            if changed {
                tiles.push((tx, ty, tw, th));
            }
        }
    }
    tiles
}

fn read_exact(s: &mut TcpStream, n: usize) -> std::io::Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    s.read_exact(&mut v)?;
    Ok(v)
}

#[derive(Default)]
struct UpdateRequest {
    pending: bool,
    full: bool,
}

/// The minor version of a viewer's `RFB 003.xxx\n` reply. Versions above 3.8 (such as Apple's
/// 3.889) speak 3.8 to a 3.8 server.
fn client_minor_version(version: &[u8]) -> Option<u32> {
    let rest = version.strip_prefix(b"RFB 003.")?;
    let minor: u32 = std::str::from_utf8(rest.get(..3)?).ok()?.parse().ok()?;
    Some(minor.min(8))
}

fn serve_client(mut s: TcpStream, password: &str, all_displays: bool, live: &dyn Fn() -> bool) -> Result<()> {
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(Duration::from_secs(30)))?;
    s.write_all(b"RFB 003.008\n")?;
    let version = read_exact(&mut s, 12)?;
    let minor = client_minor_version(&version).ok_or_else(|| anyhow::anyhow!("not a VNC client"))?;
    // Security: VNC authentication only. macOS Screen Sharing answers a 3.8 server with 3.3, where
    // the server names the one security type (a u32) instead of offering a list to pick from.
    if minor < 7 {
        s.write_all(&2u32.to_be_bytes())?;
    } else {
        s.write_all(&[1, 2])?;
        if read_exact(&mut s, 1)?[0] != 2 {
            bail!("viewer refused VNC authentication");
        }
    }
    let mut challenge = [0u8; 16];
    getrandom::fill(&mut challenge).map_err(|e| anyhow::anyhow!("no random source: {e}"))?;
    s.write_all(&challenge)?;
    let answer = read_exact(&mut s, 16)?;
    if answer != vnc_auth_response(password, &challenge) {
        s.write_all(&1u32.to_be_bytes())?;
        // Only 3.8 sends a reason after a failed SecurityResult.
        if minor >= 8 {
            let reason = b"Wrong password";
            s.write_all(&(reason.len() as u32).to_be_bytes())?;
            s.write_all(reason)?;
        }
        warn!("host desktop: a viewer used a wrong password");
        bail!("wrong password");
    }
    s.write_all(&0u32.to_be_bytes())?;
    let _shared = read_exact(&mut s, 1)?;

    let screen = platform::Screen::new(all_displays)?;
    let (w, h) = screen.size();
    let mut init = Vec::new();
    init.extend_from_slice(&(w as u16).to_be_bytes());
    init.extend_from_slice(&(h as u16).to_be_bytes());
    init.extend_from_slice(&PixelFormat::DEFAULT.to_bytes());
    let name = b"Host desktop (Orchard)";
    init.extend_from_slice(&(name.len() as u32).to_be_bytes());
    init.extend_from_slice(name);
    s.write_all(&init)?;
    info!(width = w, height = h, "macOS is viewing the host desktop");

    let format = Arc::new(Mutex::new(PixelFormat::DEFAULT));
    let request = Arc::new(Mutex::new(UpdateRequest::default()));
    let closed = Arc::new(AtomicBool::new(false));
    let mut reader = s.try_clone()?;
    reader.set_read_timeout(None)?;
    let (fmt, req, cl) = (Arc::clone(&format), Arc::clone(&request), Arc::clone(&closed));
    let origin = screen.origin();
    std::thread::spawn(move || {
        let r = client_messages(&mut reader, &fmt, &req, origin, (w, h));
        if let Err(e) = r {
            debug!(error = %e, "host desktop viewer input ended");
        }
        cl.store(true, Ordering::Relaxed);
    });

    let mut screen = screen;
    let mut prev: Option<Vec<u8>> = None;
    let mut last_frame = Instant::now() - FRAME_INTERVAL;
    let mut out = Vec::new();
    while live() && !closed.load(Ordering::Relaxed) {
        let (pending, full) = {
            let r = request.lock();
            (r.pending, r.full)
        };
        if !pending || last_frame.elapsed() < FRAME_INTERVAL {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        last_frame = Instant::now();
        let frame = screen.capture()?;
        let tiles = dirty_tiles(if full { None } else { prev.as_deref() }, &frame, w, h);
        if tiles.is_empty() {
            prev = Some(frame);
            continue;
        }
        {
            let mut r = request.lock();
            r.pending = false;
            r.full = false;
        }
        let pf = *format.lock();
        out.clear();
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&(tiles.len().min(u16::MAX as usize) as u16).to_be_bytes());
        for &(x, y, tw, th) in tiles.iter().take(u16::MAX as usize) {
            for v in [x, y, tw, th] {
                out.extend_from_slice(&(v as u16).to_be_bytes());
            }
            out.extend_from_slice(&0i32.to_be_bytes());
            for row in y..y + th {
                let a = (row * w + x) * 4;
                pf.encode(&frame[a..a + tw * 4], &mut out);
            }
        }
        s.write_all(&out)?;
        prev = Some(frame);
    }
    let _ = s.shutdown(Shutdown::Both);
    Ok(())
}

fn client_messages(
    s: &mut TcpStream,
    format: &Mutex<PixelFormat>,
    request: &Mutex<UpdateRequest>,
    origin: (i32, i32),
    size: (usize, usize),
) -> Result<()> {
    let mut input = platform::Input::new(origin, size);
    loop {
        let kind = read_exact(s, 1)?[0];
        match kind {
            0 => {
                let b = read_exact(s, 19)?;
                let pf = PixelFormat::parse(b[3..19].try_into().unwrap());
                if !pf.true_color || ![8, 16, 32].contains(&pf.bpp) {
                    bail!("unsupported pixel format {pf:?}");
                }
                *format.lock() = pf;
                request.lock().full = true;
            }
            2 => {
                let b = read_exact(s, 3)?;
                let n = u16::from_be_bytes([b[1], b[2]]) as usize;
                read_exact(s, n * 4)?;
            }
            3 => {
                let b = read_exact(s, 9)?;
                let mut r = request.lock();
                r.pending = true;
                r.full |= b[0] == 0;
            }
            4 => {
                let b = read_exact(s, 7)?;
                let key = u32::from_be_bytes([b[3], b[4], b[5], b[6]]);
                input.key(key, b[0] != 0);
            }
            5 => {
                let b = read_exact(s, 5)?;
                input.pointer(b[0], u16::from_be_bytes([b[1], b[2]]), u16::from_be_bytes([b[3], b[4]]));
            }
            6 => {
                let b = read_exact(s, 7)?;
                let n = u32::from_be_bytes([b[3], b[4], b[5], b[6]]) as usize;
                if n > 16 << 20 {
                    bail!("clipboard text too large");
                }
                read_exact(s, n)?;
            }
            other => bail!("unknown VNC message {other}"),
        }
    }
}

/// X11 keysym (what VNC sends) to a Windows virtual-key code, with the extended-key flag.
pub fn keysym_to_vk(sym: u32) -> Option<(u16, bool)> {
    let special = match sym {
        0xff08 => (0x08, false), // BackSpace
        0xff09 => (0x09, false), // Tab
        0xff0d => (0x0d, false), // Return
        0xff1b => (0x1b, false), // Escape
        0xffff => (0x2e, true),  // Delete
        0xff50 => (0x24, true),  // Home
        0xff51 => (0x25, true),  // Left
        0xff52 => (0x26, true),  // Up
        0xff53 => (0x27, true),  // Right
        0xff54 => (0x28, true),  // Down
        0xff55 => (0x21, true),  // Page Up
        0xff56 => (0x22, true),  // Page Down
        0xff57 => (0x23, true),  // End
        0xff63 => (0x2d, true),  // Insert
        0xff61 => (0x2c, false), // Print
        0xff13 => (0x13, false), // Pause
        0xff14 => (0x91, false), // Scroll Lock
        0xff7f => (0x90, true),  // Num Lock
        0xffe5 => (0x14, false), // Caps Lock
        0xffe1 => (0xa0, false), // Shift L
        0xffe2 => (0xa1, false), // Shift R
        0xffe3 => (0xa2, false), // Control L
        0xffe4 => (0xa3, true),  // Control R
        0xffe9 | 0xff7e => (0xa4, false), // Alt L (Option)
        0xffea => (0xa5, true),  // Alt R
        // Command (Meta/Super) is the Windows key.
        0xffe7 | 0xffeb => (0x5b, true),
        0xffe8 | 0xffec => (0x5c, true),
        0xff67 => (0x5d, true), // Menu
        0xffbe..=0xffd5 => ((0x70 + (sym - 0xffbe)) as u16, false), // F1-F24
        0xffb0..=0xffb9 => ((0x60 + (sym - 0xffb0)) as u16, false), // keypad digits
        0xffaa => (0x6a, false),
        0xffab => (0x6b, false),
        0xffad => (0x6d, false),
        0xffae => (0x6e, false),
        0xffaf => (0x6f, true),
        0xff8d => (0x0d, true), // keypad Enter
        _ => return None,
    };
    Some(special)
}

#[cfg(windows)]
mod platform {
    use super::keysym_to_vk;
    use anyhow::{Result, anyhow};
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::{CloseHandle, HWND, POINT};
    use windows::Win32::System::Threading::{CreateEventW, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE};
    use windows::core::HSTRING;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
    };
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
        VIRTUAL_KEY, VkKeyScanW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, ICONINFO,
        SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    pub fn check_supported() -> Result<()> {
        Ok(())
    }

    /// A named event that exists while the desktop is shared. Windows removes it with wsmd.
    pub struct SharedSignal {
        _event: OwnedHandle,
    }

    impl SharedSignal {
        fn name(port: u16) -> HSTRING {
            HSTRING::from(format!("Local\\Orchard.HostDesktop.{port}"))
        }

        pub fn new(port: u16) -> Result<Self> {
            let event = unsafe { CreateEventW(None, true, false, &Self::name(port)) }?;
            // SAFETY: CreateEventW returned a handle this value now owns.
            Ok(Self { _event: unsafe { OwnedHandle::from_raw_handle(event.0) } })
        }

        pub fn exists(port: u16) -> bool {
            match unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &Self::name(port)) } {
                Ok(event) => {
                    let _ = unsafe { CloseHandle(event) };
                    true
                }
                Err(_) => false,
            }
        }
    }

    pub(super) fn dpi_aware() {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    }

    pub struct Screen {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        screen_dc: HDC,
        mem_dc: HDC,
        bitmap: HBITMAP,
        old: HGDIOBJ,
        bits: *mut u8,
    }

    // The GDI handles are used only by the thread that owns the Screen.
    unsafe impl Send for Screen {}

    impl Screen {
        pub fn new(all_displays: bool) -> Result<Self> {
            dpi_aware();
            unsafe {
                // The main display always starts at (0, 0).
                let (x, y, w, h) = if all_displays {
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    )
                } else {
                    (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
                };
                if w <= 0 || h <= 0 || w > u16::MAX as i32 || h > u16::MAX as i32 {
                    return Err(anyhow!("no desktop to capture ({w}x{h})"));
                }
                let screen_dc = GetDC(None);
                let mem_dc = CreateCompatibleDC(Some(screen_dc));
                let mut info = BITMAPINFO::default();
                info.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let bitmap = CreateDIBSection(Some(mem_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                    .map_err(|e| anyhow!("CreateDIBSection: {e}"))?;
                let old = SelectObject(mem_dc, bitmap.into());
                Ok(Self { x, y, w, h, screen_dc, mem_dc, bitmap, old, bits: bits as *mut u8 })
            }
        }

        pub fn size(&self) -> (usize, usize) {
            (self.w as usize, self.h as usize)
        }

        pub fn origin(&self) -> (i32, i32) {
            (self.x, self.y)
        }

        pub fn part(&mut self, x: usize, y: usize, w: usize, h: usize) -> Result<Vec<u8>> {
            let (px, py) = (x as i32, y as i32);
            // SAFETY: the bitmap is `self.w` x `self.h` and the caller's part lies inside it.
            let bits = unsafe {
                BitBlt(self.mem_dc, px, py, w as i32, h as i32, Some(self.screen_dc), self.x + px, self.y + py, SRCCOPY | CAPTUREBLT)
                    .map_err(|e| anyhow!("BitBlt: {e}"))?;
                std::slice::from_raw_parts(self.bits, self.w as usize * self.h as usize * 4)
            };
            let row = self.w as usize * 4;
            Ok((y..y + h).flat_map(|r| &bits[r * row + x * 4..r * row + (x + w) * 4]).copied().collect())
        }

        pub fn capture(&mut self) -> Result<Vec<u8>> {
            unsafe {
                BitBlt(self.mem_dc, 0, 0, self.w, self.h, Some(self.screen_dc), self.x, self.y, SRCCOPY | CAPTUREBLT)
                    .map_err(|e| anyhow!("BitBlt: {e}"))?;
                // GDI capture leaves out the pointer; draw it so the viewer can see it.
                let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
                if GetCursorInfo(&mut ci).is_ok() && ci.flags == CURSOR_SHOWING {
                    let mut ii = ICONINFO::default();
                    if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
                        let POINT { x, y } = ci.ptScreenPos;
                        let _ = DrawIconEx(
                            self.mem_dc,
                            x - self.x - ii.xHotspot as i32,
                            y - self.y - ii.yHotspot as i32,
                            ci.hCursor.into(),
                            0,
                            0,
                            0,
                            None,
                            DI_NORMAL,
                        );
                        if !ii.hbmMask.is_invalid() {
                            let _ = DeleteObject(ii.hbmMask.into());
                        }
                        if !ii.hbmColor.is_invalid() {
                            let _ = DeleteObject(ii.hbmColor.into());
                        }
                    }
                }
                let len = self.w as usize * self.h as usize * 4;
                let mut frame = std::slice::from_raw_parts(self.bits, len).to_vec();
                // GDI leaves the X byte undefined: make it opaque for viewers that read it.
                for px in frame.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                Ok(frame)
            }
        }
    }

    impl Drop for Screen {
        fn drop(&mut self) {
            unsafe {
                SelectObject(self.mem_dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
                let _ = DeleteDC(self.mem_dc);
                ReleaseDC(None::<HWND>, self.screen_dc);
            }
        }
    }

    pub struct Input {
        origin: (i32, i32),
        size: (usize, usize),
        buttons: u8,
    }

    fn send(inputs: &[INPUT]) {
        unsafe {
            SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    /// Orchard's windows are left out of the picture macOS gets, so a click made from it is never
    /// meant for them. Move any at `at` behind the other windows, and the click lands on what the
    /// picture showed there. Returns how many were moved.
    pub(super) fn uncover(at: POINT) -> usize {
        use windows::Win32::UI::WindowsAndMessaging::{
            GA_ROOT, GetAncestor, GetClassNameW, GetWindowDisplayAffinity, HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE,
            SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos, WDA_EXCLUDEFROMCAPTURE, WindowFromPoint,
        };
        dpi_aware();
        for moved in 0..16 {
            unsafe {
                let top = GetAncestor(WindowFromPoint(at), GA_ROOT);
                let mut class = [0u16; 32];
                let n = GetClassNameW(top, &mut class).max(0) as usize;
                let mut affinity = 0u32;
                if !String::from_utf16_lossy(&class[..n]).starts_with("Orchard")
                    || GetWindowDisplayAffinity(top, &mut affinity).is_err()
                    || affinity != WDA_EXCLUDEFROMCAPTURE.0
                    || SetWindowPos(top, Some(HWND_BOTTOM), 0, 0, 0, 0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER).is_err()
                {
                    return moved;
                }
            }
        }
        16
    }

    fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: super::INPUT_MARK },
            },
        }
    }

    fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: super::INPUT_MARK },
            },
        }
    }

    impl Input {
        pub fn new(origin: (i32, i32), size: (usize, usize)) -> Self {
            dpi_aware();
            Self { origin, size, buttons: 0 }
        }

        pub fn pointer(&mut self, mask: u8, x: u16, y: u16) {
            unsafe {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2);
                let px = self.origin.0 + (x as i32).min(self.size.0 as i32 - 1);
                let py = self.origin.1 + (y as i32).min(self.size.1 as i32 - 1);
                let nx = ((px - vx) as i64 * 65535 / (vw - 1) as i64) as i32;
                let ny = ((py - vy) as i64 * 65535 / (vh - 1) as i64) as i32;
                let mut events = vec![mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)];
                let changed = mask ^ self.buttons;
                let pressed = |bit: u8| changed & bit != 0 && mask & bit != 0;
                let released = |bit: u8| changed & bit != 0 && mask & bit == 0;
                for (bit, down, up) in [
                    (1, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    (2, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                    (4, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                ] {
                    if pressed(bit) {
                        events.push(mouse(down, 0, 0, 0));
                    }
                    if released(bit) {
                        events.push(mouse(up, 0, 0, 0));
                    }
                }
                for (bit, flag, delta) in [
                    (8, MOUSEEVENTF_WHEEL, 120),
                    (16, MOUSEEVENTF_WHEEL, -120),
                    (32, MOUSEEVENTF_HWHEEL, -120),
                    (64, MOUSEEVENTF_HWHEEL, 120),
                ] {
                    if pressed(bit) {
                        events.push(mouse(flag, 0, 0, delta));
                    }
                }
                if [1, 2, 4].into_iter().any(pressed) {
                    uncover(POINT { x: px, y: py });
                }
                self.buttons = mask;
                send(&events);
            }
        }

        pub fn key(&mut self, sym: u32, down: bool) {
            let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
            if let Some((vk, ext)) = keysym_to_vk(sym) {
                let flags = if ext { up | KEYEVENTF_EXTENDEDKEY } else { up };
                send(&[keyboard(vk, 0, flags)]);
                return;
            }
            // Printable keys: use the key that types this character on the host layout, so
            // shortcuts such as Ctrl+C work; the viewer already sent Shift if it was held.
            let ch = match sym {
                0x20..=0x7e | 0xa0..=0xff => char::from_u32(sym),
                0x0100_0000..=0x0110_ffff => char::from_u32(sym - 0x0100_0000),
                _ => None,
            };
            let Some(ch) = ch else { return };
            let mut units = [0u16; 2];
            let encoded = ch.encode_utf16(&mut units);
            if encoded.len() == 1 {
                let scan = unsafe { VkKeyScanW(encoded[0]) };
                if scan != -1 {
                    send(&[keyboard((scan & 0xff) as u16, 0, up)]);
                    return;
                }
            }
            let events: Vec<INPUT> = encoded.iter().map(|u| keyboard(0, *u, up | KEYEVENTF_UNICODE)).collect();
            send(&events);
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use anyhow::{Result, bail};

    pub fn check_supported() -> Result<()> {
        bail!("the host desktop is available on Windows hosts only for now")
    }

    pub struct SharedSignal;

    impl SharedSignal {
        pub fn new(_: u16) -> Result<Self> {
            Ok(Self)
        }
        pub fn exists(_: u16) -> bool {
            false
        }
    }

    pub struct Screen;

    impl Screen {
        pub fn new(_: bool) -> Result<Self> {
            check_supported()?;
            Ok(Self)
        }
        pub fn size(&self) -> (usize, usize) {
            (0, 0)
        }
        pub fn origin(&self) -> (i32, i32) {
            (0, 0)
        }
        pub fn capture(&mut self) -> Result<Vec<u8>> {
            check_supported()?;
            Ok(Vec::new())
        }
    }

    pub struct Input;

    impl Input {
        pub fn new(_: (i32, i32), _: (usize, usize)) -> Self {
            Self
        }
        pub fn pointer(&mut self, _: u8, _: u16, _: u16) {}
        pub fn key(&mut self, _: u32, _: bool) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shows two small windows on the desktop for a moment.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs an interactive desktop"]
    fn live_click_goes_past_a_hidden_orchard_window() {
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        unsafe {
            let make = |class| {
                RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: class, ..Default::default() });
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class, w!(""), WS_POPUP | WS_VISIBLE,
                    300, 300, 60, 60, None, None, None, None,
                )
                .unwrap()
            };
            // The same coordinates as the input code, on a scaled display too.
            platform::dpi_aware();
            let seen = make(w!("HostDesktopTestApp"));
            let hidden = make(w!("OrchardHostDesktopTest"));
            let at = POINT { x: 330, y: 330 };
            let shown = std::time::Instant::now();
            while WindowFromPoint(at) != hidden && shown.elapsed() < Duration::from_secs(2) {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(WindowFromPoint(at), hidden);
            // Still in the picture: not moved.
            assert_eq!(platform::uncover(at), 0);
            assert_eq!(WindowFromPoint(at), hidden);
            SetWindowDisplayAffinity(hidden, WDA_EXCLUDEFROMCAPTURE).unwrap();
            assert_eq!(platform::uncover(at), 1);
            assert_eq!(WindowFromPoint(at), seen);
            let _ = DestroyWindow(hidden);
            let _ = DestroyWindow(seen);
        }
    }

    #[test]
    fn vnc_auth_matches_a_known_answer() {
        let r = vnc_auth_response("password", &[0u8; 16]);
        assert_eq!(&r[..8], &r[8..]);
        assert_ne!(r, [0u8; 16]);
        // Cross-checked with PyCryptodome DES (key bits reversed) on challenge 00..0f.
        let challenge: [u8; 16] = std::array::from_fn(|i| i as u8);
        let hex: String = vnc_auth_response("password", &challenge).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "b866924125c8eebb9debc1db61c538e2");
        // Different passwords give different answers; only the first 8 bytes count.
        assert_ne!(vnc_auth_response("passwore", &[0u8; 16]), r);
        assert_eq!(vnc_auth_response("password-long", &[0u8; 16]), r);
    }

    #[test]
    fn default_format_round_trips_and_copies_bgra() {
        let pf = PixelFormat::parse(&PixelFormat::DEFAULT.to_bytes());
        assert_eq!(pf, PixelFormat::DEFAULT);
        let mut out = Vec::new();
        pf.encode(&[1, 2, 3, 255], &mut out);
        assert_eq!(out, [1, 2, 3, 255]);
    }

    #[test]
    fn encodes_rgb565_big_endian() {
        let pf = PixelFormat { bpp: 16, depth: 16, big_endian: true, true_color: true, max: [31, 63, 31], shift: [11, 5, 0] };
        let mut out = Vec::new();
        pf.encode(&[0, 0, 255, 255], &mut out); // pure red in BGRA
        assert_eq!(out, 0xf800u16.to_be_bytes());
    }

    #[test]
    fn dirty_tiles_finds_only_changed_tiles() {
        let (w, h) = (130, 70);
        let a = vec![0u8; w * h * 4];
        let mut b = a.clone();
        assert_eq!(dirty_tiles(None, &a, w, h).len(), 3 * 2);
        assert!(dirty_tiles(Some(&a), &b, w, h).is_empty());
        let i = (65 * w + 129) * 4;
        b[i] = 9;
        assert_eq!(dirty_tiles(Some(&a), &b, w, h), vec![(128, 64, 2, 6)]);
    }

    #[test]
    fn reads_viewer_versions() {
        assert_eq!(client_minor_version(b"RFB 003.003\n"), Some(3));
        assert_eq!(client_minor_version(b"RFB 003.008\n"), Some(8));
        assert_eq!(client_minor_version(b"RFB 003.889\n"), Some(8));
        assert_eq!(client_minor_version(b"GET / HTTP/1"), None);
    }

    #[test]
    fn maps_common_keys() {
        assert_eq!(keysym_to_vk(0xff0d), Some((0x0d, false)));
        assert_eq!(keysym_to_vk(0xffbe), Some((0x70, false)));
        assert_eq!(keysym_to_vk(0xffeb), Some((0x5b, true)));
        assert_eq!(keysym_to_vk(b'a' as u32), None);
    }

    #[cfg(windows)]
    #[test]
    fn shared_signal_ends_with_the_server() {
        let port = 65_001;
        assert!(!is_shared(port));
        let signal = platform::SharedSignal::new(port).unwrap();
        assert!(is_shared(port));
        assert!(!is_shared(port + 1));
        drop(signal);
        assert!(!is_shared(port));
    }
}
