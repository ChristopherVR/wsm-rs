//! A helper's control bar on the host desktop.
//!
//! While a Mac app's helper uses this PC (`[interop] share_desktop_with`), the hidden macOS screen
//! shows the host desktop and the helper's floating bar above it. The bar gets its own small
//! window at the same place on the real desktop, so its see-through edges line up.
//!
//! macOS reports only the panel around a bar, which is mostly transparent, and helpers keep their
//! panels out of screen captures. The visible part is found here instead: it is where the macOS
//! picture differs from the host desktop behind it.

use crate::agent_client::GuestWindowInfo;
use crate::rfb::Rect;

/// Size of the squares that are compared, in macOS points.
const TILE: u32 = 4;
/// Squares this far apart belong to the same bar.
const JOIN: usize = 2;
/// Smaller differences are the mouse pointer or a stray icon.
const MIN: (u32, u32) = (40, 16);
/// Mean difference of a colour channel. Lower ones are shadows and colour rounding.
const THRESHOLD: u32 = 14;
/// macOS shows the host desktop a moment late, so a change behind the panel differs briefly.
const STEADY: u8 = 3;

/// The helper's floating panels, clipped to a macOS screen of `screen` points. A panel over the
/// whole screen (a highlight layer) is not a bar.
pub fn panels(windows: &[GuestWindowInfo], helper: &str, screen: (u32, u32)) -> Vec<Rect> {
    let (sw, sh) = (screen.0 as i32, screen.1 as i32);
    windows
        .iter()
        .filter(|w| w.layer >= 20 && w.owner == helper)
        .filter(|w| u64::from(w.w) * u64::from(w.h) < u64::from(screen.0) * u64::from(screen.1) / 2)
        .filter_map(|w| {
            let (x0, y0) = (w.x.clamp(0, sw), w.y.clamp(0, sh));
            let (x1, y1) = ((w.x + w.w as i32).clamp(0, sw), (w.y + w.h as i32).clamp(0, sh));
            (x1 > x0 && y1 > y0).then(|| Rect::new(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
        })
        .collect()
}

/// How Screen Sharing fits the host display into the macOS screen: whole, and centred.
#[derive(Clone, Copy, Debug)]
pub struct Fit {
    scale: f64,
    ox: f64,
    oy: f64,
}

impl Fit {
    pub fn new(guest: (u32, u32), host: (u32, u32)) -> Self {
        let (gw, gh, hw, hh) = (f64::from(guest.0), f64::from(guest.1), f64::from(host.0.max(1)), f64::from(host.1.max(1)));
        let shown = (gw / hw).min(gh / hh).max(f64::MIN_POSITIVE);
        Self { scale: 1.0 / shown, ox: (gw - hw * shown) / 2.0, oy: (gh - hh * shown) / 2.0 }
    }

    /// Left, top, right and bottom on the host of a rectangle on the macOS screen.
    pub fn to_host(self, r: Rect) -> (i32, i32, i32, i32) {
        let x = |v: u32| ((f64::from(v) - self.ox) * self.scale).round() as i32;
        let y = |v: u32| ((f64::from(v) - self.oy) * self.scale).round() as i32;
        (x(r.x), y(r.y), x(r.x + r.w), y(r.y + r.h))
    }
}

/// BGRA pixels of one part of a screen.
pub struct Picture<'a> {
    pub px: &'a [u8],
    pub w: usize,
}

impl Picture<'_> {
    fn mean(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> Option<[u32; 3]> {
        let mut sum = [0u32; 3];
        for y in y0..y1 {
            for px in self.px.get((y * self.w + x0) * 4..(y * self.w + x1) * 4)?.chunks_exact(4) {
                for c in 0..3 {
                    sum[c] += u32::from(px[c]);
                }
            }
        }
        let n = ((x1 - x0) * (y1 - y0)) as u32;
        (n > 0).then(|| sum.map(|s| s / n))
    }
}

/// Finds the bars in the helper's panels over several comparisons.
#[derive(Default)]
pub struct Finder {
    panels: Vec<Rect>,
    streak: Vec<u8>,
}

impl Finder {
    /// The smallest rectangle around the panels.
    pub fn area(panels: &[Rect]) -> Option<Rect> {
        panels.iter().copied().reduce(|a, b| a.union(&b))
    }

    /// `guest` is the panels' area at `density` pixels a point. `host` is the host display's
    /// `part` (left, top, right, bottom), which `fit` maps that area to.
    pub fn observe(
        &mut self,
        panels: &[Rect],
        density: u32,
        guest: &Picture,
        fit: Fit,
        part: (i32, i32, i32, i32),
        host: &Picture,
    ) -> Vec<Rect> {
        let Some(area) = Self::area(panels) else {
            *self = Self::default();
            return Vec::new();
        };
        let (cols, rows) = (area.w.div_ceil(TILE) as usize, area.h.div_ceil(TILE) as usize);
        let fresh = self.panels != panels || self.streak.len() != cols * rows;
        if fresh {
            self.panels = panels.to_vec();
            self.streak = vec![0; cols * rows];
        }
        for row in 0..rows {
            for col in 0..cols {
                let tile = tile_rect(area, col, row);
                let differs = panels.iter().any(|p| overlap(*p, tile)) && {
                    let d = density as usize;
                    let (x, y) = ((tile.x - area.x) as usize * d, (tile.y - area.y) as usize * d);
                    let mine = guest.mean(x, y, x + tile.w as usize * d, y + tile.h as usize * d);
                    let (l, t, r, b) = fit.to_host(tile);
                    // The black bands beside a display of another shape are not a bar.
                    let inside = l >= part.0 && t >= part.1 && r <= part.2 && b <= part.3;
                    let behind = inside
                        .then(|| host.mean((l - part.0) as usize, (t - part.1) as usize, (r - part.0) as usize, (b - part.1) as usize))
                        .flatten();
                    matches!((mine, behind), (Some(a), Some(b)) if (0..3).any(|c| a[c].abs_diff(b[c]) > THRESHOLD))
                };
                let s = &mut self.streak[row * cols + col];
                *s = match (differs, fresh) {
                    (true, true) => STEADY,
                    (true, false) => (*s + 1).min(STEADY),
                    (false, _) if *s == STEADY => STEADY - 1,
                    (false, _) => 0,
                };
            }
        }
        // One comparison without a difference keeps a square that was steady before.
        let on: Vec<bool> = self.streak.iter().map(|s| *s >= STEADY - 1).collect();
        groups(&on, cols, rows)
            .into_iter()
            .map(|(c0, r0, c1, r1)| tile_rect(area, c0, r0).union(&tile_rect(area, c1, r1)))
            .filter(|r| r.w >= MIN.0 && r.h >= MIN.1)
            .collect()
    }
}

fn tile_rect(area: Rect, col: usize, row: usize) -> Rect {
    let (x, y) = (col as u32 * TILE, row as u32 * TILE);
    Rect::new(area.x + x, area.y + y, TILE.min(area.w - x), TILE.min(area.h - y))
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// First and last column and row of each group of marked squares. A bar is a filled shape, so
/// what lies inside a group belongs to it, even where it has the colour of the desktop.
fn groups(on: &[bool], cols: usize, rows: usize) -> Vec<(usize, usize, usize, usize)> {
    let mut seen = vec![false; on.len()];
    let mut found: Vec<(usize, usize, usize, usize)> = Vec::new();
    for start in 0..on.len() {
        if !on[start] || std::mem::replace(&mut seen[start], true) {
            continue;
        }
        let mut b = (start % cols, start / cols, start % cols, start / cols);
        let mut todo = vec![start];
        while let Some(i) = todo.pop() {
            let (c, r) = (i % cols, i / cols);
            b = (b.0.min(c), b.1.min(r), b.2.max(c), b.3.max(r));
            for nr in r.saturating_sub(JOIN)..(r + JOIN + 1).min(rows) {
                for nc in c.saturating_sub(JOIN)..(c + JOIN + 1).min(cols) {
                    let n = nr * cols + nc;
                    if on[n] && !std::mem::replace(&mut seen[n], true) {
                        todo.push(n);
                    }
                }
            }
        }
        found.push(b);
    }
    // A label inside a bar's outline can be a group of its own.
    let inside = |a: &(usize, usize, usize, usize), b: &(usize, usize, usize, usize)| {
        a != b && a.0 >= b.0 && a.1 >= b.1 && a.2 <= b.2 && a.3 <= b.3
    };
    let all = found.clone();
    found.retain(|a| !all.iter().any(|b| inside(a, b)));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(owner: &str, layer: i32, x: i32, y: i32, w: u32, h: u32) -> GuestWindowInfo {
        GuestWindowInfo { id: 1, owner: owner.into(), title: String::new(), x, y, w, h, layer }
    }

    #[test]
    fn takes_the_helpers_floating_panels() {
        // As listed by macOS 26.7.5 while Skydive runs.
        let all = [
            window("Skydive", 104, -115, 2, 509, 116),
            window("Skydive", 102, 0, 0, 1920, 1080),
            window("Skydive", 0, 660, 210, 600, 600),
            window("Window Server", 24, 0, 0, 1920, 30),
            window("Screen Sharing", 0, 0, 0, 1920, 1080),
        ];
        assert_eq!(panels(&all, "Skydive", (1920, 1080)), [Rect::new(0, 2, 394, 116)]);
        assert!(panels(&all, "Other", (1920, 1080)).is_empty());
    }

    #[test]
    fn maps_macos_points_to_the_host_display() {
        let r = Rect::new(930, 78, 265, 87);
        assert_eq!(Fit::new((1920, 1080), (3840, 2160)).to_host(r), (1860, 156, 2390, 330));
        assert_eq!(Fit::new((1920, 1080), (1920, 1080)).to_host(r), (930, 78, 1195, 165));
        // A 21:9 display leaves 138 empty points above and below.
        let wide = Fit::new((1920, 1080), (3440, 1440));
        assert_eq!(wide.to_host(Rect::new(0, 138, 1920, 804)), (0, 0, 3440, 1440));
    }

    /// A desktop with stripes, and the same one as macOS shows it at 2x with a pill on top.
    fn scene(pill: Option<Rect>, shift: usize) -> (Vec<u8>, Vec<u8>) {
        let (w, h) = (400usize, 240usize);
        let desktop = |x: usize, y: usize| if (x / 24 + y / 24) % 2 == 0 { [90, 60, 30, 255] } else { [220, 225, 230, 255] };
        let (mut guest, mut host) = (Vec::new(), Vec::new());
        for y in 0..h {
            for x in 0..w {
                host.extend(desktop(x + shift, y));
                let on = pill.is_some_and(|p| overlap(p, Rect::new(x as u32 / 2, y as u32 / 2, 1, 1)));
                // Its middle has the colour of the lighter stripes.
                let edge = pill.is_some_and(|p| (y as u32 / 2) < p.y + 3 || (y as u32 / 2) >= p.y + p.h - 3 || (x as u32 / 2) < p.x + 4 || (x as u32 / 2) >= p.x + p.w - 4);
                guest.extend(if !on { desktop(x, y) } else if edge { [250, 120, 20, 255] } else { [220, 225, 230, 255] });
            }
        }
        (guest, host)
    }

    fn look(finder: &mut Finder, pill: Option<Rect>, shift: usize) -> Vec<Rect> {
        let (guest, host) = scene(pill, shift);
        let panel = [Rect::new(0, 0, 200, 120)];
        let fit = Fit::new((200, 120), (400, 240));
        finder.observe(&panel, 2, &Picture { px: &guest, w: 400 }, fit, (0, 0, 400, 240), &Picture { px: &host, w: 400 })
    }

    #[test]
    fn finds_the_bar_and_not_the_transparent_panel() {
        let mut finder = Finder::default();
        let pill = Rect::new(20, 40, 160, 24);
        assert_eq!(look(&mut finder, Some(pill), 0), [pill]);
        // A window that moved behind it is a frame late in macOS: the bar stays as it was.
        look(&mut finder, Some(pill), 24);
        assert_eq!(look(&mut finder, Some(pill), 0), [pill]);
        // Hidden: gone after a few looks.
        look(&mut finder, None, 0);
        assert!(look(&mut finder, None, 0).is_empty());
        assert!(look(&mut Finder::default(), None, 0).is_empty());
    }

    #[test]
    fn leaves_the_pointer_out() {
        assert!(look(&mut Finder::default(), Some(Rect::new(60, 60, 12, 16)), 0).is_empty());
    }
}
