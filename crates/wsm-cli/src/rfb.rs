//! Platform-independent RFB (VNC) client used by the Linux host viewer.
//!
//! Speaks RFB 3.8 and also accepts 3.3 / 3.7 servers. Only the `None` security type is
//! supported (QEMU's loopback VNC server). The pixel format is fixed to 32bpp little-endian
//! BGRX so every framebuffer pixel is a native `u32` laid out as `0x00RRGGBB`, which is
//! exactly what `softbuffer` presents.
//!
//! Decoding is strictly bounds checked: a malformed rectangle can never panic or write
//! outside the framebuffer. Rectangles that extend past the framebuffer are clipped, and
//! rectangles too large to buffer safely end the session with an error.

// The client is only driven by the Linux viewer; on other hosts it is compiled for tests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use flate2::{Decompress, FlushDecompress};

pub const ENC_RAW: i32 = 0;
pub const ENC_COPYRECT: i32 = 1;
pub const ENC_ZLIB: i32 = 6;
pub const ENC_DESKTOP_SIZE: i32 = -223;
pub const ENC_LAST_RECT: i32 = -224;
pub const ENC_CURSOR: i32 = -239;

/// Largest ServerCutText payload accepted (larger payloads are drained and dropped).
pub const MAX_CUT_TEXT: usize = 16 * 1024 * 1024;
/// Largest framebuffer edge accepted from ServerInit / DesktopSize.
pub const MAX_FB_DIM: u32 = 16384;
/// Largest single rectangle payload (raw pixels or compressed zlib bytes) buffered in memory.
pub const MAX_RECT_BYTES: usize = 128 * 1024 * 1024;
/// Longest desktop name / failure reason string accepted.
const MAX_REASON: usize = 64 * 1024;

/// Keeps QEMU looking at the macOS screen often enough.
///
/// QEMU looks for changes every 30 ms, but waits 50 ms longer after each look that finds none, up
/// to 3 s. Input sets that back to 30 ms. What macOS does a moment after a key press, or by
/// itself, was therefore shown late. [`NUDGE`] counts as input for QEMU and does nothing in macOS.
#[derive(Debug, Default)]
pub struct Nudger {
    input: Option<Instant>,
    sent: Option<Instant>,
}

/// Release of Scroll Lock. QEMU drops the release of a key that is not down, and macOS does nothing
/// with a Scroll Lock that is held. It must be a key of QEMU's `en-us` keymap: QEMU logs a warning
/// for each unknown one.
pub const NUDGE: [u8; 8] = [4, 0, 0, 0, 0, 0, 0xff, 0x14];

impl Nudger {
    /// How long macOS may take to react to input.
    const REACTION: Duration = Duration::from_millis(1000);
    const REACTING: Duration = Duration::from_millis(25);
    /// QEMU's waits grow to 180 ms in this time. Nudging more often costs CPU for little.
    const STILL: Duration = Duration::from_millis(500);

    /// The user pressed a key or used the mouse.
    pub fn input(&mut self, now: Instant) {
        self.input = Some(now);
    }

    /// Time until the next nudge. Zero: send [`NUDGE`] now and call [`Self::sent`].
    pub fn wait(&self, now: Instant) -> Duration {
        let reacting = self.input.is_some_and(|t| now.duration_since(t) < Self::REACTION);
        let every = if reacting { Self::REACTING } else { Self::STILL };
        self.sent.map_or(Duration::ZERO, |t| every.saturating_sub(now.duration_since(t)))
    }

    pub fn sent(&mut self, now: Instant) {
        self.sent = Some(now);
    }
}

/// Pixel-space rectangle (framebuffer or window coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn right(&self) -> u32 {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(&self) -> u32 {
        self.y.saturating_add(self.h)
    }

    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.right().min(o.right());
        let y1 = self.bottom().min(o.bottom());
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = self.right().max(o.right());
        let y1 = self.bottom().max(o.bottom());
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    /// Clip to a `w x h` surface anchored at the origin.
    pub fn clip_to(&self, w: u32, h: u32) -> Option<Rect> {
        self.intersect(&Rect::new(0, 0, w, h))
    }
}

/// Local copy of the remote framebuffer, one `0x00RRGGBB` pixel per `u32`.
#[derive(Debug, Clone)]
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl Framebuffer {
    pub fn new(width: u32, height: u32) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize],
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        *self = Framebuffer::new(width, height);
    }

    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> u32 {
        if x < self.width && y < self.height {
            self.pixels[y as usize * self.width as usize + x as usize]
        } else {
            0
        }
    }

    /// Write a `w x h` block of BGRX little-endian pixels (`data` is row-major, `w * 4` bytes
    /// per row). Returns the clipped damage, or `None` when nothing landed on screen.
    pub fn put_bgrx(&mut self, x: u32, y: u32, w: u32, h: u32, data: &[u8]) -> Option<Rect> {
        let clip = Rect::new(x, y, w, h).clip_to(self.width, self.height)?;
        let src_stride = w as usize * 4;
        let fw = self.width as usize;
        for row in 0..clip.h as usize {
            let src_row = (clip.y - y) as usize + row;
            let src_off = src_row * src_stride + (clip.x - x) as usize * 4;
            let src_end = src_off + clip.w as usize * 4;
            let Some(src) = data.get(src_off..src_end) else {
                break;
            };
            let dst_off = (clip.y as usize + row) * fw + clip.x as usize;
            let dst = &mut self.pixels[dst_off..dst_off + clip.w as usize];
            for (d, s) in dst.iter_mut().zip(src.as_chunks::<4>().0) {
                *d = u32::from_le_bytes([s[0], s[1], s[2], 0]);
            }
        }
        Some(clip)
    }

    /// CopyRect: copy `w x h` from `(sx, sy)` to `(dx, dy)`, handling overlapping regions
    /// like `memmove`. Both source and destination are clipped to the framebuffer.
    pub fn copy_rect(&mut self, sx: u32, sy: u32, dx: u32, dy: u32, w: u32, h: u32) -> Option<Rect> {
        let fw = self.width;
        let fh = self.height;
        if sx >= fw || sy >= fh || dx >= fw || dy >= fh {
            return None;
        }
        let w = w.min(fw - sx).min(fw - dx);
        let h = h.min(fh - sy).min(fh - dy);
        if w == 0 || h == 0 {
            return None;
        }
        let stride = fw as usize;
        let copy_row = |px: &mut Vec<u32>, row: u32| {
            let s = (sy + row) as usize * stride + sx as usize;
            let d = (dy + row) as usize * stride + dx as usize;
            px.copy_within(s..s + w as usize, d);
        };
        if dy > sy {
            for row in (0..h).rev() {
                copy_row(&mut self.pixels, row);
            }
        } else {
            for row in 0..h {
                copy_row(&mut self.pixels, row);
            }
        }
        Some(Rect::new(dx, dy, w, h))
    }
}

