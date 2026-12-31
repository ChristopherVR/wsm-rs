//! Pure pixel composition for the Linux viewer: 1:1 seamless crops with occlusion masking
//! and overlay layers, scaled desktop presentation, damage mapping, and the pixel
//! classifiers ported from the Windows viewer (menu bar span, title-bar drag zones).

use crate::corners::Corner;
use crate::rfb::{Framebuffer, Rect};

/// A 1:1 layer: window rectangle `dst` shows guest pixels starting at `(src_x, src_y)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layer {
    pub dst: Rect,
    pub src_x: u32,
    pub src_y: u32,
}

impl Layer {
    /// Guest-space rectangle this layer samples.
    pub fn src_rect(&self) -> Rect {
        Rect::new(self.src_x, self.src_y, self.dst.w, self.dst.h)
    }

    /// Map framebuffer damage to window damage for this layer.
    pub fn map_damage(&self, damage: &Rect) -> Option<Rect> {
        let i = damage.intersect(&self.src_rect())?;
        Some(Rect::new(
            self.dst.x + (i.x - self.src_x),
            self.dst.y + (i.y - self.src_y),
            i.w,
            i.h,
        ))
    }
}

/// Last unoccluded pixels of the tracked window (crop-relative), used to paint over
/// regions covered by higher-z windows of other apps.
#[derive(Debug, Default, Clone)]
pub struct CleanCache {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
    pub valid: bool,
}

impl CleanCache {
    pub fn reset(&mut self, w: u32, h: u32) {
        self.w = w;
        self.h = h;
        self.px.clear();
        self.px.resize(w as usize * h as usize, 0);
        self.valid = false;
    }

    /// Refresh the cache from the framebuffer inside window `region` (no covers active).
    pub fn update(&mut self, fb: &Framebuffer, base: &Layer, region: &Rect) {
        if self.w != base.dst.w || self.h != base.dst.h {
            self.reset(base.dst.w, base.dst.h);
        }
        let Some(r) = region.intersect(&base.dst) else {
            return;
        };
        for y in r.y..r.bottom() {
            let cy = y - base.dst.y;
            let gy = base.src_y + cy;
            if gy >= fb.height {
                break;
            }
            let cx0 = r.x - base.dst.x;
            let gx0 = base.src_x + cx0;
            if gx0 >= fb.width {
                continue;
            }
            let n = (r.w).min(fb.width - gx0) as usize;
            let s = gy as usize * fb.width as usize + gx0 as usize;
            let d = cy as usize * self.w as usize + cx0 as usize;
            self.px[d..d + n].copy_from_slice(&fb.pixels[s..s + n]);
        }
    }
}

fn fill(dst: &mut [u32], dst_w: u32, r: &Rect, color: u32) {
    for y in r.y..r.bottom() {
        let off = y as usize * dst_w as usize + r.x as usize;
        dst[off..off + r.w as usize].fill(color);
    }
}

/// Copy a 1:1 layer into `dst` within `region` (window coordinates, already clipped).
fn copy_layer(dst: &mut [u32], dst_w: u32, region: &Rect, fb: &Framebuffer, layer: &Layer) {
    let Some(r) = region.intersect(&layer.dst) else {
        return;
    };
    for y in r.y..r.bottom() {
        let gy = layer.src_y + (y - layer.dst.y);
        if gy >= fb.height {
            break;
        }
        let gx0 = layer.src_x + (r.x - layer.dst.x);
        if gx0 >= fb.width {
            continue;
        }
        let n = r.w.min(fb.width - gx0) as usize;
        let s = gy as usize * fb.width as usize + gx0 as usize;
        let d = y as usize * dst_w as usize + r.x as usize;
        dst[d..d + n].copy_from_slice(&fb.pixels[s..s + n]);
    }
}

/// Inputs for a 1:1 (seamless) composition pass.
pub struct Scene<'a> {
    pub base: Option<Layer>,
    /// Occluded regions of the base layer, relative to the crop origin.
    pub covers: &'a [Rect],
    pub clean: Option<&'a CleanCache>,
    pub overlays: &'a [Layer],
    pub background: u32,
}

/// Redraw `region` of a `dst_w x dst_h` buffer from the framebuffer.
pub fn compose_1to1(dst: &mut [u32], dst_w: u32, dst_h: u32, region: Rect, fb: &Framebuffer, scene: &Scene<'_>) {
    if dst.len() < dst_w as usize * dst_h as usize {
        return;
    }
    let Some(region) = region.clip_to(dst_w, dst_h) else {
        return;
    };
    fill(dst, dst_w, &region, scene.background);
    if let Some(base) = &scene.base {
        copy_layer(dst, dst_w, &region, fb, base);
        if let Some(clean) = scene.clean.filter(|c| c.valid && c.w == base.dst.w && c.h == base.dst.h) {
            for c in scene.covers {
                let win = Rect::new(base.dst.x + c.x, base.dst.y + c.y, c.w, c.h);
                let Some(r) = win.intersect(&region).and_then(|r| r.intersect(&base.dst)) else {
                    continue;
                };
                for y in r.y..r.bottom() {
                    let cy = (y - base.dst.y) as usize;
                    let cx = (r.x - base.dst.x) as usize;
                    let s = cy * clean.w as usize + cx;
                    let d = y as usize * dst_w as usize + r.x as usize;
                    dst[d..d + r.w as usize].copy_from_slice(&clean.px[s..s + r.w as usize]);
                }
            }
        }
    }
    for ov in scene.overlays {
        copy_layer(dst, dst_w, &region, fb, ov);
    }
}

