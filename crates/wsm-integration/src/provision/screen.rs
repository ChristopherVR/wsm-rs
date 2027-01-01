//! Reading the VM's screen during the unattended install.
//!
//! macOS Recovery has no network path back to the host, so every command Orchard types into
//! Recovery's Terminal reports its result by painting the Terminal window one solid colour
//! (green success, red failure, magenta "the line never parsed", blue "no command-line
//! installer"), and the host reads that colour from a screen capture. The thresholds are
//! relative, so any Terminal theme works.
//!
//! The colour verdict channel and the idea of recognising the first-run setup by the geometry
//! of its centered card (any language) come from WSM (https://github.com/mxhm11cr/WSM,
//! `provisioner.cpp` and PR #99, Copyright 2026 mxhm11cr and WSM contributors, Apache-2.0).
//! This is an independent implementation from that behaviour; it uses no Apple screenshots.

use std::io::Write as _;

/// One captured frame, 8-bit RGB, row-major.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Frame {
    /// A frame of one colour (tests and synthetic frames).
    pub fn solid(width: u32, height: u32, c: [u8; 3]) -> Self {
        let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
        for _ in 0..width as usize * height as usize {
            rgb.extend_from_slice(&c);
        }
        Self { width, height, rgb }
    }

    /// From `0x00RRGGBB` pixels (the RFB client's framebuffer).
    pub fn from_xrgb(width: u32, height: u32, pixels: &[u32]) -> Self {
        let mut rgb = Vec::with_capacity(pixels.len() * 3);
        for p in pixels {
            rgb.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
        }
        Self { width, height, rgb }
    }

    #[inline]
    pub fn px(&self, x: u32, y: u32) -> [u8; 3] {
        let i = (y as usize * self.width as usize + x as usize) * 3;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }

    /// Paint a rectangle (tests and synthetic frames).
    pub fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, c: [u8; 3]) {
        let end = (x + w).min(self.width);
        if x >= end {
            return;
        }
        let row = c.repeat((end - x) as usize);
        for yy in y..(y + h).min(self.height) {
            let i = (yy as usize * self.width as usize + x as usize) * 3;
            self.rgb[i..i + row.len()].copy_from_slice(&row);
        }
    }

    fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.rgb.len() == self.width as usize * self.height as usize * 3
    }

    /// Sample every `step`-th pixel in both directions.
    fn samples(&self, step: u32) -> impl Iterator<Item = [u8; 3]> + '_ {
        let step = step.max(1);
        (0..self.height).step_by(step as usize).flat_map(move |y| {
            (0..self.width)
                .step_by(step as usize)
                .map(move |x| self.px(x, y))
        })
    }
}

/// Result a typed command painted on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing painted (still running, or nothing typed yet).
    None,
    Green,
    Red,
    /// The line never ran: keystrokes were lost and the shell could not parse it.
    Garbled,
    /// The command ran but found no command-line installer (`startosinstall`).
    Blue,
}

fn is_green([r, g, b]: [u8; 3]) -> bool {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    g > 120 && g > r + 40 && g > b + 40
}
fn is_red([r, g, b]: [u8; 3]) -> bool {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    r > 140 && r > g + 50 && r > b + 50
}
fn is_magenta([r, g, b]: [u8; 3]) -> bool {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    r > 110 && b > 110 && r > g + 40 && b > g + 40
}
fn is_blue([r, g, b]: [u8; 3]) -> bool {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    b > 120 && b > r + 50 && b > g + 50
}

/// Share of the screen a verdict colour must cover.
const VERDICT_MIN_SHARE: f64 = 0.04;
/// ... or this many pixels. Terminal's window keeps its size on a larger screen: the 585x405 one of
/// macOS 15.4's Recovery is 11 % of 1920x1080, but 3 % of 5120x1440.
const VERDICT_MIN_PX: usize = 150_000;

/// Classify the colour verdict on `frame`.
pub fn read_verdict(frame: &Frame) -> Verdict {
    if !frame.valid() {
        return Verdict::None;
    }
    let (mut n, mut g, mut r, mut m, mut b) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for p in frame.samples(3) {
        n += 1;
        if is_green(p) {
            g += 1;
        } else if is_red(p) {
            r += 1;
        } else if is_magenta(p) {
            m += 1;
        } else if is_blue(p) {
            b += 1;
        }
    }
    if n == 0 {
        return Verdict::None;
    }
    let share = |c: usize| c as f64 / n as f64;
    let best = [
        (Verdict::Green, g),
        (Verdict::Red, r),
        (Verdict::Garbled, m),
        (Verdict::Blue, b),
    ]
    .into_iter()
    .max_by_key(|(_, c)| *c)
    .expect("non-empty");
    // Every third pixel in both directions was looked at.
    if share(best.1) > VERDICT_MIN_SHARE || best.1 * 9 >= VERDICT_MIN_PX {
        best.0
    } else {
        Verdict::None
    }
}

