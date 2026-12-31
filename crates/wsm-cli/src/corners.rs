//! The corners of macOS windows, as the viewers cut them.
//!
//! The continuous corner curve and its radii for macOS 26 are adapted from WSM (mxhm11cr,
//! <https://github.com/mxhm11cr/WSM>, `src/wsm-runtime/include/wsm/window_pixels.hpp` and
//! `src/wsm-runtime/src/window_streamer.cpp`, #288). Copyright 2026 mxhm11cr and WSM
//! contributors, Apache-2.0. Modified by Orchard contributors (rewritten in Rust).

use std::cell::RefCell;
use std::rc::Rc;

/// What is being cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Surface {
    Window,
    /// A dialog of an app, shown as its own surface.
    Dialog,
    Menu,
    Other,
}

impl Surface {
    /// A popup by its macOS window layer: 101 is the popup menu level.
    pub fn popup(layer: i32, menubar_child: bool) -> Self {
        match layer {
            _ if menubar_child => Self::Menu,
            0 => Self::Dialog,
            101 => Self::Menu,
            _ => Self::Other,
        }
    }
}

/// A corner: its radius, and whether it follows macOS's continuous curve or a circle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Corner {
    pub radius: f64,
    pub continuous: bool,
}

/// How far a continuous corner reaches along an edge, in radii.
const EXTENT: f64 = 1.52866483;

impl From<u32> for Corner {
    fn from(radius: u32) -> Self {
        Self { radius: f64::from(radius), continuous: false }
    }
}

impl Corner {
    pub const SQUARE: Self = Self { radius: 0.0, continuous: false };

    /// The corner in pixels on a guest running macOS `major`, with `density` pixels per point.
    /// Before macOS 26, or with an unknown version, the radius is not scaled unless
    /// `scale_old` (the Windows viewer always scaled it).
    pub fn of(major: Option<u32>, surface: Surface, density: u32, scale_old: bool) -> Self {
        let density = f64::from(density.max(1));
        if major.is_some_and(|m| m >= 26) {
            let points = match surface {
                Surface::Window | Surface::Dialog => 28.0,
                Surface::Menu => 16.0,
                Surface::Other => 10.0,
            };
            return Self { radius: points * density, continuous: true };
        }
        let points = if surface == Surface::Window { 12.0 } else { 8.0 };
        Self { radius: if scale_old { points * density } else { points }, continuous: false }
    }

    /// [`Self::mask`], kept for the last few shapes this thread drew: a frame asks for the same
    /// ones again for each part that changed.
    pub fn kept_mask(self, width: usize, height: usize) -> Rc<(usize, Vec<f64>)> {
        thread_local! {
            static KEPT: RefCell<Vec<(Corner, usize, usize, Rc<(usize, Vec<f64>)>)>> = const { RefCell::new(Vec::new()) };
        }
        KEPT.with_borrow_mut(|kept| {
            if let Some((.., mask)) = kept.iter().find(|(c, w, h, _)| (*c, *w, *h) == (self, width, height)) {
                return Rc::clone(mask);
            }
            let mask = Rc::new(self.mask(width, height));
            if kept.len() >= 8 {
                kept.remove(0);
            }
            kept.push((self, width, height, Rc::clone(&mask)));
            mask
        })
    }

    /// The coverage of each pixel in the top-left `n` x `n` square of a `width` x `height`
    /// shape, row by row. The other corners mirror it.
    pub fn mask(self, width: usize, height: usize) -> (usize, Vec<f64>) {
        let half = width.min(height) / 2;
        let reach = if self.continuous { EXTENT } else { 1.0 };
        let radius = self.radius.clamp(0.0, (width.min(height) as f64) / 2.0 / reach);
        if radius < 1.0 {
            return (0, Vec::new());
        }
        let n = ((radius * reach).ceil() as usize).min(half);
        let mut mask = Vec::with_capacity(n * n);
        if self.continuous {
            // The curve's height over four positions in each pixel column.
            let bound: Vec<f64> =
                (0..n * 4).map(|i| radius * curve((i as f64 + 0.5) / 4.0 / radius)).collect();
            for y in 0..n {
                for x in 0..n {
                    // Symmetric about the diagonal: measure across the shallow side.
                    let (along, across) = (x.max(y), x.min(y));
                    let sum: f64 = bound[along * 4..along * 4 + 4]
                        .iter()
                        .map(|b| (across as f64 + 1.0 - b).clamp(0.0, 1.0))
                        .sum();
                    mask.push(sum / 4.0);
                }
            }
        } else {
            for y in 0..n {
                for x in 0..n {
                    let dx = radius - x as f64 - 0.5;
                    let dy = radius - y as f64 - 0.5;
                    mask.push((radius + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0));
                }
            }
        }
        (n, mask)
    }
}