/// Cursor shape from the Cursor pseudo-encoding, converted to straight RGBA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorShape {
    pub hot_x: u16,
    pub hot_y: u16,
    pub width: u16,
    pub height: u16,
    pub rgba: Vec<u8>,
}

/// Events produced by the reader thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RfbEvent {
    /// The framebuffer was resized (DesktopSize). The whole surface is dirty.
    Resized { width: u32, height: u32 },
    /// Framebuffer regions updated by one FramebufferUpdate (already clipped).
    Damage(Vec<Rect>),
    /// ServerCutText (decoded from Latin-1).
    CutText(String),
    Bell,
    Cursor(CursorShape),
    /// The connection ended; the string explains why.
    Disconnected(String),
}

/// Connection options.
#[derive(Debug, Clone)]
pub struct RfbOptions {
    /// ClientInit shared flag. Keep `true` so other viewers are never disconnected.
    pub shared: bool,
    /// Encodings in preference order (Raw is always implied by the protocol).
    pub encodings: Vec<i32>,
    pub connect_timeout: Duration,
    /// Automatically request the next incremental update after every FramebufferUpdate.
    pub auto_request: bool,
}

impl Default for RfbOptions {
    fn default() -> Self {
        Self {
            shared: true,
            encodings: vec![ENC_COPYRECT, ENC_ZLIB, ENC_RAW, ENC_DESKTOP_SIZE, ENC_LAST_RECT],
            connect_timeout: Duration::from_secs(3),
            auto_request: true,
        }
    }
}

impl RfbOptions {
    /// Encodings tuned for a loopback QEMU server: uncompressed rects are cheapest there.
    pub fn loopback() -> Self {
        Self {
            encodings: vec![ENC_COPYRECT, ENC_RAW, ENC_DESKTOP_SIZE, ENC_LAST_RECT],
            ..Self::default()
        }
    }
}

/// Cloneable, `Send` handle for client-to-server messages.
#[derive(Debug, Clone)]
pub struct RfbWriter {
    stream: Arc<Mutex<TcpStream>>,
    size: Arc<Mutex<(u16, u16)>>,
    nudger: Arc<(Mutex<Nudger>, Condvar)>,
}

impl RfbWriter {
    /// Nudge QEMU (see [`Nudger`]) until the connection ends, or `wanted` returns None. Some(false)
    /// means that nobody can see the picture right now.
    pub fn spawn_nudger(&self, wanted: impl Fn() -> Option<bool> + Send + 'static) {
        let writer = self.clone();
        std::thread::spawn(move || {
            let (nudger, input) = &*writer.nudger;
            while let Some(visible) = wanted() {
                let mut n = nudger.lock().unwrap_or_else(|e| e.into_inner());
                let mut wait = Duration::from_millis(100);
                if visible {
                    let now = Instant::now();
                    if n.wait(now).is_zero() {
                        n.sent(now);
                        drop(n);
                        if writer.send(&NUDGE).is_err() {
                            return;
                        }
                        continue;
                    }
                    wait = wait.min(n.wait(now));
                }
                drop(input.wait_timeout(n, wait));
            }
        });
    }

    fn note_input(&self) {
        let (nudger, input) = &*self.nudger;
        nudger.lock().unwrap_or_else(|e| e.into_inner()).input(Instant::now());
        input.notify_one();
    }

    fn send(&self, bytes: &[u8]) -> io::Result<()> {
        let mut s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        s.write_all(bytes)
    }

    pub fn key_event(&self, down: bool, keysym: u32) -> io::Result<()> {
        let mut pkt = [0u8; 8];
        pkt[0] = 4;
        pkt[1] = down as u8;
        pkt[4..8].copy_from_slice(&keysym.to_be_bytes());
        self.send(&pkt)?;
        self.note_input();
        Ok(())
    }

    /// PointerEvent. `mask` bits: 0 left, 1 middle, 2 right, 3..=6 wheel up/down/left/right.
    pub fn pointer_event(&self, mask: u8, x: u16, y: u16) -> io::Result<()> {
        let mut pkt = [0u8; 6];
        pkt[0] = 5;
        pkt[1] = mask;
        pkt[2..4].copy_from_slice(&x.to_be_bytes());
        pkt[4..6].copy_from_slice(&y.to_be_bytes());
        self.send(&pkt)?;
        self.note_input();
        Ok(())
    }

