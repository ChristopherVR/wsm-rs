//! The framebuffer and the window list arrive independently. Keep one proposed
//! crop until a poll started after capture confirms that it was unobstructed.
use std::time::Instant;

#[derive(Default)]
pub struct Candidate<T> {
    pub pixels: T,
    captured: Option<Instant>,
}

impl<T> Candidate<T> {
    pub fn begin(&mut self) -> bool {
        if self.captured.is_some() {
            return false;
        }
        self.captured = Some(Instant::now());
        true
    }

    pub fn confirm(&mut self, poll_started: Instant, unchanged: bool, clean: &mut T) -> bool {
        if !unchanged {
            self.captured = None;
        }
        if self.captured.is_some_and(|t| t <= poll_started) {
            std::mem::swap(clean, &mut self.pixels);
            self.captured = None;
            return true;
        }
        false
    }

    pub fn cancel(&mut self) {
        self.captured = None;
    }
}

#[cfg(any(windows, test))]
pub fn fit_window(
    origin: (i32, i32),
    client: (i32, i32),
    frame: (i32, i32),
    work: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let (left, top, right, bottom) = work;
    let w = (client.0 + frame.0).min((right - left).max(1));
    let h = (client.1 + frame.1).min((bottom - top).max(1));
    (
        origin.0.clamp(left, (right - w).max(left)),
        origin.1.clamp(top, (bottom - h).max(top)),
        w,
        h,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_later_unchanged_poll_promotes_pixels() {
        let mut candidate = Candidate::default();
        let mut clean = 1;
        let earlier = Instant::now() - std::time::Duration::from_secs(1);
        assert!(candidate.begin());
        candidate.pixels = 2;
        assert!(!candidate.confirm(earlier, true, &mut clean));
        assert!(!candidate.begin());
        assert!(!candidate.confirm(Instant::now(), false, &mut clean));
        assert!(!candidate.confirm(Instant::now(), true, &mut clean));
        assert_eq!(clean, 1);
        assert!(candidate.begin());
        candidate.pixels = 3;
        assert!(candidate.confirm(Instant::now(), true, &mut clean));
        assert_eq!(clean, 3);
        assert_eq!(candidate.pixels, 1);
    }

    #[test]
    fn fits_zoom_taskbar_and_negative_monitor_origin() {
        assert_eq!(
            fit_window((37, 0), (1920, 1049), (0, 0), (0, 0, 1920, 1032)),
            (0, 0, 1920, 1032)
        );
        assert_eq!(
            fit_window((-30, 80), (800, 600), (16, 40), (-1920, 40, 0, 1080)),
            (-816, 80, 816, 640)
        );
        assert_eq!(
            fit_window((20, 50), (700, 600), (0, 0), (0, 40, 1200, 850)),
            (20, 50, 700, 600)
        );
    }
}
