//! Which monitor a macOS window opens on (`[compositor] open_on`, after WSM 0.3.0).
//!
//! All coordinates are those of the calling thread's DPI mode: app windows are not DPI aware, so
//! Windows scales them to whichever monitor they are on. Do not mix them with those of the macOS
//! desktop window, which scales itself.

use std::path::{Path, PathBuf};

/// `(left, top, right, bottom)` of a monitor. Left of or above the main one it is negative.
pub type Area = (i32, i32, i32, i32);

/// Where a window of `size` goes to be in the middle of `area`, never above or left of its corner.
pub fn centered(area: Area, size: (i32, i32)) -> (i32, i32) {
    let (left, top, right, bottom) = area;
    (left + ((right - left - size.0) / 2).max(0), top + ((bottom - top - size.1) / 2).max(0))
}

/// The file that remembers where `app`'s window was, for `open_on = "last"`.
fn memory_of(data_dir: &Path, app: &str) -> PathBuf {
    let icon = wsm_integration::shortcuts::app_icon_ico_path(app);
    data_dir.join("window-places").join(icon.file_stem().unwrap_or_default()).with_extension("txt")
}

/// The middle of `app`'s window when it was last closed.
fn recall(data_dir: &Path, app: &str) -> Option<(i32, i32)> {
    let text = std::fs::read_to_string(memory_of(data_dir, app)).ok()?;
    let (x, y) = text.trim().split_once(',')?;
    Some((x.parse().ok()?, y.parse().ok()?))
}

fn remember(data_dir: &Path, app: &str, middle: (i32, i32)) -> std::io::Result<()> {
    let file = memory_of(data_dir, app);
    std::fs::create_dir_all(file.parent().unwrap_or(data_dir))?;
    std::fs::write(file, format!("{},{}", middle.0, middle.1))
}

#[cfg(windows)]
mod win {
    use std::path::Path;

    use windows::Win32::Foundation::{HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, GetWindowRect, IsIconic, SM_CXSCREEN, SM_CYSCREEN,
    };
    use wsm_core::WsmConfig;
    use wsm_core::config::OpenOn;

    use super::Area;

    /// The monitor for a new window of `app`, and its DPI. Without an app, `last` is the pointer's.
    /// A place on a monitor that is gone gives the nearest one that is there.
    pub fn monitor_for(config: &WsmConfig, app: Option<&str>) -> (Area, u32) {
        let pointer = || {
            let mut p = POINT::default();
            unsafe { GetCursorPos(&mut p) }.is_ok().then_some(p)
        };
        let point = match config.compositor.open_on {
            OpenOn::Main => None,
            OpenOn::Pointer => pointer(),
            OpenOn::Last => app
                .and_then(|a| super::recall(&config.data_dir(), a))
                .map(|(x, y)| POINT { x, y })
                .or_else(pointer),
        };
        monitor_at(point)
    }

    /// The monitor at or nearest to `point`, or the main one.
    pub(super) fn monitor_at(point: Option<POINT>) -> (Area, u32) {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut dpi, mut dpi_y) = (96, 96);
        unsafe {
            let monitor = match point {
                Some(p) => MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST),
                None => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
            };
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
            if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                let r = mi.rcMonitor;
                return ((r.left, r.top, r.right, r.bottom), dpi);
            }
            ((0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)), dpi)
        }
    }

    /// Remember where `app`'s window is, before it closes.
    pub fn remember_window(hwnd: HWND, data_dir: &Path, app: &str) {
        let mut r = RECT::default();
        unsafe {
            // A minimized window is far outside every monitor.
            if IsIconic(hwnd).as_bool() || GetWindowRect(hwnd, &mut r).is_err() {
                return;
            }
        }
        let middle = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        // Best effort: without it, the app opens on the monitor with the pointer.
        let _ = super::remember(data_dir, app, middle);
    }
}
#[cfg(windows)]
pub use win::{monitor_for, remember_window};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_opens_in_the_middle_of_its_monitor() {
        assert_eq!(centered((0, 0, 2560, 1440), (1000, 800)), (780, 320));
        // A monitor to the left of the main one, and one above it.
        assert_eq!(centered((-1920, 0, 0, 1080), (1000, 800)), (-1460, 140));
        assert_eq!(centered((0, -1080, 1920, 0), (1000, 800)), (460, -940));
        // Larger than the monitor: its title bar stays within reach.
        assert_eq!(centered((-1280, 0, 0, 720), (1920, 1080)), (-1280, 0));
    }

    #[test]
    fn remembers_each_app_by_itself() {
        let dir = std::env::temp_dir().join(format!("wsm-places-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(recall(&dir, "Safari"), None);
        remember(&dir, "Safari", (-960, 540)).unwrap();
        remember(&dir, "/Applications/Ünï: Code.app", (10, 20)).unwrap();
        assert_eq!(recall(&dir, "Safari"), Some((-960, 540)));
        assert_eq!(recall(&dir, "/Applications/Ünï: Code.app"), Some((10, 20)));
        std::fs::write(memory_of(&dir, "Safari"), "not a place").unwrap();
        assert_eq!(recall(&dir, "Safari"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// On the monitors of this PC, however many there are.
    #[cfg(windows)]
    #[test]
    fn finds_every_connected_monitor() {
        use windows::Win32::Foundation::{LPARAM, POINT, RECT};
        use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
        unsafe extern "system" fn add(_: HMONITOR, _: HDC, r: *mut RECT, out: LPARAM) -> windows::core::BOOL {
            unsafe { (*(out.0 as *mut Vec<RECT>)).push(*r) };
            true.into()
        }
        let mut all: Vec<RECT> = Vec::new();
        let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut all as isize)) };
        for r in &all {
            let area = (r.left, r.top, r.right, r.bottom);
            let inside = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
            assert_eq!(win::monitor_at(Some(inside)).0, area);
        }
        if !all.is_empty() {
            // A place on a monitor that was unplugged.
            let (gone, _) = win::monitor_at(Some(POINT { x: 90_000, y: 500 }));
            assert!(all.iter().any(|r| (r.left, r.top, r.right, r.bottom) == gone));
            assert_eq!(win::monitor_at(None).0.0, 0);
        }
    }
}