/// A guest rectangle shown at a fixed offset from the host window's client origin. Unlike a
/// [`Layer`] it may extend past the window edges (a menu hanging below a short window), so
/// it can be presented as its own surface or clipped into the window as a fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub src_x: u32,
    pub src_y: u32,
}

impl Placed {
    /// Place guest rectangle `(sx, sy, w, h)` at window offset `(dx, dy)`, trimmed to the
    /// part that exists in an `fb_w x fb_h` framebuffer.
    pub fn new((dx, dy): (i64, i64), (sx, sy, w, h): (i64, i64, i64, i64), (fb_w, fb_h): (u32, u32)) -> Option<Self> {
        let (mut dx, mut dy, mut sx, mut sy, mut w, mut h) = (dx, dy, sx, sy, w, h);
        if sx < 0 {
            dx -= sx;
            w += sx;
            sx = 0;
        }
        if sy < 0 {
            dy -= sy;
            h += sy;
            sy = 0;
        }
        let w = w.min(fb_w as i64 - sx);
        let h = h.min(fb_h as i64 - sy);
        let fits = |v: i64| v >= i32::MIN as i64 && v <= i32::MAX as i64;
        (w > 0 && h > 0 && fits(dx) && fits(dy)).then_some(Self {
            x: dx as i32,
            y: dy as i32,
            w: w as u32,
            h: h as u32,
            src_x: sx as u32,
            src_y: sy as u32,
        })
    }

    pub fn contains(&self, px: i64, py: i64) -> bool {
        px >= self.x as i64 && py >= self.y as i64 && px < self.x as i64 + self.w as i64 && py < self.y as i64 + self.h as i64
    }

    /// Window-relative point -> guest point (no clamping).
    pub fn to_guest(self, px: i64, py: i64) -> (i64, i64) {
        (self.src_x as i64 + (px - self.x as i64), self.src_y as i64 + (py - self.y as i64))
    }

    pub fn src_rect(&self) -> Rect {
        Rect::new(self.src_x, self.src_y, self.w, self.h)
    }

    /// The part visible inside a `win_w x win_h` window, as a 1:1 layer.
    pub fn clip_to_window(&self, win_w: u32, win_h: u32) -> Option<Layer> {
        let (mut dx, mut dy, mut sx, mut sy) = (self.x as i64, self.y as i64, self.src_x as i64, self.src_y as i64);
        let (mut w, mut h) = (self.w as i64, self.h as i64);
        if dx < 0 {
            sx -= dx;
            w += dx;
            dx = 0;
        }
        if dy < 0 {
            sy -= dy;
            h += dy;
            dy = 0;
        }
        let w = w.min(win_w as i64 - dx);
        let h = h.min(win_h as i64 - dy);
        (w > 0 && h > 0).then(|| Layer {
            dst: Rect::new(dx as u32, dy as u32, w as u32, h as u32),
            src_x: sx as u32,
            src_y: sy as u32,
        })
    }

    /// This rectangle as a layer of its own `w x h` surface.
    pub fn own_surface_layer(&self) -> Layer {
        Layer {
            dst: Rect::new(0, 0, self.w, self.h),
            src_x: self.src_x,
            src_y: self.src_y,
        }
    }
}

/// Set every pixel of `region` opaque (alpha 0xFF in the top byte, as ARGB8888 surfaces
/// expect) and cut the window's four corners to `corner` (a plain number is a circular
/// radius) with anti-aliased,
/// premultiplied coverage (same geometry as the Windows viewer's DirectComposition path).
pub fn finish_alpha(dst: &mut [u32], dst_w: u32, dst_h: u32, region: Rect, corner: impl Into<Corner>) {
    finish_alpha_in(dst, dst_w, dst_h, region, Rect::new(0, 0, dst_w, dst_h), corner);
}