/// Share of pixels that are not near-black (a sleeping or booting display reads close to 0).
pub fn lit_fraction(frame: &Frame) -> f64 {
    if !frame.valid() {
        return 0.0;
    }
    let (mut n, mut lit) = (0usize, 0usize);
    for [r, g, b] in frame.samples(7) {
        n += 1;
        if r as u32 + g as u32 + b as u32 > 60 {
            lit += 1;
        }
    }
    if n == 0 { 0.0 } else { lit as f64 / n as f64 }
}

/// 5 % of 2560x1440. The smallest Terminal window seen, 585x405, is larger.
const TERMINAL_MIN_PX: usize = 180_000;

/// Recovery's Terminal window: its background over more than 5 % of the screen, or over
/// `TERMINAL_MIN_PX` on a screen so large that the window is less than that. That is a
/// dark slate (about 38,44,56), as in macOS 26 Tahoe's Recovery, or the flat dark grey 30,30,30
/// of macOS 15.4's Recovery. Tahoe's own Recovery windows (language list, Time Machine) use
/// that grey too, over 20 % of the screen, so it only counts in the top-left area where
/// Terminal's first window opens (x under 28 %, y under 50 %): those windows are centered and
/// start right of it. Nothing is ever typed into Recovery's own windows, where Return would
/// start an action (measured live on both Recoveries).
pub fn terminal_visible(frame: &Frame) -> bool {
    if !frame.valid() {
        return false;
    }
    let near = |v: u8, t: i32, d: i32| (v as i32 - t).abs() <= d;
    let (w, h) = (frame.width, frame.height);
    let (mut n, mut hit) = (0usize, 0usize);
    for y in (0..h).step_by(6) {
        for x in (0..w).step_by(6) {
            let [r, g, b] = frame.px(x, y);
            n += 1;
            let slate =
                near(r, 38, 12) && near(g, 44, 12) && near(b, 56, 12) && b as i32 >= r as i32 + 8;
            let grey = near(r, 30, 1) && near(g, 30, 1) && near(b, 30, 1);
            if slate || (grey && x * 100 < w * 28 && y * 2 < h) {
                hit += 1;
            }
        }
    }
    n > 0 && (hit * 20 > n || hit * 36 >= TERMINAL_MIN_PX)
}

/// Coarse fingerprint of a frame: equal for frames that look the same (used to tell a settled
/// screen from one that is still changing).
pub fn frame_digest(frame: &Frame) -> u32 {
    let mut h = crc32fast::Hasher::new();
    h.update(&frame.width.to_le_bytes());
    h.update(&frame.height.to_le_bytes());
    if frame.valid() {
        for [r, g, b] in frame.samples(8) {
            h.update(&[r >> 4, g >> 4, b >> 4]);
        }
    }
    h.finalize()
}

/// Number of distinct (coarse) colours: a drawn interface has dozens, a boot screen a few.
pub fn colour_count(frame: &Frame) -> usize {
    let mut seen = std::collections::HashSet::new();
    if frame.valid() {
        for [r, g, b] in frame.samples(5) {
            seen.insert((r >> 3, g >> 3, b >> 3));
        }
    }
    seen.len()
}

/// The light card centered on screen that every Setup Assistant page draws, found by geometry
/// alone (any language, any resolution).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Card {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The card's light grey: near white, or the 236,236,236 that macOS 15.4's Setup Assistant
/// shows over its blurred wallpaper (seen in a live install).
fn is_card_white([r, g, b]: [u8; 3]) -> bool {
    let (lo, hi) = (r.min(g).min(b), r.max(g).max(b));
    lo >= 228 && hi - lo <= 8
}

/// Setup Assistant's card in points: it has this size on every screen. macOS draws a point as one
/// pixel, or as 2x2 on a screen it treats as Retina.
const CARD_POINTS: (u32, u32) = (800, 600);
/// The smallest card worth looking at on a large screen, a little under [`CARD_POINTS`]: its
/// bottom 63 points can be a darker bar (WSM `setup_assistant.cpp`, Reduce Transparency).
const CARD_MIN_PX: (u32, u32) = (720, 500);