    /// One wheel click: press then release of RFB button `button` (4 up, 5 down, 6 left,
    /// 7 right) while keeping the currently held buttons in `held_mask`.
    pub fn wheel_click(&self, held_mask: u8, button: u8, x: u16, y: u16) -> io::Result<()> {
        let bit = match button {
            4..=7 => 1u8 << (button - 1),
            _ => return Ok(()),
        };
        self.pointer_event(held_mask | bit, x, y)?;
        self.pointer_event(held_mask & !bit, x, y)
    }

    /// ClientCutText. Characters outside Latin-1 become `?` (the RFB text encoding).
    /// The viewers sync the clipboard through orchard-agent instead (full Unicode).
    #[allow(dead_code)]
    pub fn client_cut_text(&self, text: &str) -> io::Result<()> {
        let bytes: Vec<u8> = text
            .chars()
            .take(MAX_CUT_TEXT)
            .map(|c| if (c as u32) <= 0xFF { c as u8 } else { b'?' })
            .collect();
        let mut pkt = Vec::with_capacity(8 + bytes.len());
        pkt.extend_from_slice(&[6, 0, 0, 0]);
        pkt.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        pkt.extend_from_slice(&bytes);
        self.send(&pkt)
    }

    pub fn request_update(&self, incremental: bool, r: Rect) -> io::Result<()> {
        let clamp = |v: u32| v.min(u16::MAX as u32) as u16;
        let mut b = [0u8; 10];
        b[0] = 3;
        b[1] = incremental as u8;
        b[2..4].copy_from_slice(&clamp(r.x).to_be_bytes());
        b[4..6].copy_from_slice(&clamp(r.y).to_be_bytes());
        b[6..8].copy_from_slice(&clamp(r.w).to_be_bytes());
        b[8..10].copy_from_slice(&clamp(r.h).to_be_bytes());
        self.send(&b)
    }

    /// Request an update of the whole framebuffer.
    pub fn request_full(&self, incremental: bool) -> io::Result<()> {
        let (w, h) = *self.size.lock().unwrap_or_else(|e| e.into_inner());
        self.request_update(incremental, Rect::new(0, 0, w as u32, h as u32))
    }

    pub fn shutdown(&self) {
        let s = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        let _ = s.shutdown(Shutdown::Both);
    }
}

/// An established session (handshake done, reader not yet started).
pub struct RfbSession {
    /// Desktop name from ServerInit.
    #[allow(dead_code)]
    pub server_name: String,
    pub writer: RfbWriter,
    pub fb: Arc<Mutex<Framebuffer>>,
    reader: TcpStream,
    auto_request: bool,
}