/// Apple's continuous corner (`CALayerCornerCurveContinuous`) for radius 1: the distance from
/// one edge at distance `u` along the other.
fn curve(u: f64) -> f64 {
    // Three cubic Bezier segments, from (EXTENT, 0) to (0, EXTENT).
    const SEGMENTS: [[(f64, f64); 4]; 3] = [
        [(EXTENT, 0.0), (1.08849323, 0.0), (0.86840689, 0.0), (0.63149399, 0.07491100)],
        [(0.63149399, 0.07491100), (0.37282392, 0.16906013), (0.16906013, 0.37282392), (0.07491100, 0.63149399)],
        [(0.07491100, 0.63149399), (0.0, 0.86840689), (0.0, 1.08849323), (0.0, EXTENT)],
    ];
    let at = |p: [f64; 4], t: f64| {
        let s = 1.0 - t;
        s * s * s * p[0] + 3.0 * s * s * t * p[1] + 3.0 * s * t * t * p[2] + t * t * t * p[3]
    };
    if u <= 0.0 {
        return EXTENT;
    }
    // The curve is symmetric, so x at height u is also the height at x = u.
    for s in SEGMENTS {
        if u <= s[3].1 {
            let (mut lo, mut hi) = (0.0, 1.0);
            for _ in 0..18 {
                let mid = 0.5 * (lo + hi);
                if at(s.map(|p| p.1), mid) < u { lo = mid } else { hi = mid }
            }
            return at(s.map(|p| p.0), 0.5 * (lo + hi));
        }
    }
    0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_26_gets_larger_continuous_corners() {
        let corner = |major, surface| Corner::of(major, surface, 2, true);
        for (surface, radius) in [(Surface::Window, 56.0), (Surface::Dialog, 56.0), (Surface::Menu, 32.0), (Surface::Other, 20.0)] {
            assert_eq!(corner(Some(26), surface), Corner { radius, continuous: true });
            assert_eq!(corner(Some(27), surface), Corner { radius, continuous: true });
        }
        for major in [None, Some(14), Some(15)] {
            assert_eq!(corner(major, Surface::Window), Corner::from(24));
            assert_eq!(corner(major, Surface::Menu), Corner::from(16));
            assert_eq!(Corner::of(major, Surface::Window, 2, false), Corner::from(12));
        }
    }

    #[test]
    fn popups_are_told_apart_by_layer() {
        assert_eq!(Surface::popup(101, false), Surface::Menu);
        assert_eq!(Surface::popup(25, true), Surface::Menu);
        assert_eq!(Surface::popup(0, false), Surface::Dialog);
        assert_eq!(Surface::popup(25, false), Surface::Other);
    }

    #[test]
    fn continuous_mask_is_symmetric_and_fits_the_window() {
        let corner = Corner { radius: 28.0, continuous: true };
        let (n, mask) = corner.mask(800, 600);
        assert_eq!(n, 43);
        assert_eq!(mask[0], 0.0);
        assert_eq!(mask[n * n - 1], 1.0);
        for y in 0..n {
            for x in 0..n {
                assert_eq!(mask[y * n + x], mask[x * n + y]);
                assert!(x == 0 || mask[y * n + x] >= mask[y * n + x - 1] - 1e-9, "({x}, {y})");
            }
        }
        // The curve leaves the edge later than a circle of the same radius.
        assert!(mask[35] < 1.0 && Corner::from(28).mask(800, 600).0 == 28);
        // A window smaller than the curve gets a smaller one.
        assert!(corner.mask(40, 40).0 <= 20);
        for size in (100..1200).step_by(100).chain([800]) {
            assert_eq!(*corner.kept_mask(size, 600), corner.mask(size, 600));
        }
        assert_eq!(corner.mask(1, 1), (0, Vec::new()));
        assert_eq!(Corner::SQUARE.mask(800, 600), (0, Vec::new()));
    }
}