/// [`finish_alpha`] for a rounded rectangle `shape` inside the buffer: only pixels of
/// `region` inside `shape` are touched, so padding around it keeps its (transparent) value.
pub fn finish_alpha_in(dst: &mut [u32], dst_w: u32, dst_h: u32, region: Rect, shape: Rect, corner: impl Into<Corner>) {
    if dst.len() < dst_w as usize * dst_h as usize {
        return;
    }
    let Some(shape) = shape.clip_to(dst_w, dst_h) else {
        return;
    };
    let Some(region) = region.clip_to(dst_w, dst_h).and_then(|r| r.intersect(&shape)) else {
        return;
    };
    for y in region.y..region.bottom() {
        let off = y as usize * dst_w as usize;
        for p in &mut dst[off + region.x as usize..off + region.right() as usize] {
            *p |= 0xFF00_0000;
        }
    }
    let kept = corner.into().kept_mask(shape.w as usize, shape.h as usize);
    let (n, mask) = (kept.0, &kept.1);
    let r = n as u32;
    if r == 0 {
        return;
    }
    let (sx0, sy0, sx1, sy1) = (shape.x, shape.y, shape.right(), shape.bottom());
    // Corner squares as (x0, y0, mirror_x, mirror_y): coverage is computed in top-left
    // orientation and mirrored into the other three corners.
    let corners = [
        (sx0, sy0, false, false),
        (sx1 - r, sy0, true, false),
        (sx0, sy1 - r, false, true),
        (sx1 - r, sy1 - r, true, true),
    ];
    for (cx, cy, mx, my) in corners {
        let Some(i) = Rect::new(cx, cy, r, r).intersect(&region) else {
            continue;
        };
        for y in i.y..i.bottom() {
            let ly = if my { sy1 - 1 - y } else { y - sy0 };
            for x in i.x..i.right() {
                let lx = if mx { sx1 - 1 - x } else { x - sx0 };
                let cov = mask[ly as usize * n + lx as usize];
                if cov >= 1.0 {
                    continue;
                }
                let a = (cov * 255.0 + 0.5) as u32;
                let p = &mut dst[y as usize * dst_w as usize + x as usize];
                let ch = |s: u32| ((((*p >> s) & 0xFF) * a + 127) / 255) << s;
                *p = (a << 24) | ch(16) | ch(8) | ch(0);
            }
        }
    }
}

/// Layout of a popup as a Wayland sub-surface of a window at output scale `scale`.
///
/// Guest pixels are 1:1 with physical pixels, but sub-surface positions are in the parent's
/// surface-local (logical) coordinates and the buffer is mapped to a logical size, either
/// by an integer `wl_surface.set_buffer_scale` or by a `wp_viewport` destination
/// (fractional scales). The popup content is placed inside a slightly padded, transparent
/// buffer so that it lands on its exact physical window offset even when that offset is not
/// a multiple of the scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubsurfaceGeom {
    /// Sub-surface position relative to the parent surface (logical).
    pub pos: (i32, i32),
    /// Buffer size (buffer pixels; one buffer pixel is one physical pixel).
    pub buf: (u32, u32),
    /// Offset of the popup content inside the buffer.
    pub content: (u32, u32),
    /// `wl_surface.set_buffer_scale` value (1 when a viewport is used).
    pub buffer_scale: i32,
    /// `wp_viewport.set_destination` size (logical), for fractional scales.
    pub dest: Option<(i32, i32)>,
    /// Physical window position of the buffer's top-left pixel.
    origin: (f64, f64),
    /// Buffer pixels per logical unit, per axis.
    ratio: (f64, f64),
}

impl SubsurfaceGeom {
    /// Layout for a `w x h` popup at physical window offset `(x, y)`. Integer scales use
    /// `set_buffer_scale` when `buffer_scale_ok` (wl_surface v3+), otherwise (and for
    /// fractional scales) a viewport when `viewporter`. `None` when neither is possible.
    pub fn new(x: i32, y: i32, w: u32, h: u32, scale: f64, buffer_scale_ok: bool, viewporter: bool) -> Option<Self> {
        if w == 0 || h == 0 || !scale.is_finite() || !(0.25..=16.0).contains(&scale) {
            return None;
        }
        let int = scale.round();
        if (scale - int).abs() < 1e-6 && int >= 1.0 && (int == 1.0 || buffer_scale_ok) {
            let s = int as i64;
            let axis = |v: i32, len: u32| {
                let v = v as i64;
                let pos = v.div_euclid(s);
                let off = v.rem_euclid(s);
                let buf = (off + len as i64 + s - 1) / s * s;
                (pos, off, buf)
            };
            let (px, ox, bw) = axis(x, w);
            let (py, oy, bh) = axis(y, h);
            return Some(Self {
                pos: (px as i32, py as i32),
                buf: (bw as u32, bh as u32),
                content: (ox as u32, oy as u32),
                buffer_scale: s as i32,
                dest: None,
                origin: ((px * s) as f64, (py * s) as f64),
                ratio: (s as f64, s as f64),
            });
        }
        if !viewporter {
            return None;
        }
        let axis = |v: i32, len: u32| {
            let v = v as i64;
            let mut pos = (v as f64 / scale).floor() as i64;
            // The physical pixel the compositor puts the surface origin on.
            while pos > i64::from(i32::MIN) && ((pos as f64) * scale).round() as i64 > v {
                pos -= 1;
            }
            let origin = ((pos as f64) * scale).round() as i64;
            let off = v - origin;
            let need = off + len as i64;
            let dest = ((need as f64 / scale) - 1e-9).ceil().max(1.0) as i64;
            let buf = ((dest as f64 * scale).round() as i64).max(need);
            (pos, off, buf, dest, origin)
        };
        let (px, ox, bw, dw, gx) = axis(x, w);
        let (py, oy, bh, dh, gy) = axis(y, h);
        Some(Self {
            pos: (px as i32, py as i32),
            buf: (bw as u32, bh as u32),
            content: (ox as u32, oy as u32),
            buffer_scale: 1,
            dest: Some((dw as i32, dh as i32)),
            origin: (gx as f64, gy as f64),
            ratio: (bw as f64 / dw as f64, bh as f64 / dh as f64),
        })
    }