fn read_u8(r: &mut impl Read) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u16(r: &mut impl Read) -> io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn read_string(r: &mut impl Read, max: usize) -> Result<String> {
    let len = read_u32(r)? as usize;
    if len > max {
        bail!("RFB string of {len} bytes exceeds the {max} byte limit");
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Read exactly `len` bytes into `buf` (resized), refusing payloads above [`MAX_RECT_BYTES`].
fn read_payload(r: &mut impl Read, buf: &mut Vec<u8>, len: usize) -> Result<()> {
    if len > MAX_RECT_BYTES {
        bail!("RFB rectangle payload of {len} bytes exceeds the safety limit");
    }
    buf.clear();
    buf.resize(len, 0);
    r.read_exact(buf)?;
    Ok(())
}

/// Discard exactly `len` bytes without allocating them all.
fn drain(r: &mut impl Read, mut len: u64) -> io::Result<()> {
    let mut sink = [0u8; 16 * 1024];
    while len > 0 {
        let n = (len as usize).min(sink.len());
        r.read_exact(&mut sink[..n])?;
        len -= n as u64;
    }
    Ok(())
}

/// Connect to `addr` and complete the RFB handshake.
pub fn connect(addr: &str, opts: &RfbOptions) -> Result<RfbSession> {
    let sock = addr
        .to_socket_addrs()
        .with_context(|| format!("invalid VNC address '{addr}'"))?
        .next()
        .with_context(|| format!("VNC address '{addr}' did not resolve"))?;
    let stream = TcpStream::connect_timeout(&sock, opts.connect_timeout)
        .with_context(|| format!("could not connect to VNC server at {addr}"))?;
    let _ = stream.set_nodelay(true);
    handshake(stream, opts)
}

/// Run the RFB handshake on an already connected stream.
pub fn handshake(mut stream: TcpStream, opts: &RfbOptions) -> Result<RfbSession> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    // 1. ProtocolVersion
    let mut ver = [0u8; 12];
    stream.read_exact(&mut ver).context("reading RFB version")?;
    if &ver[..4] != b"RFB " || ver[7] != b'.' || ver[11] != b'\n' {
        bail!("not an RFB server (greeting {:?})", String::from_utf8_lossy(&ver));
    }
    let parse = |s: &[u8]| -> Option<u32> { std::str::from_utf8(s).ok()?.parse().ok() };
    let major = parse(&ver[4..7]).context("malformed RFB major version")?;
    let server_minor = parse(&ver[8..11]).context("malformed RFB minor version")?;
    if major != 3 {
        bail!("unsupported RFB major version {major}");
    }
    let minor = match server_minor {
        8.. => 8,
        7 => 7,
        _ => 3,
    };
    stream.write_all(format!("RFB 003.00{minor}\n").as_bytes())?;

    // 2. Security
    if minor == 3 {
        match read_u32(&mut stream)? {
            0 => {
                let reason = read_string(&mut stream, MAX_REASON).unwrap_or_default();
                bail!("VNC server refused the connection: {reason}");
            }
            1 => {}
            other => bail!(
                "VNC server requires security type {other}; only 'None' (no password) is supported"
            ),
        }
    } else {
        let count = read_u8(&mut stream)?;
        if count == 0 {
            let reason = read_string(&mut stream, MAX_REASON).unwrap_or_default();
            bail!("VNC server refused the connection: {reason}");
        }
        let mut types = vec![0u8; count as usize];
        stream.read_exact(&mut types)?;
        if !types.contains(&1) {
            bail!(
                "VNC server offers security types {types:?} but not 'None' (1); password or TLS VNC is not supported"
            );
        }
        stream.write_all(&[1])?;
        if minor == 8 {
            let result = read_u32(&mut stream)?;
            if result != 0 {
                let reason = read_string(&mut stream, MAX_REASON).unwrap_or_default();
                bail!("{}", tr!("VNC security handshake failed: {}", reason));
            }
        }
    }

    // 3. ClientInit / ServerInit
    stream.write_all(&[opts.shared as u8])?;
    let mut init = [0u8; 20];
    stream.read_exact(&mut init).context("reading ServerInit")?;
    let width = u16::from_be_bytes([init[0], init[1]]) as u32;
    let height = u16::from_be_bytes([init[2], init[3]]) as u32;
    if width == 0 || height == 0 || width > MAX_FB_DIM || height > MAX_FB_DIM {
        bail!("VNC server announced an invalid framebuffer size {width}x{height}");
    }
    let server_name = read_string(&mut stream, MAX_REASON)?;

    // 4. SetPixelFormat: 32bpp, depth 24, little-endian, true colour, BGRX byte order
    let set_pf: [u8; 20] = [
        0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
    ];
    stream.write_all(&set_pf)?;

    // 5. SetEncodings
    let mut enc = Vec::with_capacity(4 + opts.encodings.len() * 4);
    enc.extend_from_slice(&[2, 0]);
    enc.extend_from_slice(&(opts.encodings.len() as u16).to_be_bytes());
    for e in &opts.encodings {
        enc.extend_from_slice(&e.to_be_bytes());
    }
    stream.write_all(&enc)?;

    // The reader blocks indefinitely from here on; writes keep a timeout so a stuck
    // socket can never freeze the UI thread.
    stream.set_read_timeout(None)?;
    let reader = stream.try_clone()?;
    let writer = RfbWriter {
        stream: Arc::new(Mutex::new(stream)),
        size: Arc::new(Mutex::new((width as u16, height as u16))),
        nudger: Arc::default(),
    };
    writer.request_update(false, Rect::new(0, 0, width, height))?;

    Ok(RfbSession {
        server_name,
        writer,
        fb: Arc::new(Mutex::new(Framebuffer::new(width, height))),
        reader,
        auto_request: opts.auto_request,
    })
}

/// Incremental server-message decoder (one per connection: owns the zlib stream).
pub struct Decoder {
    zlib: Decompress,
    buf: Vec<u8>,
    zbuf: Vec<u8>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            zlib: Decompress::new(true),
            buf: Vec::new(),
            zbuf: Vec::new(),
        }
    }

    /// Read and apply one server message. Returns the events it produced. Errors mean the
    /// stream is unusable (I/O failure or a protocol violation that cannot be skipped).
    pub fn read_message(&mut self, r: &mut impl Read, fb: &Mutex<Framebuffer>) -> Result<Vec<RfbEvent>> {
        let msg_type = read_u8(r)?;
        match msg_type {
            0 => self.read_fb_update(r, fb),
            1 => {
                // SetColourMapEntries (never used with true colour, but skip it cleanly)
                let mut hdr = [0u8; 5];
                r.read_exact(&mut hdr)?;
                let n = u16::from_be_bytes([hdr[3], hdr[4]]) as u64;
                drain(r, n * 6)?;
                Ok(Vec::new())
            }
            2 => Ok(vec![RfbEvent::Bell]),
            3 => {
                let mut pad = [0u8; 3];
                r.read_exact(&mut pad)?;
                let len = read_u32(r)? as usize;
                if len > MAX_CUT_TEXT {
                    drain(r, len as u64)?;
                    return Ok(Vec::new());
                }
                let mut bytes = vec![0u8; len];
                r.read_exact(&mut bytes)?;
                // RFB cut text is Latin-1: every byte maps to the same code point.
                let text: String = bytes.iter().map(|&b| b as char).collect();
                Ok(vec![RfbEvent::CutText(text)])
            }
            other => bail!("unsupported RFB server message type {other}"),
        }
    }

    fn read_fb_update(&mut self, r: &mut impl Read, fb: &Mutex<Framebuffer>) -> Result<Vec<RfbEvent>> {
        let _pad = read_u8(r)?;
        let n_rects = read_u16(r)?;
        let mut events = Vec::new();
        let mut damage = Vec::new();
        for _ in 0..n_rects {
            let mut h = [0u8; 12];
            r.read_exact(&mut h)?;
            let x = u16::from_be_bytes([h[0], h[1]]) as u32;
            let y = u16::from_be_bytes([h[2], h[3]]) as u32;
            let w = u16::from_be_bytes([h[4], h[5]]) as u32;
            let hh = u16::from_be_bytes([h[6], h[7]]) as u32;
            let enc = i32::from_be_bytes([h[8], h[9], h[10], h[11]]);
            match enc {
                ENC_RAW => {
                    let len = w as usize * hh as usize * 4;
                    read_payload(r, &mut self.buf, len)?;
                    let mut g = fb.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(d) = g.put_bgrx(x, y, w, hh, &self.buf) {
                        damage.push(d);
                    }
                }
                ENC_COPYRECT => {
                    let sx = read_u16(r)? as u32;
                    let sy = read_u16(r)? as u32;
                    let mut g = fb.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(d) = g.copy_rect(sx, sy, x, y, w, hh) {
                        damage.push(d);
                    }
                }
                ENC_ZLIB => {
                    let zlen = read_u32(r)? as usize;
                    let mut zbuf = std::mem::take(&mut self.zbuf);
                    read_payload(r, &mut zbuf, zlen)?;
                    let out_len = w as usize * hh as usize * 4;
                    if out_len > MAX_RECT_BYTES {
                        bail!("zlib rectangle {w}x{hh} exceeds the safety limit");
                    }
                    self.buf.clear();
                    self.buf.resize(out_len, 0);
                    let res = inflate_into(&mut self.zlib, &zbuf, &mut self.buf);
                    self.zbuf = zbuf;
                    res?;
                    let mut g = fb.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(d) = g.put_bgrx(x, y, w, hh, &self.buf) {
                        damage.push(d);
                    }
                }
                ENC_DESKTOP_SIZE => {
                    if w == 0 || hh == 0 || w > MAX_FB_DIM || hh > MAX_FB_DIM {
                        bail!("server sent an invalid desktop size {w}x{hh}");
                    }
                    fb.lock().unwrap_or_else(|e| e.into_inner()).resize(w, hh);
                    damage.clear();
                    events.push(RfbEvent::Resized { width: w, height: hh });
                }
                ENC_LAST_RECT => break,
                ENC_CURSOR => {
                    let px_len = w as usize * hh as usize * 4;
                    let mask_len = (w as usize).div_ceil(8) * hh as usize;
                    read_payload(r, &mut self.buf, px_len + mask_len)?;
                    let (px, mask) = self.buf.split_at(px_len);
                    let stride = (w as usize).div_ceil(8);
                    let mut rgba = Vec::with_capacity(px_len);
                    for row in 0..hh as usize {
                        for col in 0..w as usize {
                            let p = &px[(row * w as usize + col) * 4..][..4];
                            let visible = mask[row * stride + col / 8] & (0x80 >> (col % 8)) != 0;
                            rgba.extend_from_slice(&[p[2], p[1], p[0], if visible { 255 } else { 0 }]);
                        }
                    }
                    events.push(RfbEvent::Cursor(CursorShape {
                        hot_x: x as u16,
                        hot_y: y as u16,
                        width: w as u16,
                        height: hh as u16,
                        rgba,
                    }));
                }
                other => bail!("server used unsupported encoding {other}"),
            }
        }
        if !damage.is_empty() {
            events.push(RfbEvent::Damage(damage));
        }
        Ok(events)
    }
}