/// The least width and height of a card: a share of the screen, but never more than
/// [`CARD_MIN_PX`]. The card is 42 % of a 1920x1080 screen's width, 23 % of 3440x1440, 16 % of
/// 5120x1440 and 10 % of 7680x2160, so a share alone misses it on wide and on very large screens.
fn least_card(screen_w: u32, screen_h: u32, height_share: u32) -> (u32, u32) {
    ((screen_w / 5).min(CARD_MIN_PX.0), (screen_h / height_share).min(CARD_MIN_PX.1))
}

/// Locate the centered light card, if one is on screen.
pub fn detect_card(frame: &Frame) -> Option<Card> {
    if !frame.valid() || frame.width < 320 || frame.height < 200 {
        return None;
    }
    let (w, h) = (frame.width, frame.height);
    let (min_run, min_height) = least_card(w, h, 6);
    // Shares of the width up to 16:9. A wider screen of the same height gets no more room.
    let off_center = (w * 15 / 100).min(h * 27 / 100);
    let tol = (w / 40).min(h / 22).max(4);
    // Per scanned row: the longest run of white pixels, if it is wide and centered.
    let mut rows: Vec<(u32, u32, u32)> = Vec::new();
    for y in (h / 12..h * 11 / 12).step_by(2) {
        let (mut best, mut x) = ((0u32, 0u32), 0u32);
        while x < w {
            if is_card_white(frame.px(x, y)) {
                let start = x;
                while x < w && is_card_white(frame.px(x, y)) {
                    x += 1;
                }
                if x - start > best.1 - best.0 {
                    best = (start, x);
                }
            } else {
                x += 1;
            }
        }
        let (lx, rx) = best;
        let run = rx - lx;
        let mid = (lx + rx) / 2;
        if run >= min_run && run <= w * 85 / 100 && mid.abs_diff(w / 2) <= off_center {
            rows.push((y, lx, rx));
        }
    }
    if rows.len() < (h / 24) as usize {
        return None;
    }
    let median = |mut v: Vec<u32>| {
        v.sort_unstable();
        v[v.len() / 2]
    };
    let lx = median(rows.iter().map(|r| r.1).collect());
    let rx = median(rows.iter().map(|r| r.2).collect());
    let kept: Vec<u32> = rows
        .iter()
        .filter(|r| r.1.abs_diff(lx) <= tol && r.2.abs_diff(rx) <= tol)
        .map(|r| r.0)
        .collect();
    if kept.len() < (h / 24) as usize {
        return None;
    }
    let top = *kept.iter().min()?;
    let bottom = *kept.iter().max()? + 1;
    let (cw, ch) = (rx - lx, bottom - top);
    if ch < min_height {
        return None;
    }
    let aspect = cw as f64 / ch as f64;
    if !(1.1..=1.75).contains(&aspect) {
        return None;
    }
    Some(Card {
        x: lx,
        y: top,
        width: cw,
        height: ch,
    })
}

/// The same card as a moment ago (within 2.5 % of its width).
pub fn same_card(a: Option<Card>, b: Option<Card>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    let tol = (a.width / 40).max(6);
    a.x.abs_diff(b.x) <= tol
        && a.y.abs_diff(b.y) <= tol
        && a.width.abs_diff(b.width) <= tol
        && a.height.abs_diff(b.height) <= tol
}

/// A card that stayed in place for a minute, while the disk has not grown for five, means the
/// install finished and macOS waits at its first-run setup. A card covering more than 60 % of
/// the screen is an ordinary white window, not Setup Assistant.
pub fn card_means_finished(
    card: Option<Card>,
    screen_w: u32,
    screen_h: u32,
    stable_secs: u64,
    quiet_secs: u64,
) -> bool {
    let Some(c) = card else {
        return false;
    };
    if screen_w == 0 || screen_h == 0 {
        return false;
    }
    // Setup Assistant's card is 800x600 at any resolution: 62 % by 75 % of the 1280x800
    // screen the install runs at, so up to four fifths counts (a maximised window is larger).
    // A card of exactly its size may be taller: it is 83 % of a screen that is 720 points high.
    let (min_w, min_h) = least_card(screen_w, screen_h, 5);
    let own_size = [1, 2].into_iter().any(|dpi| {
        c.width.abs_diff(CARD_POINTS.0 * dpi) <= 24 * dpi && c.height.abs_diff(CARD_POINTS.1 * dpi) <= 24 * dpi
    });
    let w_ok = c.width >= min_w && c.width <= screen_w * 4 / 5;
    let h_ok = c.height >= min_h && (own_size || c.height <= screen_h * 4 / 5);
    w_ok && h_ok && stable_secs >= 60 && quiet_secs >= 300
}