    /// Rectangle of the popup content inside the buffer.
    pub fn content_rect(&self, w: u32, h: u32) -> Rect {
        Rect::new(self.content.0, self.content.1, w, h)
    }

    /// Surface-local (logical) pointer position -> physical main-window position.
    pub fn window_point(self, lx: f64, ly: f64) -> (f64, f64) {
        (self.origin.0 + lx * self.ratio.0, self.origin.1 + ly * self.ratio.1)
    }
}

/// Aspect-preserving viewport of the framebuffer inside the window (integer pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewport {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Viewport {
    pub fn fit(dst_w: u32, dst_h: u32, fb_w: u32, fb_h: u32) -> Self {
        let (ox, oy, vw, vh) =
            crate::viewer::compute_viewport_rect(dst_w as i32, dst_h as i32, fb_w, fb_h);
        let w = (vw.round() as u32).clamp(1, dst_w.max(1));
        let h = (vh.round() as u32).clamp(1, dst_h.max(1));
        Self {
            x: (ox.round().max(0.0) as u32).min(dst_w.saturating_sub(w)),
            y: (oy.round().max(0.0) as u32).min(dst_h.saturating_sub(h)),
            w,
            h,
        }
    }

    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }

    /// Window pixel -> framebuffer pixel (clamped).
    pub fn to_fb(self, wx: f64, wy: f64, fb_w: u32, fb_h: u32) -> (u32, u32) {
        let fx = ((wx - self.x as f64) / self.w.max(1) as f64 * fb_w as f64).floor();
        let fy = ((wy - self.y as f64) / self.h.max(1) as f64 * fb_h as f64).floor();
        (
            fx.clamp(0.0, fb_w.saturating_sub(1) as f64) as u32,
            fy.clamp(0.0, fb_h.saturating_sub(1) as f64) as u32,
        )
    }

    /// Framebuffer damage -> window damage (padded by the filter footprint).
    pub fn map_damage(&self, d: &Rect, fb_w: u32, fb_h: u32) -> Rect {
        let sx = self.w as f64 / fb_w.max(1) as f64;
        let sy = self.h as f64 / fb_h.max(1) as f64;
        let x0 = (self.x as f64 + d.x as f64 * sx - 2.0).floor().max(0.0) as u32;
        let y0 = (self.y as f64 + d.y as f64 * sy - 2.0).floor().max(0.0) as u32;
        let x1 = (self.x as f64 + d.right() as f64 * sx + 2.0).ceil() as u32;
        let y1 = (self.y as f64 + d.bottom() as f64 * sy + 2.0).ceil() as u32;
        Rect::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }
}