/// Inflate `input` (one zlib rect chunk on the persistent stream) into `out`.
fn inflate_into(z: &mut Decompress, input: &[u8], out: &mut [u8]) -> Result<()> {
    let mut in_pos = 0usize;
    let mut out_pos = 0usize;
    while in_pos < input.len() && out_pos < out.len() {
        let before_in = z.total_in();
        let before_out = z.total_out();
        z.decompress(&input[in_pos..], &mut out[out_pos..], FlushDecompress::Sync)
            .context("corrupt zlib rectangle")?;
        let di = (z.total_in() - before_in) as usize;
        let d_o = (z.total_out() - before_out) as usize;
        in_pos += di;
        out_pos += d_o;
        if di == 0 && d_o == 0 {
            break;
        }
    }
    Ok(())
}

impl RfbSession {
    /// Read one complete frame (the full update the handshake requested) and close the
    /// session. Used to look at the screen during `wsm install-os`.
    pub fn capture_frame(self, timeout: Duration) -> Result<Framebuffer> {
        let RfbSession { writer, fb, reader, .. } = self;
        let deadline = std::time::Instant::now() + timeout;
        reader.set_read_timeout(Some(timeout))?;
        let mut r = BufReader::with_capacity(256 * 1024, reader);
        let mut dec = Decoder::new();
        let mut covered = 0u64;
        let result = loop {
            if std::time::Instant::now() > deadline {
                break Err(anyhow::anyhow!("no complete VNC frame within {timeout:?}"));
            }
            let events = match dec.read_message(&mut r, &fb) {
                Ok(e) => e,
                Err(e) => break Err(e),
            };
            for ev in events {
                match ev {
                    RfbEvent::Resized { width, height } => {
                        *writer.size.lock().unwrap_or_else(|e| e.into_inner()) =
                            (width as u16, height as u16);
                        covered = 0;
                        let _ = writer.request_full(false);
                    }
                    RfbEvent::Damage(rects) => {
                        covered += rects.iter().map(|r| r.w as u64 * r.h as u64).sum::<u64>();
                    }
                    _ => {}
                }
            }
            let g = fb.lock().unwrap_or_else(|e| e.into_inner());
            if covered >= g.width as u64 * g.height as u64 {
                break Ok(g.clone());
            }
        };
        writer.shutdown();
        result
    }