/// Recovery's main window (Restore, Reinstall, Web Browser, Disk Utility) with nothing over it.
/// macOS hides it while Terminal is open, so during the install it means that the installer is not
/// running. The window is 480 points wide and centred, but its height on the screen depends on the
/// resolution: look at every height for its four 52-point icons, 92 points apart, between plain
/// margins. Adapted from WSM's `recovery_window_visible` (`setup_assistant.cpp`, PR #302).
pub fn recovery_window_visible(frame: &Frame) -> bool {
    if !frame.valid() {
        return false;
    }
    let (width, height) = (frame.width as i32, frame.height as i32);
    [1, 2].into_iter().filter(|dpi| width >= 560 * dpi && height >= 450 * dpi).any(|dpi| {
        (0..height - 385 * dpi).any(|top| {
            // Whether more than `least` of an area's pixels match. The area is in points from the
            // middle of the screen and the top of the first icon.
            let mostly = |x: (i32, i32), y: (i32, i32), least: f64, matches: fn([u8; 3]) -> bool| {
                let (mut hit, mut all) = (0, 0);
                for y in (y.0..y.1).step_by(4) {
                    for x in (x.0..x.1).step_by(4) {
                        all += 1;
                        hit += matches(frame.px((width / 2 + x * dpi) as u32, (top + y * dpi) as u32)) as u32;
                    }
                }
                hit as f64 > least * all as f64
            };
            fn plain([r, g, b]: [u8; 3]) -> bool {
                (26..=34).contains(&r) && r.abs_diff(g) < 4 && g.abs_diff(b) < 4
            }
            fn row([r, g, b]: [u8; 3]) -> bool {
                r < 60 && r.abs_diff(g) < 5 && g.abs_diff(b) < 5
            }
            fn icon(c: [u8; 3]) -> bool {
                c.into_iter().any(|v| v > 100)
            }
            mostly((-236, -222), (0, 380), 0.95, plain)
                && mostly((222, 236), (0, 380), 0.95, plain)
                && (0..4).all(|i| {
                    mostly((-196, -152), (i * 92 + 4, i * 92 + 46), 0.55, icon)
                        && mostly((-196, -152), (i * 92 + 56, i * 92 + 86), 0.95, row)
                })
        })
    })
}

/// Draw Recovery's main window with `rows` entries, its first icon `top` points down (tests).
#[doc(hidden)]
pub fn draw_recovery_window(frame: &mut Frame, dpi: u32, top: u32, rows: u32) {
    let left = frame.width / 2 - 240 * dpi;
    frame.fill(left, top.saturating_sub(20) * dpi, 480 * dpi, 440 * dpi, [30, 30, 30]);
    for i in 0..rows {
        frame.fill(left + 40 * dpi, (top + i * 92) * dpi, 52 * dpi, 52 * dpi, [60, 120, 210]);
    }
}