#[inline]
fn lerp_px(a: u32, b: u32, t: u32) -> u32 {
    // t in 0..=256
    let inv = 256 - t;
    let ch = |s: u32| (((a >> s) & 0xFF) * inv + ((b >> s) & 0xFF) * t) >> 8;
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Draw the whole framebuffer scaled into viewport `vp` (bilinear), within `region`.
pub fn compose_scaled(dst: &mut [u32], dst_w: u32, dst_h: u32, region: Rect, fb: &Framebuffer, vp: &Viewport, background: u32) {
    if dst.len() < dst_w as usize * dst_h as usize {
        return;
    }
    let Some(region) = region.clip_to(dst_w, dst_h) else {
        return;
    };
    fill(dst, dst_w, &region, background);
    let Some(r) = region.intersect(&vp.rect()) else {
        return;
    };
    let fw = fb.width as usize;
    if vp.w == fb.width && vp.h == fb.height {
        let layer = Layer {
            dst: vp.rect(),
            src_x: 0,
            src_y: 0,
        };
        copy_layer(dst, dst_w, &r, fb, &layer);
        return;
    }
    // 16.16 fixed-point source coordinates of pixel centres.
    let step_x = ((fb.width as u64) << 16) / vp.w.max(1) as u64;
    let step_y = ((fb.height as u64) << 16) / vp.h.max(1) as u64;
    let max_x = fb.width.saturating_sub(1) as i64;
    let max_y = fb.height.saturating_sub(1) as i64;
    let xs: Vec<(usize, usize, u32)> = (r.x..r.right())
        .map(|x| {
            let s = ((x - vp.x) as i64 * step_x as i64) + (step_x as i64 >> 1) - (1 << 15);
            let s = s.max(0);
            let x0 = (s >> 16).min(max_x);
            let x1 = (x0 + 1).min(max_x);
            (x0 as usize, x1 as usize, ((s & 0xFFFF) >> 8) as u32)
        })
        .collect();
    for y in r.y..r.bottom() {
        let s = ((y - vp.y) as i64 * step_y as i64) + (step_y as i64 >> 1) - (1 << 15);
        let s = s.max(0);
        let y0 = (s >> 16).min(max_y) as usize;
        let y1 = ((s >> 16) + 1).min(max_y) as usize;
        let ty = ((s & 0xFFFF) >> 8) as u32;
        let row0 = &fb.pixels[y0 * fw..(y0 + 1) * fw];
        let row1 = &fb.pixels[y1 * fw..(y1 + 1) * fw];
        let d = y as usize * dst_w as usize + r.x as usize;
        for (i, &(x0, x1, tx)) in xs.iter().enumerate() {
            let top = lerp_px(row0[x0], row0[x1], tx);
            let bot = lerp_px(row1[x0], row1[x1], tx);
            dst[d + i] = lerp_px(top, bot, ty);
        }
    }
}

/// Detect the macOS menu bar height and the app-menu span (between the Apple logo and the
/// status items), like the Windows viewer. Returns `(x0, x1, height)`.
pub fn detect_menubar(fb: &Framebuffer) -> Option<(u32, u32, u32)> {
    let fw = fb.width as usize;
    let fh = fb.height as usize;
    if fw <= 200 || fh <= 100 {
        return None;
    }
    let px = |x: usize, y: usize| fb.pixels[y * fw + x];
    let chan = |p: u32| [(p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF];
    let diff = |a: u32, b: u32| {
        let (a, b) = (chan(a), chan(b));
        (0..3).map(|i| (a[i] as i32 - b[i] as i32).abs()).max().unwrap_or(0)
    };
    let bg = px(fw / 2, 1);
    let mut bar_h = 0usize;
    while bar_h < fh.min(48) && diff(px(fw / 2, bar_h), bg) < 12 {
        bar_h += 1;
    }
    if bar_h < 18 {
        return None;
    }
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for x in 0..(fw * 3 / 4) {
        let ink = ((bar_h / 6)..(bar_h * 5 / 6)).any(|y| diff(px(x, y), bg) > 40);
        if ink && start.is_none() {
            start = Some(x);
        } else if !ink
            && let Some(sx) = start.take() {
                runs.push((sx, x - 1));
            }
    }
    if runs.len() < 2 || runs[0].0 >= 60 {
        return None;
    }
    let x0 = (runs[0].1 + 10).min(fw - 1);
    let mut x1 = runs[1].1;
    for r in &runs[2..] {
        if r.0.saturating_sub(x1) >= 120 {
            break;
        }
        x1 = r.1;
    }
    let x1 = (x1 + 14).min(fw);
    (x1 > x0 + 40).then_some((x0 as u32, x1 as u32, bar_h as u32))
}

/// What a press at crop-relative `(rx, ry)` should do in a borderless seamless window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionHit {
    /// Forward to macOS.
    Client,
    /// Move the host window.
    Caption,
    Close,
    Minimize,
    Zoom,
}

/// Port of the Windows viewer's title-bar pixel classifier: empty title-bar space drags
/// the host window, the traffic lights map to host window actions, everything that looks
/// like a control (text, icons, buttons) goes to macOS.
pub fn classify_caption(fb: &Framebuffer, crop: &Rect, rx: i32, ry: i32) -> CaptionHit {
    let cw = crop.w as i32;
    let ch = crop.h as i32;
    if rx < 0 || ry < 0 || rx >= cw || ry >= ch {
        return CaptionHit::Client;
    }
    if (8..=34).contains(&ry) {
        if (6..=26).contains(&rx) {
            return CaptionHit::Close;
        } else if (28..=46).contains(&rx) {
            return CaptionHit::Minimize;
        } else if (48..=68).contains(&rx) {
            return CaptionHit::Zoom;
        }
    }
    if ry >= 56 || rx >= cw - 8 {
        return CaptionHit::Client;
    }
    if ry < 10 || rx < 76 {
        return CaptionHit::Caption;
    }
    let at = |x: i32, y: i32| -> u32 {
        let x = x.clamp(0, cw - 1) as u32 + crop.x;
        let y = y.clamp(0, ch - 1) as u32 + crop.y;
        fb.pixel(x, y)
    };
    let chan = |p: u32| [((p >> 16) & 0xFF) as i32, ((p >> 8) & 0xFF) as i32, (p & 0xFF) as i32];
    let diff = |a: u32, b: u32| {
        let (a, b) = (chan(a), chan(b));
        (a[0] - b[0]).abs().max((a[1] - b[1]).abs()).max((a[2] - b[2]).abs())
    };
    let mut smooth = true;
    'outer: for dy in -5..=5 {
        let yy = ry + dy;
        if yy < 0 || yy + 1 >= ch {
            continue;
        }
        for dx in -7..=7 {
            let xx = rx + dx;
            if xx < 0 || xx + 1 >= cw {
                continue;
            }
            let q = at(xx, yy);
            if diff(q, at(xx + 1, yy)) > 8 || diff(q, at(xx, yy + 1)) > 8 {
                smooth = false;
                break 'outer;
            }
        }
    }
    if smooth {
        return CaptionHit::Caption;
    }
    let center = at(rx, ry);
    let mut plain = 0;
    let mut total = 0;
    for dy in -5..=5 {
        for dx in -7..=7 {
            let (xx, yy) = (rx + dx, ry + dy);
            if xx < 0 || yy < 0 || xx >= cw || yy >= ch {
                continue;
            }
            let q = at(xx, yy);
            total += 1;
            if diff(q, center) <= 6 {
                plain += 1;
                continue;
            }
            let c = chan(q);
            let grey = (c[2] - c[1]).abs() <= 10 && (c[1] - c[0]).abs() <= 10;
            if !grey {
                return CaptionHit::Client;
            }
        }
    }
    if total > 0 && plain * 2 >= total {
        CaptionHit::Caption
    } else {
        CaptionHit::Client
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb_pattern(w: u32, h: u32) -> Framebuffer {
        let mut fb = Framebuffer::new(w, h);
        for y in 0..h {
            for x in 0..w {
                fb.pixels[(y * w + x) as usize] = (x << 8) | y;
            }
        }
        fb
    }

    #[test]
    fn seamless_crop_with_cover_and_overlay() {
        let mut fb = fb_pattern(20, 20);
        let base = Layer {
            dst: Rect::new(0, 0, 6, 4),
            src_x: 5,
            src_y: 5,
        };
        let mut clean = CleanCache::default();
        clean.update(&fb, &base, &Rect::new(0, 0, 6, 4));
        clean.valid = true;
        // Another app's window now covers part of the crop in the live framebuffer.
        for p in fb.pixels.iter_mut() {
            *p = 0xFF_0000;
        }
        let covers = [Rect::new(1, 1, 2, 2)];
        let overlay = [Layer {
            dst: Rect::new(4, 0, 2, 1),
            src_x: 0,
            src_y: 0,
        }];
        let scene = Scene {
            base: Some(base),
            covers: &covers,
            clean: Some(&clean),
            overlays: &overlay,
            background: 0x123456,
        };
        let mut dst = vec![0u32; 8 * 5];
        compose_1to1(&mut dst, 8, 5, Rect::new(0, 0, 8, 5), &fb, &scene);
        assert_eq!(dst[0], 0xFF_0000); // live pixel outside the cover
        assert_eq!(dst[8 + 1], (6 << 8) | 6); // covered: clean pixel from (5+1, 5+1)
        assert_eq!(dst[4], 0xFF_0000); // overlay pulls live guest pixel
        assert_eq!(dst[7], 0x123456); // outside the crop: background
        assert_eq!(dst[4 * 8], 0x123456);
    }

    #[test]
    fn layer_damage_mapping_and_out_of_range_sources() {
        let l = Layer {
            dst: Rect::new(10, 0, 5, 5),
            src_x: 100,
            src_y: 50,
        };
        assert_eq!(l.map_damage(&Rect::new(98, 52, 4, 1)), Some(Rect::new(10, 2, 2, 1)));
        assert_eq!(l.map_damage(&Rect::new(0, 0, 4, 4)), None);
        // A crop that runs past the framebuffer must not panic.
        let fb = Framebuffer::new(102, 52);
        let mut dst = vec![0u32; 20 * 5];
        let scene = Scene {
            base: Some(l),
            covers: &[],
            clean: None,
            overlays: &[],
            background: 7,
        };
        compose_1to1(&mut dst, 20, 5, Rect::new(0, 0, 100, 100), &fb, &scene);
        assert_eq!((dst[10], dst[11], dst[12]), (0, 0, 7));
        assert_eq!(dst[19], 7);
    }

    #[test]
    fn scaled_viewport_letterboxes_and_maps_points() {
        let vp = Viewport::fit(200, 100, 400, 100);
        assert_eq!(vp, Viewport { x: 0, y: 25, w: 200, h: 50 });
        assert_eq!(vp.to_fb(100.0, 50.0, 400, 100), (200, 50));
        let fb = fb_pattern(400, 100);
        let mut dst = vec![0u32; 200 * 100];
        compose_scaled(&mut dst, 200, 100, Rect::new(0, 0, 200, 100), &fb, &vp, 1);
        assert_eq!(dst[0], 1);
        assert_ne!(dst[30 * 200 + 50], 1);
        let d = vp.map_damage(&Rect::new(0, 0, 400, 100), 400, 100);
        assert!(d.w >= 200 && d.h >= 50);
    }

    #[test]
    fn rounded_corners_are_transparent_and_premultiplied() {
        let (w, h) = (64u32, 48u32);
        let mut px = vec![0x00C8_C8C8u32; (w * h) as usize];
        finish_alpha(&mut px, w, h, Rect::new(0, 0, w, h), 12);
        let at = |x: u32, y: u32| px[(y * w + x) as usize];
        // Every corner pixel is fully transparent (premultiplied black).
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_eq!(at(x, y), 0, "corner ({x},{y})");
        }
        // Interior and straight edges are opaque and unchanged.
        assert_eq!(at(32, 24), 0xFFC8_C8C8);
        assert_eq!(at(32, 0), 0xFFC8_C8C8);
        assert_eq!(at(0, 24), 0xFFC8_C8C8);
        // Anti-aliased edge: partial alpha with colour premultiplied by it.
        let edge = at(2, 4);
        let a = edge >> 24;
        assert!(a > 0 && a < 255, "alpha {a}");
        assert!((edge >> 16) & 0xFF <= a);
        // The four corners are mirror images of each other.
        for (x, y) in [(2, 3), (5, 1), (3, 7)] {
            let v = at(x, y);
            assert_eq!(v, at(w - 1 - x, y));
            assert_eq!(v, at(x, h - 1 - y));
            assert_eq!(v, at(w - 1 - x, h - 1 - y));
        }
    }

    #[test]
    fn finish_alpha_only_touches_the_region_and_clamps_the_radius() {
        let (w, h) = (20u32, 10u32);
        let mut px = vec![0x0011_2233u32; (w * h) as usize];
        finish_alpha(&mut px, w, h, Rect::new(10, 0, 10, 10), 0);
        assert_eq!(px[0], 0x0011_2233);
        assert_eq!(px[10], 0xFF11_2233);
        // Radius larger than half the window is clamped instead of panicking.
        let mut px = vec![0x00FF_FFFFu32; 16];
        finish_alpha(&mut px, 4, 4, Rect::new(0, 0, 4, 4), 50);
        assert!(px[0] >> 24 < 0x80, "corner of a radius-2 cut is mostly transparent");
        assert_eq!(px[5] >> 24, 0xFF);
        // A zero-sized buffer is ignored.
        finish_alpha(&mut [], 0, 0, Rect::new(0, 0, 4, 4), 8);
    }

    #[test]
    fn placed_popups_extend_past_the_window_and_clip_as_fallback() {
        // Menu at guest (300, 500) under a window cropped at (100, 100) 400x300: it starts
        // inside the window and hangs 150 px below it.
        let p = Placed::new((200, 350), (300, 450, 120, 200), (1920, 1080)).unwrap();
        assert_eq!((p.x, p.y, p.w, p.h, p.src_x, p.src_y), (200, 350, 120, 200, 300, 450));
        assert!(p.contains(250, 500));
        assert!(!p.contains(199, 400));
        assert_eq!(p.to_guest(250, 500), (350, 600));
        assert_eq!(p.own_surface_layer().dst, Rect::new(0, 0, 120, 200));
        // Clipped into a 400x300 window nothing is left (it starts at y = 350).
        assert_eq!(p.clip_to_window(400, 300), None);
        let l = p.clip_to_window(400, 400).unwrap();
        assert_eq!((l.dst, l.src_x, l.src_y), (Rect::new(200, 350, 120, 50), 300, 450));
        // Negative window offset (menu opened left of the window) clips the source too.
        let q = Placed::new((-30, 10), (70, 110, 100, 50), (1920, 1080)).unwrap();
        let l = q.clip_to_window(400, 300).unwrap();
        assert_eq!((l.dst, l.src_x), (Rect::new(0, 10, 70, 50), 100));
        // Source outside the framebuffer is trimmed; fully outside yields nothing.
        let r = Placed::new((0, 0), (-10, 1070, 50, 40), (1920, 1080)).unwrap();
        assert_eq!((r.x, r.w, r.h, r.src_x, r.src_y), (10, 40, 10, 0, 1070));
        assert_eq!(Placed::new((0, 0), (1920, 0, 50, 40), (1920, 1080)), None);
    }

    #[test]
    fn subsurface_geom_at_scale_1_is_the_identity() {
        let g = SubsurfaceGeom::new(-30, 350, 120, 201, 1.0, false, false).unwrap();
        assert_eq!((g.pos, g.buf, g.content, g.buffer_scale, g.dest), ((-30, 350), (120, 201), (0, 0), 1, None));
        assert_eq!(g.window_point(10.5, 3.0), (-19.5, 353.0));
    }

    #[test]
    fn subsurface_geom_integer_scale_pads_to_land_on_exact_pixels() {
        // Popup at physical (201, -3) 121x50 on a scale-2 window.
        let g = SubsurfaceGeom::new(201, -3, 121, 50, 2.0, true, false).unwrap();
        assert_eq!(g.buffer_scale, 2);
        assert_eq!(g.dest, None);
        // Logical position floors; the remainder becomes a content offset in the buffer.
        assert_eq!(g.pos, (100, -2));
        assert_eq!(g.content, (1, 1));
        // Buffer covers offset + content and is a multiple of the scale (protocol rule).
        assert_eq!(g.buf, (122, 52));
        assert_eq!((g.buf.0 % 2, g.buf.1 % 2), (0, 0));
        // Content top-left lands on the exact physical offset: pos * scale + content.
        assert_eq!(g.pos.0 * 2 + g.content.0 as i32, 201);
        assert_eq!(g.pos.1 * 2 + g.content.1 as i32, -3);
        // Pointer at logical (0.5, 0.5) of the popup surface is physical buffer pixel (1, 1),
        // i.e. the content's first pixel at window (201, -3).
        assert_eq!(g.window_point(0.5, 0.5), (201.0, -3.0));
        assert_eq!(g.window_point(30.0, 10.0), (260.0, 16.0));
        // Scale 3, aligned offset: no padding needed on that axis.
        let g = SubsurfaceGeom::new(300, 31, 90, 10, 3.0, true, false).unwrap();
        assert_eq!((g.pos, g.content, g.buf, g.buffer_scale), ((100, 10), (0, 1), (90, 12), 3));
        // Integer scale > 1 needs wl_surface v3 (set_buffer_scale) or a viewporter.
        assert_eq!(SubsurfaceGeom::new(0, 0, 10, 10, 2.0, false, false), None);
        let v = SubsurfaceGeom::new(0, 0, 10, 10, 2.0, false, true).unwrap();
        assert_eq!((v.buffer_scale, v.dest, v.buf), (1, Some((5, 5)), (10, 10)));
    }

    #[test]
    fn subsurface_geom_fractional_scale_uses_a_viewport() {
        assert_eq!(SubsurfaceGeom::new(0, 0, 10, 10, 1.5, true, false), None);
        for &scale in &[1.25, 1.5, 1.75, 2.25] {
            for &(x, y, w, h) in &[(0, 0, 100, 40), (201, 37, 121, 51), (-45, -7, 33, 9), (999, 1, 1, 1)] {
                let g = SubsurfaceGeom::new(x, y, w, h, scale, true, true).unwrap();
                assert_eq!(g.buffer_scale, 1);
                let (dw, dh) = g.dest.unwrap();
                // The buffer holds the content and maps to the destination at ~`scale`.
                assert!(g.buf.0 >= g.content.0 + w && g.buf.1 >= g.content.1 + h, "{g:?}");
                assert!((g.buf.0 as f64 - dw as f64 * scale).abs() <= 0.5 + 1e-9, "{g:?}");
                assert!((g.buf.1 as f64 - dh as f64 * scale).abs() <= 0.5 + 1e-9, "{g:?}");
                // The surface origin is the physical pixel the logical position rounds to, and
                // the content offset puts the popup on its exact pixel.
                let ox = (g.pos.0 as f64 * scale).round() as i32;
                let oy = (g.pos.1 as f64 * scale).round() as i32;
                assert_eq!((ox + g.content.0 as i32, oy + g.content.1 as i32), (x, y), "{g:?}");
                assert!((g.content.0 as f64) < scale + 1.0 && (g.content.1 as f64) < scale + 1.0);
                // Hit-testing: the logical point at the content's top-left maps back to (x, y).
                let lx = g.content.0 as f64 * dw as f64 / g.buf.0 as f64;
                let ly = g.content.1 as f64 * dh as f64 / g.buf.1 as f64;
                let (wx, wy) = g.window_point(lx, ly);
                assert!((wx - x as f64).abs() < 1e-6 && (wy - y as f64).abs() < 1e-6, "{g:?}");
            }
        }
        // Nonsense scales are refused.
        assert_eq!(SubsurfaceGeom::new(0, 0, 10, 10, 0.0, true, true), None);
        assert_eq!(SubsurfaceGeom::new(0, 0, 10, 10, f64::NAN, true, true), None);
        assert_eq!(SubsurfaceGeom::new(0, 0, 0, 10, 1.0, true, true), None);
    }

    #[test]
    fn finish_alpha_in_rounds_an_inner_shape_and_keeps_padding_transparent() {
        let (w, h) = (40u32, 30u32);
        let shape = Rect::new(1, 1, 36, 26);
        let mut px = vec![0u32; (w * h) as usize];
        for y in shape.y..shape.bottom() {
            for x in shape.x..shape.right() {
                px[(y * w + x) as usize] = 0x00C8_C8C8;
            }
        }
        finish_alpha_in(&mut px, w, h, Rect::new(0, 0, w, h), shape, 8);
        let at = |x: u32, y: u32| px[(y * w + x) as usize];
        // Padding row/column and the area right of the shape stay fully transparent.
        for (x, y) in [(0, 0), (0, 10), (20, 0), (38, 10), (39, 29), (20, 27)] {
            assert_eq!(at(x, y), 0, "padding ({x},{y})");
        }
        // Shape corners are cut; the shape interior and edge midpoints are opaque.
        assert_eq!(at(1, 1), 0);
        assert_eq!(at(36, 26), 0);
        assert_eq!(at(20, 14), 0xFFC8_C8C8);
        assert_eq!(at(20, 1), 0xFFC8_C8C8);
        assert_eq!(at(1, 14), 0xFFC8_C8C8);
        // Same corner geometry as a buffer that is exactly the shape.
        let mut solo = vec![0x00C8_C8C8u32; 36 * 26];
        finish_alpha(&mut solo, 36, 26, Rect::new(0, 0, 36, 26), 8);
        for (x, y) in [(2, 3), (5, 1), (34, 2), (3, 24), (33, 23)] {
            assert_eq!(at(x + 1, y + 1), solo[(y * 36 + x) as usize], "({x},{y})");
        }
    }

    #[test]
    fn caption_classifier_zones() {
        let fb = Framebuffer::new(400, 300);
        let crop = Rect::new(10, 30, 300, 200);
        assert_eq!(classify_caption(&fb, &crop, 15, 20), CaptionHit::Close);
        assert_eq!(classify_caption(&fb, &crop, 35, 20), CaptionHit::Minimize);
        assert_eq!(classify_caption(&fb, &crop, 55, 20), CaptionHit::Zoom);
        assert_eq!(classify_caption(&fb, &crop, 150, 20), CaptionHit::Caption);
        assert_eq!(classify_caption(&fb, &crop, 150, 100), CaptionHit::Client);
    }
}