    /// Start the reader thread. `on_event` runs on that thread for every event; the final
    /// event is always [`RfbEvent::Disconnected`].
    pub fn spawn_reader<F>(self, mut on_event: F) -> std::thread::JoinHandle<()>
    where
        F: FnMut(RfbEvent) + Send + 'static,
    {
        let RfbSession {
            writer,
            fb,
            reader,
            auto_request,
            ..
        } = self;
        std::thread::Builder::new()
            .name("wsm-rfb-reader".into())
            .spawn(move || {
                let mut r = BufReader::with_capacity(256 * 1024, reader);
                let mut dec = Decoder::new();
                let reason = loop {
                    match dec.read_message(&mut r, &fb) {
                        Ok(events) => {
                            for ev in events {
                                let is_update = matches!(ev, RfbEvent::Damage(_));
                                if let RfbEvent::Resized { width, height } = ev {
                                    *writer.size.lock().unwrap_or_else(|e| e.into_inner()) =
                                        (width as u16, height as u16);
                                    if auto_request {
                                        let _ = writer.request_full(false);
                                    }
                                }
                                on_event(ev);
                                if is_update && auto_request {
                                    let _ = writer.request_full(true);
                                }
                            }
                        }
                        Err(e) => break format!("{e:#}"),
                    }
                };
                writer.shutdown();
                on_event(RfbEvent::Disconnected(reason));
            })
            .expect("spawn RFB reader thread")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudges_follow_input_and_slow_down_after_it() {
        let mut n = Nudger::default();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(n.wait(t0), ms(0), "the first one is due at once");
        n.sent(t0);
        assert_eq!(n.wait(t0 + ms(50)), ms(450));
        n.input(t0 + ms(50));
        assert_eq!(n.wait(t0 + ms(50)), ms(0), "input makes it due");
        n.sent(t0 + ms(50));
        assert_eq!(n.wait(t0 + ms(60)), ms(15));
        n.sent(t0 + ms(1100));
        assert_eq!(n.wait(t0 + ms(1100)), ms(500), "macOS had its time to react");
        assert_eq!((NUDGE[0], NUDGE[1]), (4, 0), "a key release, never a press");
    }
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// In-process fake RFB server: performs the server side of the handshake for the given
    /// version string, then writes `script` and keeps the socket open until the client goes.
    fn fake_server(version: &'static [u8], w: u16, h: u16, script: Vec<u8>) -> (String, std::thread::JoinHandle<Vec<u8>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(version).unwrap();
            let mut cv = [0u8; 12];
            s.read_exact(&mut cv).unwrap();
            if version == b"RFB 003.003\n" {
                s.write_all(&1u32.to_be_bytes()).unwrap();
            } else {
                s.write_all(&[2, 2, 1]).unwrap(); // offers VNC auth and None
                let mut choice = [0u8; 1];
                s.read_exact(&mut choice).unwrap();
                assert_eq!(choice[0], 1);
                if version != b"RFB 003.007\n" {
                    s.write_all(&0u32.to_be_bytes()).unwrap();
                }
            }
            let mut shared = [0u8; 1];
            s.read_exact(&mut shared).unwrap();
            let mut init = Vec::new();
            init.extend_from_slice(&w.to_be_bytes());
            init.extend_from_slice(&h.to_be_bytes());
            init.extend_from_slice(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
            init.extend_from_slice(&4u32.to_be_bytes());
            init.extend_from_slice(b"fake");
            s.write_all(&init).unwrap();
            // SetPixelFormat (20) + SetEncodings header (4)
            let mut pf = [0u8; 20];
            s.read_exact(&mut pf).unwrap();
            let mut eh = [0u8; 4];
            s.read_exact(&mut eh).unwrap();
            let n = u16::from_be_bytes([eh[2], eh[3]]) as usize;
            let mut encs = vec![0u8; n * 4];
            s.read_exact(&mut encs).unwrap();
            s.write_all(&script).unwrap();
            // Collect whatever the client sends until it disconnects.
            let mut rest = Vec::new();
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = s.read_to_end(&mut rest);
            let mut all = vec![shared[0]];
            all.extend_from_slice(&pf);
            all.extend_from_slice(&rest);
            all
        });
        (addr, t)
    }

    fn rect_hdr(x: u16, y: u16, w: u16, h: u16, enc: i32) -> Vec<u8> {
        let mut v = Vec::new();
        for n in [x, y, w, h] {
            v.extend_from_slice(&n.to_be_bytes());
        }
        v.extend_from_slice(&enc.to_be_bytes());
        v
    }

    fn update(rects: &[Vec<u8>]) -> Vec<u8> {
        let mut v = vec![0u8, 0];
        v.extend_from_slice(&(rects.len() as u16).to_be_bytes());
        for r in rects {
            v.extend_from_slice(r);
        }
        v
    }

    fn raw_rect(x: u16, y: u16, w: u16, h: u16, bgrx: [u8; 4]) -> Vec<u8> {
        let mut v = rect_hdr(x, y, w, h, ENC_RAW);
        for _ in 0..(w as usize * h as usize) {
            v.extend_from_slice(&bgrx);
        }
        v
    }