/// Encode `frame` as a PNG (8-bit RGB), for the screen saved when a stage fails.
pub fn encode_png(frame: &Frame) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut crc = crc32fast::Hasher::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc.finalize().to_be_bytes());
    }
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&frame.width.to_be_bytes());
    ihdr.extend_from_slice(&frame.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    let stride = frame.width as usize * 3;
    let mut raw = Vec::with_capacity((stride + 1) * frame.height as usize);
    if frame.valid() {
        for row in frame.rgb.chunks(stride) {
            raw.push(0);
            raw.extend_from_slice(row);
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    let _ = z.write_all(&raw);
    let idat = z.finish().unwrap_or_default();
    chunk(&mut out, b"IDAT", &idat);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLATE: [u8; 3] = [38, 44, 56];
    const GREY: [u8; 3] = [128, 128, 128];

    /// A Terminal window (slate) on Recovery's grey desktop, with `fill` painted inside it.
    fn terminal_with(fill: Option<[u8; 3]>) -> Frame {
        let mut f = Frame::solid(1024, 768, GREY);
        f.fill(200, 150, 600, 400, SLATE);
        if let Some(c) = fill {
            f.fill(205, 175, 590, 370, c);
        }
        f
    }

    #[test]
    fn recognises_recoverys_main_window_at_any_resolution() {
        for (w, h, dpi) in [(1280, 720, 1), (1920, 1080, 1), (2560, 1440, 1), (1440, 900, 1), (3840, 2160, 2)] {
            for top in [40, 193, h / dpi - 420] {
                let mut f = Frame::solid(w, h, [23, 23, 23]);
                assert!(!recovery_window_visible(&f));
                draw_recovery_window(&mut f, dpi, top, 4);
                assert!(recovery_window_visible(&f), "{w}x{h} at {top}");
                // Three rows are another window.
                let mut three = Frame::solid(w, h, [23, 23, 23]);
                draw_recovery_window(&mut three, dpi, top, 3);
                assert!(!recovery_window_visible(&three));
                // Terminal in front of it.
                f.fill(w / 10, h / 10, w * 7 / 10, h * 7 / 10, [38, 44, 56]);
                assert!(!recovery_window_visible(&f));
            }
        }
        for c in [0, 30, 255] {
            assert!(!recovery_window_visible(&Frame::solid(1920, 1080, [c; 3])));
        }
        assert!(!recovery_window_visible(&Frame::solid(400, 300, [30; 3])));
    }

    /// `RECOVERY_PPM=<P6 capture of the middle 800x600 points, every second pixel>
    /// cargo test -p wsm-integration recovery_capture -- --ignored`.
    #[test]
    #[ignore = "needs a screen capture of Recovery"]
    fn recovery_capture_is_recognised() {
        let raw = std::fs::read(std::env::var_os("RECOVERY_PPM").expect("RECOVERY_PPM")).unwrap();
        let px = &raw[raw.len() - 400 * 300 * 3..];
        let want = std::env::var("RECOVERY_EXPECT").as_deref() != Ok("no");
        for (w, h) in [(1280, 800), (1920, 1080), (2560, 1440)] {
            let mut f = Frame::solid(w, h, [23; 3]);
            for (i, c) in px.chunks(3).enumerate() {
                let (x, y) = (i as u32 % 400 * 2, i as u32 / 400 * 2);
                f.fill(w / 2 - 400 + x, h / 2 - 300 + y, 2, 2, [c[0], c[1], c[2]]);
            }
            assert_eq!(recovery_window_visible(&f), want, "{w}x{h}");
        }
    }

    #[test]
    fn reads_each_verdict_colour_from_common_terminal_palettes() {
        assert_eq!(read_verdict(&terminal_with(None)), Verdict::None);
        // macOS Terminal "Basic" ANSI colours and Tahoe Recovery's muted green.
        for green in [[0, 187, 0], [108, 170, 113], [57, 181, 74]] {
            assert_eq!(
                read_verdict(&terminal_with(Some(green))),
                Verdict::Green,
                "{green:?}"
            );
        }
        for red in [[194, 54, 33], [187, 0, 0], [222, 56, 43]] {
            assert_eq!(
                read_verdict(&terminal_with(Some(red))),
                Verdict::Red,
                "{red:?}"
            );
        }
        for magenta in [[187, 0, 187], [211, 56, 211]] {
            assert_eq!(
                read_verdict(&terminal_with(Some(magenta))),
                Verdict::Garbled
            );
        }
        for blue in [[0, 0, 187], [73, 46, 225]] {
            assert_eq!(
                read_verdict(&terminal_with(Some(blue))),
                Verdict::Blue,
                "{blue:?}"
            );
        }
    }

    #[test]
    fn a_small_coloured_icon_is_not_a_verdict() {
        let mut f = terminal_with(None);
        f.fill(10, 10, 60, 60, [0, 200, 0]); // < 1 % of the screen
        assert_eq!(read_verdict(&f), Verdict::None);
        assert_eq!(
            read_verdict(&Frame {
                width: 4,
                height: 4,
                rgb: vec![]
            }),
            Verdict::None
        );
    }

    #[test]
    fn finds_the_terminal_window_only_when_it_is_there() {
        assert!(terminal_visible(&terminal_with(None)));
        assert!(!terminal_visible(&Frame::solid(1024, 768, GREY)));
        assert!(!terminal_visible(&Frame::solid(1024, 768, [0, 0, 0])));
        assert!(!terminal_visible(&Frame::solid(1024, 768, [255, 255, 255])));
    }

    /// macOS 15.4's Recovery (measured on a live VM): Terminal is a small flat 30,30,30
    /// window on a 15..26 gradient; the language picker is a 50,50,50 card whose list also uses
    /// 30,30,30.
    #[test]
    fn finds_the_dark_recovery_terminal() {
        let desktop = || {
            let mut f = Frame::solid(1920, 1080, [15, 15, 15]);
            for (i, v) in (16..=26u8).enumerate() {
                let i = i as u32;
                f.fill(80 * i, 50 * i, 1920 - 160 * i, 1080 - 100 * i, [v, v, v]);
            }
            f
        };
        let mut term = desktop();
        term.fill(42, 57, 585, 405, [30, 30, 30]);
        assert!(terminal_visible(&term));
        assert!(!terminal_visible(&desktop()));
        let mut picker = desktop();
        picker.fill(558, 240, 800, 600, [50, 50, 50]);
        picker.fill(830, 470, 250, 270, [30, 30, 30]);
        assert!(!terminal_visible(&picker));
        // macOS 26's Recovery: its centered Time Machine window is 30,30,30 over 22 %, and its
        // Terminal is slate in the top-left.
        let mut time_machine = desktop();
        time_machine.fill(562, 137, 796, 626, [30, 30, 30]);
        assert!(!terminal_visible(&time_machine));
        let mut tahoe = desktop();
        tahoe.fill(40, 82, 872, 466, [38, 44, 56]);
        assert!(terminal_visible(&tahoe));
    }

    #[test]
    fn lit_fraction_tells_dark_from_drawn_screens() {
        assert!(lit_fraction(&Frame::solid(640, 480, [0, 0, 0])) < 0.01);
        assert!(lit_fraction(&Frame::solid(640, 480, GREY)) > 0.99);
        let mut boot = Frame::solid(640, 480, [0, 0, 0]);
        boot.fill(300, 200, 40, 50, [255, 255, 255]); // Apple logo
        assert!(lit_fraction(&boot) < 0.05);
    }

    /// Setup Assistant-like frame: dark wallpaper with a centered 4:3 light card.
    fn setup_frame(w: u32, h: u32, card_w: u32) -> Frame {
        let mut f = Frame::solid(w, h, [40, 60, 90]);
        let card_h = card_w * 3 / 4;
        f.fill(
            (w - card_w) / 2,
            (h - card_h) / 2,
            card_w,
            card_h,
            [250, 250, 250],
        );
        // Some text on the card must not break detection.
        f.fill(
            (w - card_w) / 2 + 40,
            (h - card_h) / 2 + 60,
            card_w / 2,
            12,
            [30, 30, 30],
        );
        f
    }

    #[test]
    fn detects_the_setup_card_at_several_resolutions() {
        for (w, h, cw) in [
            (1280u32, 800u32, 640u32),
            (1920, 1080, 800),
            (2560, 1440, 1100),
        ] {
            let c = detect_card(&setup_frame(w, h, cw)).unwrap_or_else(|| panic!("{w}x{h}"));
            assert!(c.width.abs_diff(cw) <= 4, "{c:?}");
            assert!(c.height.abs_diff(cw * 3 / 4) <= 6, "{c:?}");
            assert!(card_means_finished(Some(c), w, h, 60, 300));
            assert!(!card_means_finished(Some(c), w, h, 59, 300));
            assert!(!card_means_finished(Some(c), w, h, 60, 299));
        }
    }

    /// Screens from 16:9 to 32:9 and up to 8K, with the scale macOS may use on them.
    const SCREENS: [(u32, u32, u32); 17] = [
        // 16:9 and 16:10
        (1280, 720, 1),
        (1280, 800, 1),
        (1920, 1080, 1),
        (2560, 1440, 1),
        (3840, 2160, 1),
        (3840, 2160, 2),
        (5120, 2880, 1),
        (7680, 4320, 1),
        // 21:9
        (2560, 1080, 1),
        (3440, 1440, 1),
        (3440, 1440, 2),
        (3840, 1600, 1),
        (5120, 2160, 1),
        // 32:9
        (3840, 1080, 1),
        (5120, 1440, 1),
        (5120, 1440, 2),
        (7680, 2160, 1),
    ];

    /// Setup Assistant's card at its real size, 800x600 points.
    #[test]
    fn detects_the_real_card_on_wide_and_large_screens() {
        for (w, h, dpi) in SCREENS {
            for white in [[250, 250, 250], [236, 236, 236]] {
                let mut f = setup_frame(w, h, 800 * dpi);
                let (x, y) = ((w - 800 * dpi) / 2, (h - 600 * dpi) / 2);
                f.fill(x, y, 800 * dpi, 600 * dpi, white);
                f.fill(x + 40 * dpi, y + 60 * dpi, 400 * dpi, 12 * dpi, [30, 30, 30]);
                let c = detect_card(&f).unwrap_or_else(|| panic!("{w}x{h} @{dpi}"));
                assert!(c.width.abs_diff(800 * dpi) <= 4 && c.height.abs_diff(600 * dpi) <= 6, "{w}x{h}: {c:?}");
                assert!(card_means_finished(Some(c), w, h, 60, 300), "{w}x{h} @{dpi}");
                assert!(!card_means_finished(Some(c), w, h, 59, 300));
                assert!(!card_means_finished(Some(c), w, h, 60, 299));
                // A darker bar over its bottom 63 points.
                f.fill(x, y + 537 * dpi, 800 * dpi, 63 * dpi, [128; 3]);
                let c = detect_card(&f).unwrap_or_else(|| panic!("{w}x{h} @{dpi} with a bar"));
                assert!(card_means_finished(Some(c), w, h, 60, 300), "{w}x{h} @{dpi} with a bar");
            }
        }
    }

    #[test]
    fn other_light_areas_are_no_card_on_any_screen() {
        // The limits no longer change above 3600 pixels of width and 3000 of height.
        for (w, h, _) in SCREENS.into_iter().filter(|s| s.2 == 1 && s.1 <= 1600) {
            let dark = || Frame::solid(w, h, [40, 60, 90]);
            let finished = |f: &Frame| card_means_finished(detect_card(f), w, h, 999, 999);
            let centered = |cw: u32, ch: u32| {
                let mut f = dark();
                f.fill((w - cw) / 2, (h - ch) / 2, cw, ch, [250; 3]);
                f
            };
            assert_eq!(detect_card(&dark()), None);
            assert!(!finished(&Frame::solid(w, h, [255; 3])), "{w}x{h} white");
            // Maximised, or all but a narrow frame.
            assert!(!finished(&centered(w * 19 / 20, h * 19 / 20)), "{w}x{h} maximised");
            // A square panel and a low strip.
            assert_eq!(detect_card(&centered(h * 7 / 10, h * 7 / 10)), None, "{w}x{h} square");
            assert_eq!(detect_card(&centered(h * 7 / 10, h / 4)), None, "{w}x{h} strip");
            // An alert or an installer's progress window.
            if w >= 2560 {
                assert_eq!(detect_card(&centered(480, 340)), None, "{w}x{h} alert");
            }
            // A card-sized window left of the middle, as Finder opens it. On a 16:9 screen and on a
            // wider one of the same height it may be off by the same number of pixels.
            let off = h * 30 / 100;
            if w / 2 > 400 + off {
                let mut f = dark();
                f.fill(w / 2 - 400 - off, (h - 600) / 2, 800, 600, [250; 3]);
                assert_eq!(detect_card(&f), None, "{w}x{h} off center");
            }
            // Tinted, so not the card.
            let mut f = dark();
            f.fill((w - 800) / 2, (h - 600) / 2, 800, 600, [236, 236, 200]);
            assert_eq!(detect_card(&f), None, "{w}x{h} tinted");
        }
    }

    /// Recovery comes before the card: its Terminal has the same size on every screen too.
    #[test]
    fn finds_terminal_and_its_verdicts_on_wide_and_large_screens() {
        for (w, h, dpi) in SCREENS {
            let mut f = Frame::solid(w, h, [20, 20, 20]);
            assert!(!terminal_visible(&f));
            // Recovery's own windows are in the middle and use Terminal's grey.
            let mut own = f.clone();
            own.fill(w / 2 - 398 * dpi, h / 2 - 313 * dpi, 796 * dpi, 626 * dpi, [30, 30, 30]);
            if w >= 1920 * dpi {
                assert!(!terminal_visible(&own), "{w}x{h} @{dpi}");
            }
            f.fill(42 * dpi, 57 * dpi, 585 * dpi, 405 * dpi, [30, 30, 30]);
            if w >= 1920 * dpi {
                assert!(terminal_visible(&f), "{w}x{h} @{dpi}");
            }
            assert_eq!(read_verdict(&f), Verdict::None);
            f.fill(42 * dpi, 85 * dpi, 585 * dpi, 377 * dpi, [0, 187, 0]);
            assert_eq!(read_verdict(&f), Verdict::Green, "{w}x{h} @{dpi}");
            // An icon is none, however large the screen.
            let mut icon = Frame::solid(w, h, [20, 20, 20]);
            icon.fill(10, 10, 128, 128, [0, 200, 0]);
            assert_eq!(read_verdict(&icon), Verdict::None);
        }
    }

    /// macOS 15.4's Setup Assistant: a 236,236,236 card over a blurred green wallpaper.
    #[test]
    fn detects_the_light_grey_card_of_macos_15() {
        let mut f = Frame::solid(1920, 1080, [40, 70, 30]);
        f.fill(0, 0, 400, 1080, [120, 60, 20]);
        f.fill(558, 240, 800, 600, [236, 236, 236]);
        let c = detect_card(&f).expect("card");
        assert!(c.width.abs_diff(800) <= 4 && c.height.abs_diff(600) <= 6, "{c:?}");
        assert!(card_means_finished(Some(c), 1920, 1080, 60, 300));
        // The same card on the 1280x800 install screen (seen in a live macOS 15.8 install).
        let c = Card { x: 240, y: 100, width: 800, height: 600 };
        assert!(card_means_finished(Some(c), 1280, 800, 60, 300));
        assert!(!card_means_finished(Some(Card { x: 0, y: 0, width: 1280, height: 770 }), 1280, 800, 999, 999));
        // A pale coloured panel is not the card.
        let mut tinted = Frame::solid(1920, 1080, [40, 70, 30]);
        tinted.fill(558, 240, 800, 600, [236, 236, 200]);
        assert_eq!(detect_card(&tinted), None);
    }

    #[test]
    fn no_card_on_dark_grey_or_full_white_screens() {
        assert_eq!(detect_card(&Frame::solid(1280, 800, [0, 0, 0])), None);
        assert_eq!(detect_card(&Frame::solid(1280, 800, GREY)), None);
        // A maximised white window is not a centered card.
        let white = Frame::solid(1280, 800, [255, 255, 255]);
        assert!(!card_means_finished(
            detect_card(&white),
            1280,
            800,
            999,
            999
        ));
        // A tall narrow white panel has the wrong shape.
        let mut f = Frame::solid(1280, 800, [0, 0, 0]);
        f.fill(540, 100, 300, 600, [255, 255, 255]);
        assert_eq!(detect_card(&f), None);
    }

    #[test]
    fn same_card_tolerates_small_shifts_only() {
        let a = Some(Card {
            x: 100,
            y: 100,
            width: 800,
            height: 600,
        });
        let b = Some(Card {
            x: 105,
            y: 98,
            width: 806,
            height: 596,
        });
        let c = Some(Card {
            x: 160,
            y: 100,
            width: 800,
            height: 600,
        });
        assert!(same_card(a, b));
        assert!(!same_card(a, c));
        assert!(!same_card(a, None));
    }

    #[test]
    fn digest_and_colours_track_screen_changes() {
        let a = terminal_with(None);
        let b = terminal_with(Some([0, 187, 0]));
        assert_eq!(frame_digest(&a), frame_digest(&a.clone()));
        assert_ne!(frame_digest(&a), frame_digest(&b));
        assert_eq!(colour_count(&Frame::solid(100, 100, GREY)), 1);
        assert!(colour_count(&a) >= 2);
    }

    #[test]
    fn png_has_valid_structure_and_pixels() {
        use std::io::Read;
        let mut f = Frame::solid(3, 2, [1, 2, 3]);
        f.fill(2, 1, 1, 1, [200, 100, 50]);
        let png = encode_png(&f);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 3);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        // IDAT follows IHDR (8 + 4 + 4 + 13 + 4 = 33).
        let len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&png[41..41 + len])
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(raw.len(), 2 * (1 + 9));
        assert_eq!(&raw[1 + 9 + 1 + 6..], &[200, 100, 50]);
        assert!(png.ends_with(&[0xAE, 0x42, 0x60, 0x82]), "IEND CRC");
    }

    #[test]
    fn converts_rfb_pixels() {
        let f = Frame::from_xrgb(2, 1, &[0x00112233, 0x00FFFFFF]);
        assert_eq!(f.px(0, 0), [0x11, 0x22, 0x33]);
        assert_eq!(f.px(1, 0), [255, 255, 255]);
    }
}