    /// Run the client against `script`, returning all events (until Disconnected) and the fb.
    fn run(version: &'static [u8], w: u16, h: u16, script: Vec<u8>) -> (Vec<RfbEvent>, Framebuffer) {
        let (addr, server) = fake_server(version, w, h, script);
        let sess = connect(&addr, &RfbOptions::default()).expect("handshake");
        assert_eq!(sess.server_name, "fake");
        let fb = Arc::clone(&sess.fb);
        let writer = sess.writer.clone();
        let (tx, rx) = mpsc::channel();
        let _reader = sess.spawn_reader(move |ev| {
            let _ = tx.send(ev);
        });
        let mut events = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_millis(400)) {
                Ok(RfbEvent::Disconnected(r)) => {
                    events.push(RfbEvent::Disconnected(r));
                    break;
                }
                Ok(ev) => events.push(ev),
                Err(_) => {
                    writer.shutdown();
                }
            }
        }
        let _ = server.join();
        let fb = fb.lock().unwrap().clone();
        (events, fb)
    }

    #[test]
    fn handshake_all_versions_and_raw_rect() {
        for ver in [&b"RFB 003.008\n"[..], b"RFB 003.007\n", b"RFB 003.003\n", b"RFB 003.889\n"] {
            let ver: &'static [u8] = ver;
            let script = update(&[raw_rect(1, 1, 2, 2, [0x10, 0x20, 0x30, 0xFF])]);
            let (events, fb) = run(ver, 8, 4, script);
            assert_eq!(fb.width, 8);
            assert_eq!(fb.pixel(1, 1), 0x00302010, "version {ver:?}");
            assert_eq!(fb.pixel(2, 2), 0x00302010);
            assert_eq!(fb.pixel(0, 0), 0);
            assert!(events.contains(&RfbEvent::Damage(vec![Rect::new(1, 1, 2, 2)])));
        }
    }

    #[test]
    fn client_sends_shared_flag_and_bgrx_pixel_format() {
        let (addr, server) = fake_server(b"RFB 003.008\n", 4, 4, Vec::new());
        let sess = connect(&addr, &RfbOptions::default()).unwrap();
        sess.writer.key_event(true, 0x61).unwrap();
        sess.writer.pointer_event(1, 3, 2).unwrap();
        sess.writer.wheel_click(0, 5, 3, 2).unwrap();
        sess.writer.client_cut_text("hi\u{263A}").unwrap();
        sess.writer.shutdown();
        let got = server.join().unwrap();
        assert_eq!(got[0], 1, "shared flag must be 1");
        assert_eq!(&got[1..21], &[0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
        let rest = &got[21..];
        // Initial non-incremental full update request
        assert_eq!(&rest[..10], &[3, 0, 0, 0, 0, 0, 0, 4, 0, 4]);
        assert_eq!(&rest[10..18], &[4, 1, 0, 0, 0, 0, 0, 0x61]);
        assert_eq!(&rest[18..24], &[5, 1, 0, 3, 0, 2]);
        assert_eq!(&rest[24..30], &[5, 16, 0, 3, 0, 2]);
        assert_eq!(&rest[30..36], &[5, 0, 0, 3, 0, 2]);
        assert_eq!(&rest[36..], &[6, 0, 0, 0, 0, 0, 0, 3, b'h', b'i', b'?']);
    }

    #[test]
    fn security_without_none_is_a_clear_error() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(b"RFB 003.008\n").unwrap();
            let mut cv = [0u8; 12];
            s.read_exact(&mut cv).unwrap();
            s.write_all(&[1, 2]).unwrap();
            std::thread::sleep(Duration::from_millis(100));
        });
        let err = connect(&addr, &RfbOptions::default()).err().expect("must fail");
        assert!(format!("{err:#}").contains("not 'None'"), "{err:#}");
        t.join().unwrap();
    }

    #[test]
    fn copyrect_handles_overlap_both_directions() {
        let mut fb = Framebuffer::new(6, 6);
        for (i, p) in fb.pixels.iter_mut().enumerate() {
            *p = i as u32;
        }
        let orig = fb.clone();
        // Shift a 4x4 block down-right by one (overlapping)
        assert_eq!(fb.copy_rect(0, 0, 1, 1, 4, 4), Some(Rect::new(1, 1, 4, 4)));
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(fb.pixel(x + 1, y + 1), orig.pixel(x, y));
            }
        }
        // And back up-left
        let mut fb2 = orig.clone();
        fb2.copy_rect(1, 1, 0, 0, 4, 4);
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(fb2.pixel(x, y), orig.pixel(x + 1, y + 1));
            }
        }
        // Out-of-range source or destination is clipped, never panics
        assert_eq!(fb2.copy_rect(5, 5, 0, 0, 100, 100), Some(Rect::new(0, 0, 1, 1)));
        assert_eq!(fb2.copy_rect(60, 0, 0, 0, 2, 2), None);
    }

    #[test]
    fn copyrect_over_the_wire() {
        let mut cr = rect_hdr(2, 0, 2, 2, ENC_COPYRECT);
        cr.extend_from_slice(&0u16.to_be_bytes());
        cr.extend_from_slice(&0u16.to_be_bytes());
        let script = update(&[raw_rect(0, 0, 2, 2, [1, 2, 3, 0]), cr]);
        let (_, fb) = run(b"RFB 003.008\n", 4, 2, script);
        assert_eq!(fb.pixel(3, 1), 0x00030201);
    }

    #[test]
    fn zlib_rects_share_one_stream() {
        use flate2::{Compress, Compression, FlushCompress};
        let mut c = Compress::new(Compression::default(), true);
        let mut zrect = |x: u16, bgrx: [u8; 4]| {
            let raw: Vec<u8> = std::iter::repeat_n(bgrx, 4).flatten().collect();
            let mut out = vec![0u8; 256];
            let before = c.total_out();
            c.compress(&raw, &mut out, FlushCompress::Sync).unwrap();
            out.truncate((c.total_out() - before) as usize);
            let mut v = rect_hdr(x, 0, 2, 2, ENC_ZLIB);
            v.extend_from_slice(&(out.len() as u32).to_be_bytes());
            v.extend_from_slice(&out);
            v
        };
        let a = zrect(0, [0xAA, 0xBB, 0xCC, 0]);
        let b = zrect(2, [0x11, 0x22, 0x33, 0]);
        let mut script = update(&[a]);
        script.extend(update(&[b]));
        let (_, fb) = run(b"RFB 003.008\n", 4, 2, script);
        assert_eq!(fb.pixel(1, 1), 0x00CCBBAA);
        assert_eq!(fb.pixel(3, 1), 0x00332211);
    }

    #[test]
    fn desktop_size_resizes_framebuffer() {
        let script = update(&[rect_hdr(0, 0, 10, 7, ENC_DESKTOP_SIZE), raw_rect(9, 6, 1, 1, [9, 9, 9, 0])]);
        let (events, fb) = run(b"RFB 003.008\n", 4, 4, script);
        assert!(events.contains(&RfbEvent::Resized { width: 10, height: 7 }));
        assert_eq!((fb.width, fb.height), (10, 7));
        assert_eq!(fb.pixel(9, 6), 0x00090909);
    }

    #[test]
    fn malformed_rects_are_clipped_or_rejected_without_panicking() {
        // Partly off-screen raw rect: clipped, stream stays in sync for the next message.
        let script = {
            let mut s = update(&[raw_rect(3, 3, 4, 4, [7, 7, 7, 0])]);
            s.extend_from_slice(&[2]); // Bell proves we stayed in sync
            s
        };
        let (events, fb) = run(b"RFB 003.008\n", 5, 5, script);
        assert_eq!(fb.pixel(4, 4), 0x00070707);
        assert!(events.contains(&RfbEvent::Damage(vec![Rect::new(3, 3, 2, 2)])));
        assert!(events.contains(&RfbEvent::Bell));

        // Fully off-screen copyrect source/destination: ignored.
        let mut cr = rect_hdr(60000, 60000, 65535, 65535, ENC_COPYRECT);
        cr.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        let (events, _) = run(b"RFB 003.008\n", 5, 5, update(&[cr]));
        assert!(!events.iter().any(|e| matches!(e, RfbEvent::Damage(_))));

        // Absurd raw rect: refused (session ends) instead of allocating gigabytes.
        let (events, _) = run(b"RFB 003.008\n", 5, 5, update(&[rect_hdr(0, 0, 65535, 65535, ENC_RAW)]));
        match events.last() {
            Some(RfbEvent::Disconnected(r)) => assert!(r.contains("safety limit"), "{r}"),
            other => panic!("expected disconnect, got {other:?}"),
        }

        // Zero-size desktop resize and unknown encodings end the session cleanly.
        let (events, fb) = run(b"RFB 003.008\n", 5, 5, update(&[rect_hdr(0, 0, 0, 5, ENC_DESKTOP_SIZE)]));
        assert_eq!((fb.width, fb.height), (5, 5));
        assert!(matches!(events.last(), Some(RfbEvent::Disconnected(_))));
        let (events, _) = run(b"RFB 003.008\n", 5, 5, update(&[rect_hdr(0, 0, 1, 1, 12345)]));
        assert!(matches!(events.last(), Some(RfbEvent::Disconnected(r)) if r.contains("12345")));

        // Corrupt zlib data is an error, never a panic.
        let mut z = rect_hdr(0, 0, 2, 2, ENC_ZLIB);
        z.extend_from_slice(&4u32.to_be_bytes());
        z.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let (events, _) = run(b"RFB 003.008\n", 5, 5, update(&[z]));
        assert!(matches!(events.last(), Some(RfbEvent::Disconnected(_))));
    }

    #[test]
    fn put_bgrx_never_reads_past_short_data() {
        let mut fb = Framebuffer::new(4, 4);
        // Claims 4x4 but only one row of data: must stop, not panic.
        assert!(fb.put_bgrx(0, 0, 4, 4, &[1u8; 16]).is_some());
        assert_eq!(fb.pixel(3, 0), 0x00010101);
        assert_eq!(fb.pixel(0, 1), 0);
    }

    #[test]
    fn cut_text_is_latin1_and_oversized_text_is_dropped() {
        let mut s = vec![3u8, 0, 0, 0];
        s.extend_from_slice(&3u32.to_be_bytes());
        s.extend_from_slice(&[b'a', 0xE9, b'z']);
        let mut big = vec![3u8, 0, 0, 0];
        big.extend_from_slice(&((MAX_CUT_TEXT + 1) as u32).to_be_bytes());
        big.resize(big.len() + MAX_CUT_TEXT + 1, b'x');
        s.extend_from_slice(&big);
        s.push(2); // Bell after the oversized payload proves it was fully drained
        let (events, _) = run(b"RFB 003.008\n", 4, 4, s);
        assert_eq!(events[0], RfbEvent::CutText("a\u{e9}z".into()));
        assert_eq!(events.iter().filter(|e| matches!(e, RfbEvent::CutText(_))).count(), 1);
        assert!(events.contains(&RfbEvent::Bell));
    }

    #[test]
    fn cursor_pseudo_encoding_decodes_mask() {
        let mut c = rect_hdr(1, 0, 2, 1, ENC_CURSOR);
        c.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        c.push(0b1000_0000);
        let (events, _) = run(b"RFB 003.008\n", 4, 4, update(&[c]));
        let cur = events
            .iter()
            .find_map(|e| match e {
                RfbEvent::Cursor(c) => Some(c.clone()),
                _ => None,
            })
            .expect("cursor event");
        assert_eq!((cur.hot_x, cur.width, cur.height), (1, 2, 1));
        assert_eq!(cur.rgba, vec![255, 0, 0, 255, 0, 0, 255, 0]);
    }

    /// Connects to the live QEMU VNC server (shared, no input) and checks a non-black frame
    /// arrives. Run with `cargo test -p wsm-cli rfb::tests::live -- --ignored`.
    #[test]
    #[ignore]
    fn live_vm_framebuffer_is_not_black() {
        let addr = std::env::var("WSM_VNC_ADDR").unwrap_or_else(|_| "127.0.0.1:5900".into());
        let sess = connect(&addr, &RfbOptions::loopback()).expect("connect to live VM");
        let fb = Arc::clone(&sess.fb);
        let writer = sess.writer.clone();
        let (tx, rx) = mpsc::channel();
        let _r = sess.spawn_reader(move |ev| {
            let _ = tx.send(ev);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut lit = 0usize;
        while std::time::Instant::now() < deadline {
            if let Ok(RfbEvent::Damage(_)) = rx.recv_timeout(Duration::from_millis(500)) {
                let g = fb.lock().unwrap();
                lit = g.pixels.iter().filter(|&&p| p & 0x00FF_FFFF != 0).count();
                eprintln!("live fb {}x{}: {lit} non-black pixels", g.width, g.height);
                if lit > (g.pixels.len() / 10) {
                    break;
                }
            }
        }
        writer.shutdown();
        assert!(lit > 0, "framebuffer stayed black");
    }
}
