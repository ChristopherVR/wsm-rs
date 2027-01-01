//! Native Win32 RFB 3.8 (VNC) framebuffer & seamless per-app window viewer.
//! Implements proven zero-TCC rootless windowing patterns inspired by `mxhm11cr/WSM`:
//! - D3D11 + DXGI Flip-Sequential + DirectComposition GPU presentation (`Present1` dirty rects,
//!   `WS_EX_NOREDIRECTIONBITMAP`, geometric premultiplied-alpha rounded corners, automatic GDI fallback)
//! - Floating hover macOS menu bar strip above the active app window + non-activating topmost
//!   dropdown & context menu popups (`layer >= 20`)
//! - Pixel-classifier HTCAPTION + Win32 DragDetect native moves (zero macOS internal drag-away)
//! - Dynamic traffic-light RGB centroid detection (HTCLOSE / HTMINBUTTON / HTMAXBUTTON)
//! - WM_SIZING live HID edge-dragging inside macOS + 1:1 non-stretching anchor_right layout
//! - Per-window occlusion masking (clean pixel cache + higher-z cover rects)
//! - Input hardening (held key/button flush on WM_KILLFOCUS, auto-repeat & AltGr filters)
//! - Two-way drag & drop (Windows Explorer -> macOS via WM_DROPFILES, macOS -> Windows via CF_HDROP)

#[derive(Clone, Copy, Debug)]
pub struct BoundWindow {
    pub id: u32,
    pub handoff: bool,
}

// Only `vnc_addr` is read by the non-Windows fallback viewer.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone)]
pub struct ViewerOptions {
    pub vnc_addr: String,
    pub agent_addr: Option<String>,
    pub title: String,
    pub windows_frame: bool,
    /// When set, runs in Seamless App-Only Mode for this macOS app (no wallpaper, no Dock).
    pub seamless_app: Option<String>,
    pub seamless_url: Option<String>,
    /// When set, binds strictly to this specific macOS CGWindowID (used for popped-out child windows
    /// such as Safari Web Inspector, Settings, or secondary windows).
    pub window_id: Option<u32>,
    pub handoff: bool,
}

pub fn run_native_vnc_viewer(
    addr: &str,
    agent_addr: &str,
    title: &str,
    windows_frame: bool,
) -> anyhow::Result<()> {
    run_viewer_with_options(ViewerOptions {
        vnc_addr: addr.to_string(),
        // The instance's own agent port (it may have moved off 47901, or belong to a second
        // instance).
        agent_addr: Some(agent_addr.to_string()),
        title: title.to_string(),
        windows_frame,
        seamless_app: None,
        seamless_url: None,
        window_id: None,
        handoff: false,
    })
}

pub fn run_seamless_app_viewer(
    vnc_addr: &str,
    agent_addr: &str,
    app_name: &str,
    url: Option<&str>,
    windows_frame: bool,
    window: Option<BoundWindow>,
) -> anyhow::Result<()> {
    run_viewer_with_options(ViewerOptions {
        vnc_addr: vnc_addr.to_string(),
        agent_addr: Some(agent_addr.to_string()),
        title: format!("{app_name} (macOS)"),
        windows_frame,
        seamless_app: Some(app_name.to_string()),
        seamless_url: url.map(|s| s.to_string()),
        window_id: window.map(|w| w.id),
        handoff: window.is_some_and(|w| w.handoff),
    })
}

#[cfg(any(windows, test))]
use crate::rfb::Rect as CropRect;

#[cfg(any(windows, test))]
fn affects_view(crop: Option<CropRect>, damage: CropRect) -> bool {
    !damage.is_empty() && crop.is_none_or(|c| c.intersect(&damage).is_some())
}

/// The points that a changed area of pixels touches.
#[cfg(any(windows, test))]
fn to_points(r: CropRect, density: u32) -> CropRect {
    let (x, y) = (r.x / density, r.y / density);
    if r.is_empty() {
        return CropRect::new(x, y, 0, 0);
    }
    CropRect::new(x, y, (r.x + r.w).div_ceil(density) - x, (r.y + r.h).div_ceil(density) - y)
}

/// Copy the top-left `width` x `rows` points of a picture with `density` pixels per point.
#[cfg(any(windows, test))]
fn snapshot_points(px: &[u8], px_w: usize, density: usize, width: usize, rows: usize, out: &mut Vec<u8>) {
    out.resize(width * rows * 4, 0);
    for (i, p) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let off = (i / width * density * px_w + i % width * density) * 4;
        p.copy_from_slice(&px[off..off + 4]);
    }
}

#[cfg(any(windows, test))]
fn repaint_overlay(last: Option<CropRect>, source: CropRect, damage: CropRect) -> bool {
    last != Some(source) || affects_view(Some(source), damage)
}

#[cfg(any(windows, test))]
const CAPTION_HEIGHT: usize = 56;
#[cfg(any(windows, test))]
const CAPTION_RADIUS_Y: i32 = 5;

// hit_caption examines the upper band and compares each sampled pixel with its
// neighbour one row down. The rest of a large window is never hit-tested by colour.
#[cfg(any(windows, test))]
fn caption_snapshot_rows(height: usize) -> usize {
    height.min(CAPTION_HEIGHT + CAPTION_RADIUS_Y as usize + 1)
}

#[cfg(any(windows, target_os = "linux"))]
/// This process's macOS window is out of sight behind the full-screen host desktop: keep the last
/// picture and send no input.
#[cfg(windows)]
static PARKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(windows)]
static INPUT_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The window is minimized, so nobody waits for a new picture.
#[cfg(windows)]
static MINIMIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
fn input_blocked() -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    PARKED.load(SeqCst) || HELD.load(SeqCst) || INPUT_OFF.load(SeqCst)
}

/// The host desktop is opening, sliding in or in front: this app's part of the macOS screen shows
/// Windows instead. Show the app's last clear picture, never that one.
#[cfg(windows)]
static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(windows)]
static HELD_DRAWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// While the host desktop is shared: whether window `mine` is off screen or below it, in any size.
#[cfg(any(windows, test))]
fn host_desktop_covers(windows: &[crate::agent_client::GuestWindowInfo], mine: Option<u32>) -> bool {
    let above = windows.iter().take_while(|w| Some(w.id) != mine);
    match mine {
        Some(id) if windows.iter().any(|w| w.id == id) => {
            above.into_iter().any(|w| w.layer == 0 && w.owner == "Screen Sharing")
        }
        _ => true,
    }
}

/// macOS shows the full-screen host desktop (`wsm host-desktop`), which has its own Space, so
/// normal app windows are not on screen.
#[cfg(any(windows, test))]
pub(crate) fn host_desktop_in_front(windows: &[crate::agent_client::GuestWindowInfo], helper: Option<&str>) -> bool {
    windows
        .iter()
        // The helper that uses the desktop can have a window of its own on it.
        .find(|w| w.layer == 0 && Some(w.owner.as_str()) != helper)
        .is_some_and(|w| w.owner == "Screen Sharing" && w.x == 0 && w.y == 0 && w.w >= 1024 && w.h >= 600)
}

/// A notification area icon, with a message when it appears, while a Mac app's helper can
/// use this PC: `(helper, app)`, or None to remove it.
#[cfg(windows)]
fn sharing_notice(hwnd: isize, on: Option<(&str, &str)>) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        HICON, ICON_SMALL, IDI_APPLICATION, LoadIconW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETICON,
    };
    fn fill(buf: &mut [u16], text: &str) {
        let room = buf.len() - 1;
        for (slot, c) in buf[..room].iter_mut().zip(text.encode_utf16()) {
            *slot = c;
        }
    }
    let hwnd = HWND(hwnd as *mut _);
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    unsafe {
        let Some((helper, app)) = on else {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            return;
        };
        let mut icon = 0usize;
        SendMessageTimeoutW(hwnd, WM_GETICON, WPARAM(ICON_SMALL as usize), LPARAM(0), SMTO_ABORTIFHUNG, 500, Some(&mut icon));
        data.hIcon = if icon != 0 { HICON(icon as *mut _) } else { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() };
        data.uFlags = NIF_ICON | NIF_TIP | NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        fill(&mut data.szTip, &tr!("{} can see and control this PC", helper));
        fill(&mut data.szInfoTitle, &tr!("{} can see and control this PC", helper));
        fill(&mut data.szInfo, &tr!("Orchard shares your main display while {} runs. Close {} or {} to stop.", helper, helper, app));
        let _ = Shell_NotifyIconW(NIM_ADD, &data);
    }
}

/// While `wsm host-desktop` shares this PC's desktop, keep this process's windows out of the
/// captured picture, so macOS does not see itself. They stay visible on the real screen.
#[cfg(windows)]
fn hide_from_host_desktop(port: u16, desktop_view: Option<crate::agent_client::AgentClient>) {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn apply(hwnd: HWND, hide: LPARAM) -> BOOL {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == std::process::id() {
                let _ = SetWindowDisplayAffinity(hwnd, if hide.0 != 0 { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
            }
        }
        true.into()
    }

    std::thread::spawn(move || {
        let mut hidden = false;
        loop {
            let shared = wsm_daemon::host_desktop::is_shared(port);
            // Repeated while shared: menus and popups open new windows.
            if shared || hidden {
                let _ = unsafe { EnumWindows(Some(apply), LPARAM(isize::from(shared))) };
                hidden = shared;
            }
            // `wsm view` shows whatever is in front in macOS. While that is the host desktop, its
            // input would move the real pointer, which moves the macOS one, and so on.
            if let Some(agent) = &desktop_view {
                let front = shared && agent.window_stack().is_ok_and(|s| host_desktop_in_front(&s.windows, None));
                INPUT_OFF.store(front, std::sync::atomic::Ordering::SeqCst);
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    });
}

pub(crate) fn viewer_config() -> wsm_core::WsmConfig {
    let path = crate::CONFIG_PATH.get().cloned().unwrap_or_else(wsm_core::default_config_path);
    wsm_core::WsmConfig::load_or_default(&path).unwrap_or_default()
}

/// The CGWindowID is local to this instance. A Terminal child must also
/// bypass the inline shell code path, even when launched from a shortcut.
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn detached_command(
    exe: &std::path::Path,
    config: Option<&std::path::Path>,
    app: &str,
    window: BoundWindow,
    windows_frame: bool,
) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;

        // A shortcut's viewer has released its console. Inheriting those stale
        // handles can fail with ERROR_NOT_SUPPORTED before the child starts.
        cmd.creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
    if let Some(path) = config {
        cmd.arg("--config").arg(path);
    }
    cmd.args(["run", "--gui", "--window-id"]).arg(window.id.to_string());
    if window.handoff {
        cmd.arg("--handoff");
    }
    if windows_frame {
        cmd.arg("--win-frame");
    }
    cmd.arg(app);
    cmd
}

#[cfg(any(windows, target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PopupWin {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub menubar_child: bool,
    pub layer: i32,
}

/// The menu strip is a crop of the guest's global menu bar. A poll that
/// started before the host focus change cannot confirm its current owner.
#[cfg(any(windows, target_os = "linux", test))]
#[derive(Default)]
pub(crate) struct MenuFocus {
    focused_at: Option<std::time::Instant>,
    pub allowed: bool,
}

#[cfg(any(windows, target_os = "linux", test))]
impl MenuFocus {
    pub fn set_focus(&mut self, focused: bool) {
        self.focused_at = focused.then(std::time::Instant::now);
        self.allowed = false;
    }

    pub fn observe(&mut self, poll: std::time::Instant, owns_menu: bool) {
        self.allowed = owns_menu && self.focused_at.is_some_and(|start| poll >= start);
    }
}

/// Core Graphics reports front to back, but the presenters create overlays
/// bottom to top. A submenu can precede its parent in the guest's list.
/// Detached viewers also need their app's menus, including pixels beyond the
/// tracked window. Only the focused viewer presents them. The primary viewer
/// keeps responsibility for identifying and managing attached modal dialogs.
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn app_popups(
    all: &[crate::agent_client::GuestWindowInfo],
    win: &crate::agent_client::GuestWindowInfo,
    detached: bool,
    bar_height: i32,
    menu_active: bool,
) -> Vec<PopupWin> {
    let mut above = false;
    let mut from_bar = menu_active;
    let mut popups = Vec::new();
    for w in all.iter().rev() {
        if w.id == win.id {
            above = true;
            continue;
        }
        if !w.owner.eq_ignore_ascii_case(&win.owner) {
            continue;
        }
        let menubar_child = if w.layer >= 20 && w.w >= 40 && w.h >= 20 {
            from_bar |= w.y <= bar_height + 16;
            from_bar
        } else if !detached && w.layer < 20 && w.w >= 80 && w.h >= 60
            && classify_same_app_child(w, win, above) == ChildWindowRole::OwnedOverlayModal
        {
            false
        } else {
            continue;
        };
        popups.push(PopupWin { id: w.id, x: w.x, y: w.y, w: w.w, h: w.h, menubar_child, layer: w.layer });
    }
    popups
}

#[cfg(any(windows, test))]
impl PopupWin {
    // The guest may report shadow bounds beyond the screen. Display and hit-test
    // exactly the same visible pixels, including when the left or top was clipped.
    fn clip_to_frame(&mut self, width: u32, height: u32) -> bool {
        let right = (i64::from(self.x) + i64::from(self.w)).min(i64::from(width));
        let bottom = (i64::from(self.y) + i64::from(self.h)).min(i64::from(height));
        self.x = self.x.max(0);
        self.y = self.y.max(0);
        self.w = (right - i64::from(self.x)).max(0) as u32;
        self.h = (bottom - i64::from(self.y)).max(0) as u32;
        self.w > 0 && self.h > 0
    }

    /// Project both edges independently so adjacent panels meet at fractional scales.
    fn client_rect(
        self,
        layout: PresentLayout,
        client: (i32, i32),
        crop: (u32, u32, u32, u32),
    ) -> (i32, i32, i32, i32) {
        let (x, y, w, h) = crop;
        let (ox, oy, vw, vh) = match layout {
            PresentLayout::OneToOne { ox, oy } => (ox as f64, oy as f64, w as f64, h as f64),
            PresentLayout::Fit => compute_viewport_rect(client.0, client.1, w, h),
            PresentLayout::Stretch => (0.0, 0.0, client.0 as f64, client.1 as f64),
        };
        let sx = vw / w.max(1) as f64;
        let sy = vh / h.max(1) as f64;
        let left = ox + (self.x as f64 - x as f64) * sx;
        let top = oy + (self.y as f64 - y as f64) * sy;
        let width = (left + self.w as f64 * sx).round() - left.round();
        let height = (top + self.h as f64 * sy).round() - top.round();
        (left.round() as i32, top.round() as i32, width.max(1.0) as i32, height.max(1.0) as i32)
    }
}

#[cfg(target_os = "windows")]
pub fn run_viewer_with_options(opts: ViewerOptions) -> anyhow::Result<()> {
    use std::collections::{HashMap, HashSet};
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use anyhow::{Context, bail};
    use crossbeam_channel::{Sender, unbounded};
    use flate2::{Decompress, FlushDecompress};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, ClientToScreen, CreateBitmap, CreateSolidBrush,
        DIB_RGB_COLORS, DeleteObject, EndPaint, FillRect, GetDC, GetMonitorInfoW, HALFTONE,
        MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, PAINTSTRUCT, ReleaseDC, SRCCOPY,
        ScreenToClient, SetBrushOrgEx, SetDIBitsToDevice, SetStretchBltMode, StretchDIBits,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_UNAWARE, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        DragDetect, GetAsyncKeyState, GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL,
        VK_LBUTTON, VK_RBUTTON, VK_LCONTROL, VK_MENU, VK_SHIFT,
    };
    use windows::Win32::UI::Shell::{
        DragAcceptFiles, DragFinish, DragQueryFileW, HDROP,
        SetCurrentProcessExplicitAppUserModelID,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_DBLCLKS, CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyWindow,
        DispatchMessageW, GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetCursorPos, GetForegroundWindow,
        GetMessageExtraInfo, GetSystemMetrics, GetWindowLongW, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT,
        HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTCLOSE, HTLEFT, HTMAXBUTTON, HTMINBUTTON, HTRIGHT,
        HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_TOPMOST, ICON_BIG, ICON_SMALL, ICONINFO, IDC_ARROW,
        IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IsIconic, IsWindowVisible, IsZoomed,
        KillTimer, LoadCursorW, MA_NOACTIVATE, MINMAXINFO, MSG, PM_NOREMOVE, PM_REMOVE,
        PeekMessageW, RegisterClassW, SC_CLOSE, SC_KEYMENU, SC_SIZE, SM_CXMAXTRACK, SM_CXSCREEN,
        SM_CYMAXTRACK, SM_CYSCREEN, SW_HIDE,
        SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCursor,
        SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, SetWindowLongW, SetWindowPos, ShowWindow, TranslateMessage,
        WDA_EXCLUDEFROMCAPTURE, WINDOW_EX_STYLE,
        WNDCLASSW, WM_ACTIVATE,
        WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DROPFILES, WM_ENTERSIZEMOVE,
        WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYFIRST, WM_KEYLAST,
        WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK,
        WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK,
        WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSEMOVE, WM_PAINT, WM_RBUTTONDBLCLK,
        WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_SIZING, WM_SYSCOMMAND,
        WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPEDWINDOW,
        WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
    };
    use windows::core::HSTRING;

    use crate::agent_client::AgentClient;
    use crate::clip_wait::{CopyWait, HostClip};
    use crate::corners::{Corner, Surface};
    use crate::dcomp::{DCompDevice, DCompSurface, apply_opaque_and_round_corners};
    use crate::input_steps::{SHIFT_L, Scroll, Step, TYPED_REPEAT, Wheel, cancel_drag, typed_char};

    fn primary_down() -> bool {
        use windows::Win32::UI::WindowsAndMessaging::SM_SWAPBUTTON;
        unsafe {
            let key = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
            GetAsyncKeyState(key.0 as i32) < 0
        }
    }

    // Set BEFORE creating any window. macOS draws at 1x, so an app window works in macOS pixels
    // and Windows scales it to each monitor: text gets the size it has in Windows apps, also when
    // the window moves to a monitor with another scale. The full desktop scales itself.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(if opts.seamless_app.is_some() {
            DPI_AWARENESS_CONTEXT_UNAWARE
        } else {
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
        });
    }

    // Request 1 ms Windows multimedia timer resolution for smooth 60 Hz VNC streaming & input pacing
    struct WinmmTimerGuard;
    impl Drop for WinmmTimerGuard {
        fn drop(&mut self) {
            unsafe {
                winmm_time_end_period(1);
            }
        }
    }
    unsafe {
        winmm_time_begin_period(1);
    }
    let _winmm_timer_guard = WinmmTimerGuard;

    let agent = opts.agent_addr.as_deref().map(AgentClient::new);
    let is_seamless = opts.seamless_app.is_some();
    let is_child_viewer = opts.window_id.is_some();

    // In Seamless App-Only Mode, ask orchard-agent to attach to a specific child window_id
    // OR launch/focus the primary app window and get its exact bounds + CGWindowID.
    let mut tracked_win_id: Option<u32> = opts.window_id;
    let mut tracked_owner: Option<String> = None;
    let initial_crop: Option<(i32, i32, u32, u32)> =
        if let (Some(app_name), Some(ag)) = (&opts.seamless_app, &agent) {
            if let Some(wid) = opts.window_id {
                match crate::handoff::attached_window(ag, wid) {
                    Ok(Some(win)) => {
                        tracked_owner = Some(win.owner.clone());
                        Some((win.x.max(0), win.y.max(0), win.w.max(200), win.h.max(120)))
                    }
                    _ => return Ok(()),
                }
            } else {
                let launched = match ag.launch_app(app_name, opts.seamless_url.as_deref()) {
                    // No answer in time: macOS is still opening it.
                    Err(e) if e.downcast_ref::<std::io::Error>().is_some() => Ok(None),
                    other => other,
                };
                match launched {
                    Ok(Some(win)) => {
                        tracked_win_id = Some(win.id);
                        tracked_owner = Some(win.owner.clone());
                        Some((win.x.max(0), win.y.max(0), win.w.max(200), win.h.max(120)))
                    }
                    Ok(None) => {
                        let mut found = None;
                        // Right after macOS has started, a large app needs far longer than usual.
                        let asked = Instant::now();
                        while asked.elapsed() < Duration::from_secs(90) {
                            std::thread::sleep(Duration::from_millis(250));
                            if let Ok(Some(win)) = ag.get_window(app_name) {
                                tracked_win_id = Some(win.id);
                                tracked_owner = Some(win.owner.clone());
                                found = Some((
                                    win.x.max(0),
                                    win.y.max(0),
                                    win.w.max(200),
                                    win.h.max(120),
                                ));
                                break;
                            }
                        }
                        found
                    }
                    Err(e) => {
                        bail!("{}", tr!("Failed to launch '{}': {}", app_name, e));
                    }
                }
            }
        } else {
            None
        };
    if initial_crop.is_none()
        && opts.window_id.is_none()
        && let (Some(app_name), Some(ag)) = (&opts.seamless_app, &agent)
    {
        crate::app_check::no_window(ag, app_name)?;
    }

    // Connect to QEMU loopback RFB/VNC server with TCP_NODELAY
    let mut stream = None;
    for _ in 0..40 {
        if let Ok(s) = TcpStream::connect(&opts.vnc_addr) {
            let _ = s.set_nodelay(true);
            stream = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let mut stream = stream.with_context(|| {
        tr!(
            "could not connect to the QEMU display at {}. Check `wsm status`.",
            opts.vnc_addr
        )
    })?;

    // 1. RFB 3.8 Handshake
    let mut ver = [0u8; 12];
    stream.read_exact(&mut ver)?;
    if !ver.starts_with(b"RFB ") {
        bail!("{}", tr!("{} is not an RFB/VNC server", opts.vnc_addr));
    }
    stream.write_all(b"RFB 003.008\n")?;

    let mut sec_count = [0u8; 1];
    stream.read_exact(&mut sec_count)?;
    if sec_count[0] == 0 {
        let reason = read_rfb_reason(&mut stream);
        bail!("{}", tr!("VNC server rejected connection: {}", reason));
    }
    let mut sec_types = vec![0u8; sec_count[0] as usize];
    stream.read_exact(&mut sec_types)?;
    let sec_type = choose_rfb_security(&sec_types).map_err(|e| anyhow::anyhow!(e))?;
    stream.write_all(&[sec_type])?;
    let mut sec_result = [0u8; 4];
    stream.read_exact(&mut sec_result)?;
    if u32::from_be_bytes(sec_result) != 0 {
        let reason = read_rfb_reason(&mut stream);
        bail!("{}", tr!("VNC security handshake failed: {}", reason));
    }

    // ClientInit (shared = 1)
    stream.write_all(&[1u8])?;

    // ServerInit
    let mut init_hdr = [0u8; 24];
    stream.read_exact(&mut init_hdr)?;
    let init_px_w = (u16::from_be_bytes([init_hdr[0], init_hdr[1]]) as u32).max(640);
    let init_px_h = (u16::from_be_bytes([init_hdr[2], init_hdr[3]]) as u32).max(480);
    // Everything but the picture itself is in macOS points, as macOS reports its windows.
    let density = crate::agent_client::display_density(opts.agent_addr.as_deref(), init_px_w);
    let (init_w, init_h) = (init_px_w / density, init_px_h / density);
    // macOS 26 rounds its windows more.
    let macos = opts.seamless_app.as_ref().and_then(|_| crate::agent_client::guest_macos_major(opts.agent_addr.as_deref()));
    let name_len =
        u32::from_be_bytes([init_hdr[20], init_hdr[21], init_hdr[22], init_hdr[23]]) as usize;
    let mut name_buf = vec![0u8; name_len];
    stream.read_exact(&mut name_buf)?;

    // SetPixelFormat: 32bpp little-endian BGRA
    let set_pf: [u8; 20] = [
        0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
    ];
    stream.write_all(&set_pf)?;

    // SetEncodings: CopyRect (1), Raw (0), DesktopSize (-223)
    let mut set_enc = vec![2u8, 0, 0, 3];
    set_enc.extend_from_slice(&1i32.to_be_bytes());
    set_enc.extend_from_slice(&0i32.to_be_bytes());
    set_enc.extend_from_slice(&(-223i32).to_be_bytes());
    stream.write_all(&set_enc)?;

    #[derive(Clone, Copy)]
    struct CoverRect {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
    }

    struct FrameState {
        // In points. `pixels` holds `density` pixels per point: 2 on a Retina display.
        width: u32,
        height: u32,
        density: u32,
        px_w: u32,
        px_h: u32,
        pixels: Vec<u8>,
        crop: Option<CropRect>,
        // Only the title bar rows needed by hit_caption.
        last_crop_w: u32,
        last_crop_h: u32,
        last_crop_px: Vec<u8>,
        // Last settled unoccluded crop for masking higher-z overlapping windows
        clean_w: u32,
        clean_h: u32,
        clean_px: Vec<u8>,
        pending: crate::window_sync::Candidate<Vec<u8>>,
        cache_allowed: bool,
        order_update: Option<(u32, Vec<u32>)>,
        cover_rects: Vec<CoverRect>,
        stack_changed_at: Instant,
        // Dynamically detected traffic-light centroids (yellow minimize, green zoom)
        traffic_min: Option<(i32, i32)>,
        traffic_zoom: Option<(i32, i32)>,
        // Auto-detected macOS menu bar strip bounds (x0..x1, height h)
        menubar_x0: u32,
        menubar_x1: u32,
        menubar_h: u32,
        menu_focus: MenuFocus,
        // Damage since the last overlay tick, independent of the main app crop.
        overlay_damage: CropRect,
        // Active macOS dropdown/context menu popups (layer >= 20)
        active_popups: Vec<PopupWin>,
        // Floating panels of the helper that uses the host desktop, and the bars seen in them.
        helper_panels: Vec<CropRect>,
        helper_bars: Vec<CropRect>,
        // Live edge-resize state (WSM pattern: real HID edge-drag + anchor_right, zero stretch)
        in_size_move: bool,
        pre_move_size: (i32, i32),
        sizing_edge: i32,
        anchor_right: bool,
        anchor_bottom: bool,
        resize_start_crop: Option<CropRect>,
        resize_start_win: (i32, i32),
        resize_last_ptr: (u16, u16),
        resize_target_win: Option<(i32, i32)>,
        resize_ended_at: Option<Instant>,
        last_nc_hover_at: Instant,
        dirty: bool,
        closed: bool,
    }

    enum InputEv {
        Pointer { mask: u8, x: u16, y: u16 },
        /// The user points at a helper's bar, which stays usable while the host desktop is in front.
        Bar { mask: u8, x: u16, y: u16 },
        Key { down: bool, keysym: u32 },
        DelayMs(u64),
    }

    struct ViewerShared {
        fb: Arc<Mutex<FrameState>>,
        order_property: HSTRING,
        input_tx: Sender<InputEv>,
        held_keys: Mutex<HashSet<u32>>,
        held_buttons: AtomicU8,
        handoff_input: crate::handoff::Activation,
        copy_click: crate::browser::RecentClick,
        last_ptr_xy: Mutex<(u16, u16)>,
        // Visible guest source rectangle and menu-bar flag for each overlay HWND.
        overlay_origins: Mutex<HashMap<isize, (CropRect, bool)>>,
        menubar_click_at: Mutex<Option<Instant>>,
        is_seamless: bool,
        /// Major macOS version of the guest, if the agent told it.
        macos: Option<u32>,
        borderless: bool,
        use_dcomp: bool,
        /// Guest framebuffer (width, height) packed with `pack_dims`, readable without
        /// taking the `fb` lock (e.g. from `WM_SIZING` while the reader thread holds it).
        fb_dims: AtomicU64,
    }

    impl ViewerShared {
        fn send_key(&self, down: bool, keysym: u32) {
            if down && matches!(keysym, 0xff0d | 0xff8d | 0x20) {
                self.handoff_input.record();
            }
            if let Ok(mut hk) = self.held_keys.lock() {
                if down {
                    hk.insert(keysym);
                } else {
                    hk.remove(&keysym);
                }
            }
            let _ = self.input_tx.send(InputEv::Key { down, keysym });
        }

        fn send_ptr(&self, mask: u8, x: u16, y: u16) {
            let was = self.held_buttons.swap(mask & 0x07, Ordering::Relaxed);
            if was & 1 != 0 && mask & 1 == 0 {
                self.copy_click.record();
            }
            if mask & !was & 0x07 != 0 {
                self.handoff_input.record();
            }
            if let Ok(mut lp) = self.last_ptr_xy.lock() {
                *lp = (x, y);
            }
            let _ = self.input_tx.send(InputEv::Pointer { mask, x, y });
        }

        /// Send `steps` at the pointer's last place in macOS.
        fn send_steps(&self, steps: impl IntoIterator<Item = Step>) {
            let (x, y) = self.last_ptr_xy.lock().map(|p| *p).unwrap_or_default();
            for step in steps {
                let _ = self.input_tx.send(match step {
                    Step::Key { down, keysym } => InputEv::Key { down, keysym },
                    Step::Pointer { mask } => InputEv::Pointer { mask, x, y },
                    Step::DelayMs(ms) => InputEv::DelayMs(ms),
                });
            }
        }

        fn shift_held(&self) -> bool {
            self.held_keys.lock().is_ok_and(|hk| hk.contains(&SHIFT_L))
        }

        /// Forget the held keys. The caller releases them in macOS.
        fn take_held_keys(&self) -> Vec<u32> {
            self.held_keys
                .lock()
                .map(|mut hk| hk.drain().collect())
                .unwrap_or_default()
        }

        fn flush_held_inputs(&self) {
            for ks in self.take_held_keys() {
                let _ = self.input_tx.send(InputEv::Key {
                    down: false,
                    keysym: ks,
                });
            }
            let prev_btn = self.held_buttons.swap(0, Ordering::Relaxed);
            if prev_btn != 0 {
                let (lx, ly) = self.last_ptr_xy.lock().map(|p| *p).unwrap_or((100, 100));
                let _ = self
                    .input_tx
                    .send(InputEv::Pointer { mask: 0, x: lx, y: ly });
            }
        }

        /// Map a client point to guest coordinates `(gx, gy, rx, ry)` using exactly the layout
        /// the presenter uses. Returns `None` for points in letterbox bars (outside the presented
        /// image) so hover and clicks there never reach macOS (Dock, hot corners).
        fn map_client_point(
            &self,
            hwnd: HWND,
            cx: i32,
            cy: i32,
            clamp_interior: bool,
        ) -> Option<(u16, u16, i32, i32)> {
            self.map_client_point_ex(hwnd, cx, cy, clamp_interior, false)
        }

        /// Like `map_client_point`, but points outside the presented image are clamped onto
        /// its edge. Only for events that must always reach macOS (button releases, drags).
        fn map_client_point_clamped(
            &self,
            hwnd: HWND,
            cx: i32,
            cy: i32,
            clamp_interior: bool,
        ) -> Option<(u16, u16, i32, i32)> {
            self.map_client_point_ex(hwnd, cx, cy, clamp_interior, true)
        }

        fn map_client_point_ex(
            &self,
            hwnd: HWND,
            cx: i32,
            cy: i32,
            clamp_interior: bool,
            allow_outside: bool,
        ) -> Option<(u16, u16, i32, i32)> {
            let mut cr = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut cr) };
            let dst_w = (cr.right - cr.left).max(1);
            let dst_h = (cr.bottom - cr.top).max(1);
            let zoomed = unsafe { IsZoomed(hwnd).as_bool() };

            let g = self.fb.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = g.crop {
                let cw = c.w.max(1) as i32;
                let ch = c.h.max(1) as i32;
                let layout = present_layout(
                    self.use_dcomp,
                    self.is_seamless,
                    zoomed,
                    (g.anchor_right, g.anchor_bottom),
                    (dst_w, dst_h),
                    (cw, ch),
                );
                let (rx, ry) = map_client_to_source(
                    layout,
                    cx,
                    cy,
                    dst_w,
                    dst_h,
                    cw as u32,
                    ch as u32,
                    allow_outside,
                )?;
                let pad = if clamp_interior { 3 } else { 0 };
                let max_x = (cw - 1 - pad).max(pad);
                let max_y = (ch - 1 - pad).max(pad);
                let safe_rx = rx.clamp(pad, max_x);
                let safe_ry = ry.clamp(pad, max_y);
                let gx = (c.x as i32 + safe_rx).clamp(0, g.width as i32 - 1) as u16;
                let gy = (c.y as i32 + safe_ry).clamp(0, g.height as i32 - 1) as u16;
                Some((gx, gy, rx, ry))
            } else {
                let fw = g.width.max(1);
                let fh = g.height.max(1);
                // No crop: the presenter never right-anchors (anchor_right is crop-only).
                let layout = present_layout(
                    self.use_dcomp,
                    self.is_seamless,
                    zoomed,
                    (false, false),
                    (dst_w, dst_h),
                    (fw as i32, fh as i32),
                );
                let (rx, ry) = map_client_to_source(
                    layout,
                    cx,
                    cy,
                    dst_w,
                    dst_h,
                    fw,
                    fh,
                    allow_outside,
                )?;
                Some((
                    rx.clamp(0, fw as i32 - 1) as u16,
                    ry.clamp(0, fh as i32 - 1) as u16,
                    rx,
                    ry,
                ))
            }
        }

        fn hit_caption(&self, rx: i32, ry: i32) -> i32 {
            // Bounded wait instead of a bare try_lock: a click on the yellow/green traffic
            // light must reliably resolve to HTMINBUTTON/HTMAXBUTTON even while the reader
            // thread is copying a rect, or it falls through to macOS (minimizing the window
            // inside the guest instead of the host window).
            let Some(g) = lock_within(&self.fb, UI_LOCK_BUDGET)
            else {
                return 0;
            };
            let Some(c) = g.crop else {
                return 0;
            };
            let cw = c.w as i32;
            let ch = c.h as i32;
            if rx < 0 || ry < 0 || rx >= cw || ry >= ch {
                return 0;
            }

            if let Some((mx, my)) = g.traffic_min {
                let dx = rx - mx;
                let dy = ry - my;
                if dx * dx + dy * dy <= 81 {
                    return HTMINBUTTON as i32;
                }
                let rdx = rx - (mx - 20);
                if rdx * rdx + dy * dy <= 81 {
                    return HTCLOSE as i32;
                }
            } else if (8..=34).contains(&ry) {
                if (6..=26).contains(&rx) {
                    return HTCLOSE as i32;
                } else if (28..=46).contains(&rx) {
                    return HTMINBUTTON as i32;
                }
            }
            if let Some((zx, zy)) = g.traffic_zoom {
                let dx = rx - zx;
                let dy = ry - zy;
                if dx * dx + dy * dy <= 81 {
                    return HTMAXBUTTON as i32;
                }
            } else if (8..=34).contains(&ry) && (48..=68).contains(&rx) {
                return HTMAXBUTTON as i32;
            }

            if ry >= CAPTION_HEIGHT as i32 || rx >= cw - 8 {
                return 0;
            }
            // Empty top bezel and non-button space around the traffic lights (x < 76)
            // always drag the Windows window cleanly so macOS never intercepts near-button drags.
            if ry < 10 || rx < 76 {
                return HTCAPTION as i32;
            }

            let fw = g.last_crop_w as i32;
            let fh = g.last_crop_h as i32;
            if fw <= 0 || fh <= 0 || g.last_crop_px.len() < (fw * fh * 4) as usize {
                return 0;
            }
            let px = rx.clamp(0, fw - 1);
            let py = ry.clamp(0, fh - 1);
            let px_at = |xx: i32, yy: i32| -> &[u8] {
                let off = ((yy * fw + xx) * 4) as usize;
                &g.last_crop_px[off..off + 4]
            };
            let diff = |a: &[u8], b: &[u8]| -> i32 {
                let db = (a[0] as i32 - b[0] as i32).abs();
                let dg = (a[1] as i32 - b[1] as i32).abs();
                let dr = (a[2] as i32 - b[2] as i32).abs();
                db.max(dg).max(dr)
            };

            let mut smooth = true;
            'outer: for dy in -CAPTION_RADIUS_Y..=CAPTION_RADIUS_Y {
                let yy = py + dy;
                if yy < 0 || yy + 1 >= fh {
                    continue;
                }
                for dx in -7..=7 {
                    let xx = px + dx;
                    if xx < 0 || xx + 1 >= fw {
                        continue;
                    }
                    let q = px_at(xx, yy);
                    if diff(q, px_at(xx + 1, yy)) > 8 || diff(q, px_at(xx, yy + 1)) > 8 {
                        smooth = false;
                        break 'outer;
                    }
                }
            }
            if smooth {
                return HTCAPTION as i32;
            }

            let center = px_at(px, py);
            let mut plain = 0i32;
            let mut total = 0i32;
            for dy in -CAPTION_RADIUS_Y..=CAPTION_RADIUS_Y {
                let yy = py + dy;
                if yy < 0 || yy >= fh {
                    continue;
                }
                for dx in -7..=7 {
                    let xx = px + dx;
                    if xx < 0 || xx >= fw {
                        continue;
                    }
                    let q = px_at(xx, yy);
                    total += 1;
                    if diff(q, center) <= 6 {
                        plain += 1;
                        continue;
                    }
                    let grey = (q[0] as i32 - q[1] as i32).abs() <= 10
                        && (q[1] as i32 - q[2] as i32).abs() <= 10;
                    if !grey {
                        return 0;
                    }
                }
            }
            if total > 0 && plain * 2 >= total {
                HTCAPTION as i32
            } else {
                0
            }
        }
    }

    let init_crop_rect = initial_crop.map(|(x, y, w, h)| CropRect {
        x: (x as u32).min(init_w.saturating_sub(1)),
        y: (y as u32).min(init_h.saturating_sub(1)),
        w: w.min(init_w),
        h: h.min(init_h),
    });

    let fb = Arc::new(Mutex::new(FrameState {
        width: init_w,
        height: init_h,
        density,
        px_w: init_px_w,
        px_h: init_px_h,
        pixels: vec![0u8; (init_px_w as usize) * (init_px_h as usize) * 4],
        crop: init_crop_rect,
        last_crop_w: 0,
        last_crop_h: 0,
        last_crop_px: Vec::new(),
        clean_w: 0,
        clean_h: 0,
        clean_px: Vec::new(),
        pending: Default::default(),
        cache_allowed: false,
        order_update: None,
        cover_rects: Vec::new(),
        stack_changed_at: Instant::now(),
        traffic_min: None,
        traffic_zoom: None,
        menubar_x0: 36,
        menubar_x1: 560,
        menubar_h: 25,
        menu_focus: MenuFocus::default(),
        overlay_damage: CropRect::default(),
        active_popups: Vec::new(),
        helper_panels: Vec::new(),
        helper_bars: Vec::new(),
        in_size_move: false,
        pre_move_size: (0, 0),
        sizing_edge: 0,
        anchor_right: false,
        anchor_bottom: false,
        resize_start_crop: None,
        resize_start_win: (0, 0),
        resize_last_ptr: (0, 0),
        resize_target_win: None,
        resize_ended_at: None,
        last_nc_hover_at: Instant::now() - Duration::from_secs(1),
        dirty: false,
        closed: false,
    }));

    // Priority channels: input events ALWAYS transmit before frame requests
    let (input_tx, input_rx) = unbounded::<InputEv>();
    let (frame_tx, frame_rx) = unbounded::<bool>();

    // Initialize shared D3D11 + DirectComposition GPU device (falls back cleanly to GDI if unavailable)
    let dcomp_dev = if !opts.windows_frame {
        DCompDevice::new()
    } else {
        None
    };
    let use_dcomp = dcomp_dev.is_some();

    let shared = Arc::new(ViewerShared {
        order_property: HSTRING::from(format!("Orchard.GuestWindow.{}", opts.vnc_addr)),
        fb: Arc::clone(&fb),
        input_tx: input_tx.clone(),
        held_keys: Mutex::new(HashSet::new()),
        held_buttons: AtomicU8::new(0),
        handoff_input: crate::handoff::Activation::default(),
        copy_click: crate::browser::RecentClick::default(),
        last_ptr_xy: Mutex::new((0, 0)),
        overlay_origins: Mutex::new(HashMap::new()),
        menubar_click_at: Mutex::new(None),
        is_seamless,
        macos,
        borderless: !opts.windows_frame,
        use_dcomp,
        fb_dims: AtomicU64::new(pack_dims(init_w, init_h)),
    });

    let send_macos_chord = |tx: &Sender<InputEv>, keysyms: &[u32]| {
        let _ = tx.send(InputEv::Key {
            down: false,
            keysym: 0xFFE3,
        });
        for (i, &ks) in keysyms.iter().enumerate() {
            let _ = tx.send(InputEv::Key {
                down: true,
                keysym: ks,
            });
            if i + 1 < keysyms.len() {
                let _ = tx.send(InputEv::DelayMs(10));
            }
        }
        let _ = tx.send(InputEv::DelayMs(12));
        for &ks in keysyms.iter().rev() {
            let _ = tx.send(InputEv::Key {
                down: false,
                keysym: ks,
            });
        }
    };

    let mut writer_stream = stream.try_clone()?;
    let fb_writer = Arc::clone(&fb);
    let frame_tx_reader = frame_tx.clone();
    std::thread::spawn(move || {
        let mut held_ptr = (0u8, 0u16, 0u16);
        let mut nudger = crate::rfb::Nudger::default();
        // Request full screen initially + incremental full screen afterwards: QEMU VNC only transmits
        // changed rects, so this costs zero extra bandwidth while keeping the macOS menu bar strip
        // (y=0..32) and any dropdown menu popups (layer 101) fresh at 60 FPS!
        let (fw, fh) = {
            let g = fb_writer.lock().unwrap_or_else(|e| e.into_inner());
            (g.px_w as u16, g.px_h as u16)
        };
        let _ = writer_stream.write_all(&build_fb_update_req(false, 0, 0, fw, fh));
        let request_frame = |stream: &mut TcpStream, inc| {
            let (fw, fh) = {
                let g = fb_writer.lock().unwrap_or_else(|e| e.into_inner());
                (g.px_w as u16, g.px_h as u16)
            };
            stream.write_all(&build_fb_update_req(inc, 0, 0, fw, fh))
        };

        // Wake on either queue without consuming a frame request ahead of input.
        // The timeout only checks for shutdown when both queues stay empty.
        let mut ready = crossbeam_channel::Select::new_biased();
        ready.recv(&input_rx);
        ready.recv(&frame_rx);
        loop {
            let density = {
                let g = fb_writer.lock().unwrap_or_else(|e| e.into_inner());
                if g.closed {
                    break;
                }
                g.density as u16
            };
            let mut did_work = false;
            let mut latest_ptr: Option<(u8, u16, u16)> = None;
            while let Ok(ev) = input_rx.try_recv() {
                did_work = true;
                nudger.input(Instant::now());
                match ev {
                    // The host desktop is in front in macOS: this input is not for it.
                    InputEv::Pointer { .. } if input_blocked() => {
                        latest_ptr = None;
                        if held_ptr.0 != 0 {
                            held_ptr.0 = 0;
                            if write_ptr(&mut writer_stream, 0, held_ptr.1, held_ptr.2).is_err() {
                                return;
                            }
                        }
                    }
                    InputEv::Key { down: true, .. } if input_blocked() => {}
                    InputEv::Pointer { mask, x, y } | InputEv::Bar { mask, x, y } => {
                        let (x, y) = (x.saturating_mul(density), y.saturating_mul(density));
                        held_ptr = (mask, x, y);
                        if let Some((pm, px, py)) = latest_ptr
                            && pm != mask
                            && write_ptr(&mut writer_stream, pm, px, py).is_err()
                        {
                            return;
                        }
                        latest_ptr = Some((mask, x, y));
                    }
                    InputEv::Key { down, keysym } => {
                        if let Some((m, px, py)) = latest_ptr.take()
                            && write_ptr(&mut writer_stream, m, px, py).is_err()
                        {
                            return;
                        }
                        let mut pkt = [0u8; 8];
                        pkt[0] = 4;
                        pkt[1] = if down { 1 } else { 0 };
                        pkt[4..8].copy_from_slice(&keysym.to_be_bytes());
                        if writer_stream.write_all(&pkt).is_err() {
                            return;
                        }
                    }
                    InputEv::DelayMs(ms) => {
                        if let Some((m, px, py)) = latest_ptr.take()
                            && write_ptr(&mut writer_stream, m, px, py).is_err()
                        {
                            return;
                        }
                        // Pictures go on meanwhile: scrolling is full of short pauses.
                        let until = Instant::now() + Duration::from_millis(ms);
                        while let Ok(inc) = frame_rx.recv_deadline(until) {
                            if request_frame(&mut writer_stream, inc).is_err() {
                                return;
                            }
                        }
                        std::thread::sleep(until.saturating_duration_since(Instant::now()));
                    }
                }
            }
            if let Some((m, px, py)) = latest_ptr
                && write_ptr(&mut writer_stream, m, px, py).is_err()
            {
                return;
            }

            let mut req_inc: Option<bool> = None;
            while let Ok(inc) = frame_rx.try_recv() {
                did_work = true;
                req_inc = Some(match req_inc {
                    Some(false) => false,
                    _ => inc,
                });
            }
            if let Some(inc) = req_inc {
                // Ask for the next picture at once, so QEMU can send it as soon as it looks.
                if request_frame(&mut writer_stream, inc).is_err() {
                    return;
                }
            }

            let mut wait = Duration::from_millis(100);
            if !MINIMIZED.load(Ordering::Relaxed) && !PARKED.load(Ordering::Relaxed) {
                let now = Instant::now();
                if nudger.wait(now).is_zero() {
                    if writer_stream.write_all(&crate::rfb::NUDGE).is_err() {
                        return;
                    }
                    nudger.sent(now);
                }
                wait = wait.min(nudger.wait(now));
            }
            if !did_work {
                let _ = ready.ready_timeout(wait);
            }
        }
    });

    // Reader thread: decodes Zlib (6), CopyRect (1), Raw (0), DesktopSize (-223)
    // and auto-detects the macOS menu bar height + app menu text span (WSM pattern).
    let fb_reader = Arc::clone(&fb);
    let shared_reader = Arc::clone(&shared);
    std::thread::spawn(move || {
        let mut zlib_dec = Decompress::new(true);
        let mut msg_type = [0u8; 1];
        while stream.read_exact(&mut msg_type).is_ok() {
            match msg_type[0] {
                0 => {
                    let mut hdr = [0u8; 3];
                    if stream.read_exact(&mut hdr).is_err() {
                        break;
                    }
                    let num_rects = u16::from_be_bytes([hdr[1], hdr[2]]);
                    let mut top_band_touched = false;
                    for _ in 0..num_rects {
                        let mut rh = [0u8; 12];
                        if stream.read_exact(&mut rh).is_err() {
                            return;
                        }
                        let rx = u16::from_be_bytes([rh[0], rh[1]]) as u32;
                        let ry = u16::from_be_bytes([rh[2], rh[3]]) as u32;
                        let rw = u16::from_be_bytes([rh[4], rh[5]]) as u32;
                        let rh_px = u16::from_be_bytes([rh[6], rh[7]]) as u32;
                        let enc = i32::from_be_bytes([rh[8], rh[9], rh[10], rh[11]]);
                        if ry < 96 {
                            top_band_touched = true;
                        }

                        if enc == -223 {
                            let mut g = fb_reader.lock().unwrap_or_else(|e| e.into_inner());
                            g.px_w = rw.max(1);
                            g.px_h = rh_px.max(1);
                            g.density = crate::agent_client::usual_density(g.px_w);
                            g.width = (g.px_w / g.density).max(1);
                            g.height = (g.px_h / g.density).max(1);
                            shared_reader
                                .fb_dims
                                .store(pack_dims(g.width, g.height), Ordering::Relaxed);
                            g.pixels = vec![0u8; (g.px_w as usize) * (g.px_h as usize) * 4];
                            g.dirty = true;
                            g.overlay_damage = CropRect::new(0, 0, g.width, g.height);
                        } else if enc == 1 {
                            let mut src_xy = [0u8; 4];
                            if stream.read_exact(&mut src_xy).is_err() {
                                return;
                            }
                            let sx = u16::from_be_bytes([src_xy[0], src_xy[1]]) as usize;
                            let sy = u16::from_be_bytes([src_xy[2], src_xy[3]]) as usize;
                            let mut g = fb_reader.lock().unwrap_or_else(|e| e.into_inner());
                            let fw = g.px_w as usize;
                            let fh = g.px_h as usize;
                            let w_px = (rw as usize)
                                .min(fw.saturating_sub(rx as usize))
                                .min(fw.saturating_sub(sx));
                            let h_px = (rh_px as usize)
                                .min(fh.saturating_sub(ry as usize))
                                .min(fh.saturating_sub(sy));
                            let mut tmp = vec![0u8; w_px * h_px * 4];
                            for row in 0..h_px {
                                let off = ((sy + row) * fw + sx) * 4;
                                tmp[row * w_px * 4..(row + 1) * w_px * 4]
                                    .copy_from_slice(&g.pixels[off..off + w_px * 4]);
                            }
                            for row in 0..h_px {
                                let off = ((ry as usize + row) * fw + rx as usize) * 4;
                                g.pixels[off..off + w_px * 4]
                                    .copy_from_slice(&tmp[row * w_px * 4..(row + 1) * w_px * 4]);
                            }
                            let damage = to_points(CropRect::new(rx, ry, w_px as u32, h_px as u32), g.density);
                            g.overlay_damage = g.overlay_damage.union(&damage);
                            if affects_view(g.crop, damage) {
                                g.dirty = true;
                            }
                        } else if enc == 0 || enc == 6 {
                            let byte_len = (rw as usize) * (rh_px as usize) * 4;
                            // A rect larger than the whole framebuffer is a protocol violation:
                            // skip its payload instead of allocating up to 16 GiB for it.
                            let fb_bytes = {
                                let g = fb_reader.lock().unwrap_or_else(|e| e.into_inner());
                                (g.px_w as usize) * (g.px_h as usize) * 4
                            };
                            if byte_len > fb_bytes {
                                let skip = if enc == 0 {
                                    Ok(byte_len as u64)
                                } else {
                                    let mut zlen_b = [0u8; 4];
                                    stream
                                        .read_exact(&mut zlen_b)
                                        .map(|_| u32::from_be_bytes(zlen_b) as u64)
                                };
                                match skip {
                                    Ok(n) if discard_exact(&mut stream, n).is_ok() => continue,
                                    _ => return,
                                }
                            }
                            let rect_buf = if enc == 0 {
                                let mut buf = vec![0u8; byte_len];
                                if stream.read_exact(&mut buf).is_err() {
                                    return;
                                }
                                buf
                            } else {
                                let mut zlen_b = [0u8; 4];
                                if stream.read_exact(&mut zlen_b).is_err() {
                                    return;
                                }
                                let zlen = u32::from_be_bytes(zlen_b) as usize;
                                if zlen > byte_len.saturating_mul(2).saturating_add(4096) {
                                    // Implausible compressed size: skip without allocating
                                    if discard_exact(&mut stream, zlen as u64).is_err() {
                                        return;
                                    }
                                    continue;
                                }
                                let mut zbuf = vec![0u8; zlen];
                                if stream.read_exact(&mut zbuf).is_err() {
                                    return;
                                }
                                let mut out = vec![0u8; byte_len];
                                let mut in_pos = 0usize;
                                let mut out_pos = 0usize;
                                while out_pos < byte_len && in_pos < zbuf.len() {
                                    let before_in = zlib_dec.total_in();
                                    let before_out = zlib_dec.total_out();
                                    if zlib_dec
                                        .decompress(
                                            &zbuf[in_pos..],
                                            &mut out[out_pos..],
                                            FlushDecompress::Sync,
                                        )
                                        .is_err()
                                    {
                                        break;
                                    }
                                    let di = (zlib_dec.total_in() - before_in) as usize;
                                    let do_ = (zlib_dec.total_out() - before_out) as usize;
                                    in_pos += di;
                                    out_pos += do_;
                                    if di == 0 && do_ == 0 {
                                        break;
                                    }
                                }
                                out
                            };

                            let mut g = fb_reader.lock().unwrap_or_else(|e| e.into_inner());
                            let fw = g.px_w as usize;
                            let fh = g.px_h as usize;
                            for row in 0..(rh_px as usize) {
                                let dst_y = (ry as usize) + row;
                                if dst_y >= fh {
                                    break;
                                }
                                let copy_w = (rw as usize).min(fw.saturating_sub(rx as usize));
                                let src_off = row * (rw as usize) * 4;
                                let dst_off = (dst_y * fw + (rx as usize)) * 4;
                                let len = copy_w * 4;
                                if dst_off + len <= g.pixels.len()
                                    && src_off + len <= rect_buf.len()
                                {
                                    g.pixels[dst_off..dst_off + len]
                                        .copy_from_slice(&rect_buf[src_off..src_off + len]);
                                }
                            }
                            // Keep the entire guest framebuffer current for popups and future
                            // crops. A clock tick or a change in another app need not re-blit ours.
                            let damage = to_points(CropRect::new(rx, ry, rw, rh_px), g.density);
                            g.overlay_damage = g.overlay_damage.union(&damage);
                            if affects_view(g.crop, damage) {
                                g.dirty = true;
                            }
                        }
                    }

                    // Detect macOS menu bar height and app menu span (between Apple logo and status icons)
                    if top_band_touched {
                        let mut g = fb_reader.lock().unwrap_or_else(|e| e.into_inner());
                        let fw = g.px_w as usize;
                        let fh = g.px_h as usize;
                        let d = g.density as usize;
                        if fw > 200 * d && fh > 100 * d && g.pixels.len() >= fw * fh * 4 {
                            let mid_off = (fw + fw / 2) * 4;
                            let bg = [g.pixels[mid_off], g.pixels[mid_off + 1], g.pixels[mid_off + 2]];
                            let same = |off: usize| -> bool {
                                (g.pixels[off] as i32 - bg[0] as i32).abs() < 12
                                    && (g.pixels[off + 1] as i32 - bg[1] as i32).abs() < 12
                                    && (g.pixels[off + 2] as i32 - bg[2] as i32).abs() < 12
                            };
                            let mut bar_h = 0usize;
                            while bar_h < fh.min(48 * d) && same((bar_h * fw + fw / 2) * 4) {
                                bar_h += 1;
                            }
                            if bar_h >= 18 * d {
                                let mut runs: Vec<(usize, usize)> = Vec::new();
                                let mut start: Option<usize> = None;
                                for x in 0..(fw * 3 / 4) {
                                    let mut ink = false;
                                    for y in (bar_h / 6)..(bar_h * 5 / 6) {
                                        let off = (y * fw + x) * 4;
                                        if (g.pixels[off] as i32 - bg[0] as i32).abs() > 40
                                            || (g.pixels[off + 1] as i32 - bg[1] as i32).abs() > 40
                                            || (g.pixels[off + 2] as i32 - bg[2] as i32).abs() > 40
                                        {
                                            ink = true;
                                            break;
                                        }
                                    }
                                    if ink && start.is_none() {
                                        start = Some(x);
                                    } else if !ink && let Some(sx) = start.take() {
                                        runs.push((sx, x - 1));
                                    }
                                }
                                if runs.len() >= 2 && runs[0].0 < 60 * d {
                                    let x0 = (runs[0].1 + 10 * d).min(fw.saturating_sub(1));
                                    let mut x1 = runs[1].1;
                                    for r in &runs[2..] {
                                        if r.0.saturating_sub(x1) >= 120 * d {
                                            break;
                                        }
                                        x1 = r.1;
                                    }
                                    x1 = (x1 + 14 * d).min(fw);
                                    if x1 > x0 + 40 * d {
                                        g.menubar_x0 = (x0 / d) as u32;
                                        g.menubar_x1 = (x1 / d) as u32;
                                        g.menubar_h = (bar_h / d) as u32;
                                    }
                                }
                            }
                        }
                    }

                    let _ = frame_tx_reader.send(true);
                }
                2 => {}
                3 => {
                    let mut hdr = [0u8; 7];
                    if stream.read_exact(&mut hdr).is_err() {
                        break;
                    }
                    // ServerCutText: clipboard sync goes through the guest agent, so the text is
                    // streamed into a sink (never allocated, whatever length the server claims).
                    let len = u32::from_be_bytes([hdr[3], hdr[4], hdr[5], hdr[6]]) as u64;
                    if discard_exact(&mut stream, len).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        fb_reader.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
    });

    // Keepalive heartbeat thread: notify `wsmd` every 15s while this viewer window is open so
    // idle auto-pause never freezes an active macOS app or modal dialog (e.g. Apple ID sign-in).
    {
        let fb_hb = Arc::clone(&fb);
        std::thread::spawn(move || {
            use std::net::ToSocketAddrs;
            let control_addr = viewer_config().daemon.control_addr;
            let Some(addr) = control_addr.to_socket_addrs().ok().and_then(|mut addrs| addrs.next()) else {
                return;
            };
            let send_hb = || {
                if let Ok(mut s) = TcpStream::connect_timeout(
                    &addr,
                    Duration::from_millis(400),
                ) {
                    let _ = s.set_write_timeout(Some(Duration::from_millis(400)));
                    if let Ok(line) =
                        wsm_daemon::request_line(&wsm_daemon::DaemonRequest::Heartbeat)
                    {
                        let _ = s.write_all(line.as_bytes());
                    }
                }
            };
            send_hb();
            let mut ticks = 0u32;
            while !fb_hb.lock().unwrap_or_else(|e| e.into_inner()).closed {
                std::thread::sleep(Duration::from_secs(1));
                ticks += 1;
                if ticks >= 15 {
                    ticks = 0;
                    send_hb();
                }
            }
        });
    }

    // Track spawned child viewer processes (e.g. Web Inspector)
    let child_procs: Arc<Mutex<Vec<std::process::Child>>> = Arc::new(Mutex::new(Vec::new()));

    // Background seamless window geometry, occlusion, & popup menu tracker
    if let (Some(app_name), Some(ag)) = (opts.seamless_app.clone(), agent.clone()) {
        let fb_track = Arc::clone(&fb);
        let shared_track = Arc::clone(&shared);
        let frame_tx_track = frame_tx.clone();
        let input_tx_track = input_tx.clone();
        let child_procs_track = Arc::clone(&child_procs);
        let mut current_wid = tracked_win_id;
        let init_owner = tracked_owner.clone();
        let win_frame_flag = opts.windows_frame;
        let secondary = is_child_viewer && !opts.handoff;
        let instance_addr = opts.vnc_addr.clone();
        std::thread::spawn(move || {
            let mut missing_streak = 0u32;
            let mut back_streak = 0u32;
            let host_desktop_port = viewer_config().daemon.host_desktop_port();
            let mut handoffs = crate::handoff::Handoffs::new(viewer_config().interop);
            let mut spawned_children: HashSet<u32> = HashSet::new();
            let mut last_stack_sig = String::new();
            let mut last_order = Vec::new();
            let mut settle_pending = false;
            let mut last_fs_escape = Instant::now() - Duration::from_secs(10);
            let mut last_clamp_at = Instant::now() - Duration::from_secs(10);
            let mut last_tile_at = Instant::now() - Duration::from_secs(10);
            let mut app_lower = init_owner
                .unwrap_or_else(|| app_name.clone())
                .to_ascii_lowercase();

            while !fb_track.lock().unwrap_or_else(|e| e.into_inner()).closed {
                let fast = {
                    let g = fb_track.lock().unwrap_or_else(|e| e.into_inner());
                    let menu_recent = shared_track
                        .menubar_click_at
                        .lock()
                        .ok()
                        .and_then(|t| *t)
                        .map(|t| t.elapsed() < Duration::from_secs(4))
                        .unwrap_or(false);
                    g.in_size_move || !g.active_popups.is_empty() || menu_recent
                };
                std::thread::sleep(Duration::from_millis(if fast { 60 } else { 180 }));

                let poll_started = Instant::now();
                let Ok(stack) = ag.window_stack() else {
                    fb_track.lock().unwrap_or_else(|e| e.into_inner()).menu_focus.observe(poll_started, false);
                    continue;
                };
                let all_wins = &stack.windows;

                // Separate layer-0 app windows from layer >= 20 menu/popup windows
                if let Some(id) = current_wid {
                    handoffs.poll(&stack, id, &app_lower, &shared_track.handoff_input, win_frame_flag, &instance_addr);
                }
                let normal_wins: Vec<_> = all_wins.iter()
                    .filter(|w| crate::handoff::track_window(w, current_wid)).collect();

                let my_pos = if let Some(wid) = current_wid {
                    normal_wins.iter().position(|w| w.id == wid).or_else(|| {
                        if !is_child_viewer {
                            select_primary_window_index(&normal_wins, &app_lower)
                        } else {
                            None
                        }
                    })
                } else {
                    select_primary_window_index(&normal_wins, &app_lower)
                };

                let hold = wsm_daemon::host_desktop::is_shared(host_desktop_port)
                    && host_desktop_covers(all_wins, my_pos.map(|i| normal_wins[i].id));
                if HELD.load(Ordering::SeqCst) != hold {
                    // Parked before the switch: the picture on screen is still the app's own.
                    HELD_DRAWN.store(hold && PARKED.load(Ordering::SeqCst), Ordering::SeqCst);
                    HELD.store(hold, Ordering::SeqCst);
                    fb_track.lock().unwrap_or_else(|e| e.into_inner()).dirty = true;
                }

                if let Some(helper) = crate::host_desktop::helper().filter(|_| !is_child_viewer) {
                    let on = wsm_daemon::host_desktop::is_shared(host_desktop_port)
                        && host_desktop_in_front(all_wins, Some(helper));
                    let mut g = fb_track.lock().unwrap_or_else(|e| e.into_inner());
                    let screen = (g.width, g.height);
                    g.helper_panels = if on { crate::helper_bar::panels(all_wins, helper, screen) } else { Vec::new() };
                }

                if let Some(my_idx) = my_pos {
                    missing_streak = 0;
                    let win = normal_wins[my_idx];
                    if PARKED.load(Ordering::SeqCst) {
                        // Wait for the slide between Spaces to end, or its frames would show.
                        back_streak += 1;
                        if back_streak < 4 || (win.layer == 0 && host_desktop_in_front(all_wins, crate::host_desktop::helper())) {
                            continue;
                        }
                        PARKED.store(false, Ordering::SeqCst);
                        fb_track.lock().unwrap_or_else(|e| e.into_inner()).dirty = true;
                        let _ = frame_tx_track.send(false);
                    }
                    back_streak = 0;
                    let switched = current_wid != Some(win.id);
                    current_wid = Some(win.id);
                    app_lower = win.owner.to_ascii_lowercase();

                    let mut sig = String::with_capacity(normal_wins.len() * 24);
                    for (i, w) in all_wins.iter().enumerate() {
                        use std::fmt::Write as _;
                        let _ = write!(sig, "{}:{}:{},{},{},{};", w.id, i, w.x, w.y, w.w, w.h);
                    }
                    let stack_changed = sig != last_stack_sig;
                    if stack_changed {
                        last_stack_sig = sig;
                    }

                    // Higher-z occlusion cover rects: NEVER erase an attached same-app modal
                    // dialog/sheet (e.g. App Store "Stay up to date with notifications", alerts,
                    // Sign-In or Save sheets) out of its parent window!
                    let mut covers = Vec::new();
                    let my_x = win.x.max(0);
                    let my_y = win.y.max(0);
                    let my_w = win.w.max(120) as i32;
                    let my_h = win.h.max(80) as i32;
                    for higher in &normal_wins[..my_idx] {
                        if higher.id == win.id {
                            continue;
                        }
                        let same_app = higher.owner.eq_ignore_ascii_case(&win.owner);
                        if same_app
                            && classify_same_app_child(higher, win, true)
                                != ChildWindowRole::DetachedWindow
                        {
                            continue;
                        }
                        let sh_side = 24;
                        let sh_below = 38;
                        let ox0 = (higher.x - sh_side - my_x).clamp(0, my_w);
                        let oy0 = (higher.y - sh_side - my_y).clamp(0, my_h);
                        let ox1 = (higher.x + higher.w as i32 + sh_side - my_x).clamp(0, my_w);
                        let oy1 = (higher.y + higher.h as i32 + sh_below - my_y).clamp(0, my_h);
                        if ox0 < ox1 && oy0 < oy1 {
                            covers.push(CoverRect {
                                x0: ox0 as u32,
                                y0: oy0 as u32,
                                x1: ox1 as u32,
                                y1: oy1 as u32,
                            });
                        }
                    }

                    let mb_h = fb_track.lock().unwrap_or_else(|e| e.into_inner()).menubar_h;
                    let clicked_recently = shared_track.menubar_click_at.lock().ok()
                        .and_then(|t| *t)
                        .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
                    let popups = app_popups(all_wins, win, secondary, mb_h as i32, clicked_recently);

                    let mut g = fb_track.lock().unwrap_or_else(|e| e.into_inner());
                    g.menu_focus.observe(poll_started, stack.owns_menu(win));
                    let fw = g.width;
                    let fh = g.height;

                    // Accidental macOS Native Fullscreen Space auto-exit (Ctrl+Cmd+F)
                    if win.x == 0
                        && win.y == 0
                        && win.w >= fw
                        && win.h >= fh
                        && last_fs_escape.elapsed() > Duration::from_secs(4)
                    {
                        last_fs_escape = Instant::now();
                        for (down, ks) in [
                            (true, 0xFFE3),
                            (true, 0xFFEB),
                            (true, b'f' as u32),
                            (false, b'f' as u32),
                            (false, 0xFFEB),
                            (false, 0xFFE3),
                        ] {
                            let _ = input_tx_track.send(InputEv::Key { down, keysym: ks });
                        }
                    }

                    // Self-healing off-screen anchor lock: if any macOS app ever drifts off-screen
                    // (e.g. from an unexpected internal drag), keep the last clean crop and clamp it
                    // back inside the guest display immediately so clipped/corrupted frames NEVER render!
                    let off_screen = win.x < 0
                        || win.y < 25
                        || (win.x as u32 + win.w) > fw
                        || (win.y as u32 + win.h) > fh;
                    let should_clamp = off_screen
                        && !g.in_size_move
                        && !is_child_viewer
                        && last_clamp_at.elapsed() > Duration::from_millis(400);

                    let new_crop = CropRect {
                        x: (win.x.max(0) as u32).min(fw.saturating_sub(1)),
                        y: (win.y.max(0) as u32).min(fh.saturating_sub(1)),
                        w: win.w.max(120).min(fw),
                        h: win.h.max(80).min(fh),
                    };
                    let changed = g.crop != Some(new_crop);
                    // Do not save sheets or menus into the parent's background.
                    let clear = !off_screen && covers.is_empty() && popups.is_empty()
                        && !g.in_size_move && my_idx == 0;
                    if switched || changed {
                        g.pending.cancel();
                        if switched || g.clean_w != new_crop.w || g.clean_h != new_crop.h {
                            g.clean_px.clear();
                        }
                    }
                    let FrameState { pending, clean_px, .. } = &mut *g;
                    if pending.confirm(poll_started, clear && !stack_changed && !changed, clean_px) {
                        g.clean_w = new_crop.w;
                        g.clean_h = new_crop.h;
                    }
                    g.cache_allowed = clear;
                    g.cover_rects = covers;
                    g.active_popups = popups;
                    if stack_changed {
                        g.stack_changed_at = Instant::now();
                        settle_pending = true;
                        g.dirty = true;
                    } else if settle_pending && g.stack_changed_at.elapsed() >= Duration::from_millis(250) {
                        settle_pending = false;
                        let order: Vec<_> = normal_wins.iter().map(|w| w.id).collect();
                        if order != last_order {
                            last_order.clone_from(&order);
                            g.order_update = Some((win.id, order));
                        }
                        g.dirty = true;
                        let _ = frame_tx_track.send(false);
                    }
                    if changed && !off_screen {
                        g.crop = Some(new_crop);
                        g.dirty = true;
                        let _ = frame_tx_track.send(false);
                    }
                    drop(g);

                    if should_clamp {
                        last_clamp_at = Instant::now();
                        let _ = ag.clamp_window(&app_name);
                    }

                    // Primary app window: spawn separate Windows windows ONLY for genuine detached
                    // secondary windows (e.g. Safari Web Inspector, 2nd browser/IDE window), NEVER
                    // for attached modal dialogs/sheets (which render in-place or as owned overlays)!
                    if !is_child_viewer {
                        let app_wins: Vec<_> = normal_wins
                            .iter()
                            .enumerate()
                            .filter(|(idx, w)| {
                                if !w.owner.eq_ignore_ascii_case(&app_lower) {
                                    return false;
                                }
                                if w.id == win.id {
                                    return true;
                                }
                                classify_same_app_child(w, win, *idx < my_idx)
                                    == ChildWindowRole::DetachedWindow
                            })
                            .map(|(_, w)| *w)
                            .collect();
                        let active_ids: HashSet<u32> = app_wins.iter().map(|w| w.id).collect();
                        spawned_children.retain(|id| active_ids.contains(id));

                        let mut new_child_spawned = false;
                        for child in &app_wins {
                            if child.id == win.id {
                                continue;
                            }
                            if spawned_children.insert(child.id) {
                                new_child_spawned = true;
                                if let Ok(exe) = std::env::current_exe() {
                                    let mut cmd = detached_command(
                                        &exe, crate::CONFIG_PATH.get().map(|p| p.as_path()),
                                        &app_name, BoundWindow { id: child.id, handoff: false }, win_frame_flag,
                                    );
                                    if let Ok(proc_handle) = cmd.spawn() {
                                        child_procs_track
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .push(proc_handle);
                                    }
                                }
                            }
                        }

                        // Check pairwise overlap across ALL app windows (not just primary vs child,
                        // so Inspector #1 stacked on top of Inspector #2 is also caught!)
                        let mut has_overlap = new_child_spawned && app_wins.len() >= 2;
                        if !has_overlap {
                            'ov: for i in 0..app_wins.len() {
                                for j in (i + 1)..app_wins.len() {
                                    let a = app_wins[i];
                                    let b = app_wins[j];
                                    if a.x < b.x + b.w as i32
                                        && a.x + a.w as i32 > b.x
                                        && a.y < b.y + b.h as i32
                                        && a.y + a.h as i32 > b.y
                                    {
                                        has_overlap = true;
                                        break 'ov;
                                    }
                                }
                            }
                        }

                        let user_busy = {
                            let g = fb_track.lock().unwrap_or_else(|e| e.into_inner());
                            g.in_size_move
                                || g.sizing_edge != 0
                                || shared_track.held_buttons.load(Ordering::Relaxed) != 0
                        };
                        if has_overlap
                            && !user_busy
                            && (new_child_spawned || last_tile_at.elapsed() >= Duration::from_millis(1800))
                        {
                            last_tile_at = Instant::now();
                            if let Ok(hid_moves) = ag.tile_app_windows(&app_name) {
                                let max_x = (fw as i32).saturating_sub(1).max(1);
                                let max_y = (fh as i32).saturating_sub(1).max(1);
                                let hid_drag = |sx: i32, sy: i32, ex: i32, ey: i32, hover_ms: u64| {
                                    let sxu = sx.clamp(0, max_x) as u16;
                                    let syu = sy.clamp(25, max_y) as u16;
                                    let exu = ex.clamp(0, max_x) as u16;
                                    let eyu = ey.clamp(25, max_y) as u16;
                                    let _ = input_tx_track.send(InputEv::Pointer { mask: 0, x: sxu, y: syu });
                                    let _ = input_tx_track.send(InputEv::DelayMs(hover_ms));
                                    let _ = input_tx_track.send(InputEv::Pointer { mask: 1, x: sxu, y: syu });
                                    let _ = input_tx_track.send(InputEv::DelayMs(20));
                                    let steps = 8;
                                    for s in 1..=steps {
                                        let ix = (sx + (ex - sx) * s / steps).clamp(0, max_x) as u16;
                                        let iy = (sy + (ey - sy) * s / steps).clamp(25, max_y) as u16;
                                        let _ = input_tx_track.send(InputEv::Pointer { mask: 1, x: ix, y: iy });
                                        let _ = input_tx_track.send(InputEv::DelayMs(14));
                                    }
                                    let _ = input_tx_track.send(InputEv::DelayMs(25));
                                    let _ = input_tx_track.send(InputEv::Pointer { mask: 0, x: exu, y: eyu });
                                    let _ = input_tx_track.send(InputEv::DelayMs(90));
                                };

                                for m in &hid_moves {
                                    let mut cur_x = m.fx;
                                    let cur_y = m.fy;
                                    let mut cur_w = m.fw;
                                    let need_w = (m.fw - m.tw).abs() > 16;
                                    let need_h = (m.fh - m.th).abs() > 16;
                                    if need_w || need_h {
                                        if !need_w {
                                            // Height-only resize: bottom-center border is widest hit target
                                            let sx = m.fx + m.fw / 2;
                                            let sy = m.fy + m.fh - 1;
                                            let ey = m.fy + m.th - 1;
                                            hid_drag(sx, sy, sx, ey, 75);
                                        } else if m.fx + m.fw >= max_x - 3 && m.tw < m.fw {
                                            // Flush right edge + narrowing: drag bottom-left corner right/up
                                            let sx = m.fx + 2;
                                            let sy = m.fy + m.fh - 2;
                                            let ex = m.fx + (m.fw - m.tw) + 2;
                                            let ey = m.fy + m.th - 2;
                                            hid_drag(sx, sy, ex, ey, 75);
                                            cur_x = m.fx + (m.fw - m.tw);
                                            cur_w = m.tw;
                                        } else {
                                            let sx = m.fx + m.fw - 2;
                                            let sy = m.fy + m.fh - 2;
                                            let ex = m.fx + m.tw - 2;
                                            let ey = m.fy + m.th - 2;
                                            hid_drag(sx, sy, ex, ey, 75);
                                            cur_w = m.tw;
                                        }
                                    }
                                    if (cur_x - m.tx).abs() > 16 || (cur_y - m.ty).abs() > 16 {
                                        // Safe centered titlebar drag strip (y + 14)
                                        let sx = cur_x + cur_w / 2;
                                        let sy = cur_y + 14;
                                        let ex = m.tx + m.tw / 2;
                                        let ey = m.ty + 14;
                                        hid_drag(sx, sy, ex, ey, 50);
                                    }
                                }
                                if !hid_moves.is_empty() {
                                    // Wait for VNC HID sequence to finish before next poll
                                    std::thread::sleep(Duration::from_millis(
                                        (hid_moves.len() as u64 * 450).min(1500),
                                    ));
                                    last_tile_at = Instant::now();
                                }
                            }
                        }
                    }
                } else {
                    fb_track.lock().unwrap_or_else(|e| e.into_inner()).menu_focus.observe(poll_started, false);
                    back_streak = 0;
                    let shared = wsm_daemon::host_desktop::is_shared(host_desktop_port);
                    if shared && host_desktop_in_front(all_wins, crate::host_desktop::helper()) {
                        // Behind the host desktop, not closed.
                        PARKED.store(true, Ordering::SeqCst);
                        missing_streak = 0;
                        continue;
                    }
                    missing_streak += 1;
                    let threshold = if shared || PARKED.load(Ordering::SeqCst) {
                        15 // The slide between Spaces lists neither window for a moment.
                    } else if is_child_viewer {
                        2
                    } else {
                        3
                    };
                    if missing_streak >= threshold {
                        fb_track.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
                        break;
                    }
                }
            }
        });
    }

    // DirectComposition retains the last successful frame. Retry after lock
    // contention or presentation failure, and repaint GDI surfaces on every tick.
    fn present_overlay_crop(
        overlay: &mut OverlayWin,
        dcomp_dev: Option<&DCompDevice>,
        fb: &Arc<Mutex<FrameState>>,
        source: CropRect,
        damage: CropRect,
        scratch: &mut Vec<u8>,
        (macos, surface): (Option<u32>, Surface),
    ) {
        if !repaint_overlay(overlay.presented, source, damage) {
            return;
        }
        overlay.presented = None;
        let hwnd = overlay.hwnd;
        let CropRect { x: gx, y: gy, w: gw, h: gh } = source;
        let (cw, ch, density) = {
            let g = match fb.try_lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let d = g.density as usize;
            let (gx, gy, gw, gh) = (gx as usize * d, gy as usize * d, gw as usize * d, gh as usize * d);
            let fw = g.px_w as usize;
            let fh = g.px_h as usize;
            let cw = gw.min(fw.saturating_sub(gx));
            let ch = gh.min(fh.saturating_sub(gy));
            if cw == 0 || ch == 0 {
                return;
            }
            let row_bytes = cw * 4;
            let need = row_bytes * ch;
            if scratch.len() != need {
                scratch.resize(need, 0);
            }
            for row in 0..ch {
                let src = ((gy + row) * fw + gx) * 4;
                let dst = row * row_bytes;
                if src + row_bytes <= g.pixels.len() && dst + row_bytes <= scratch.len() {
                    scratch[dst..dst + row_bytes]
                        .copy_from_slice(&g.pixels[src..src + row_bytes]);
                }
            }
            (cw, ch, d)
        };

        let mut bounds = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut bounds) }.is_err() || bounds.right <= 0 || bounds.bottom <= 0 {
            return;
        }
        if let Some(dev) = dcomp_dev {
            apply_opaque_and_round_corners(scratch, cw, ch, Corner::of(macos, surface, density as u32, true));
            if overlay.surf.is_none() {
                overlay.surf = dev.create_surface(hwnd, cw as u32, ch as u32);
            }
            if let Some(surf) = overlay.surf.as_mut()
                && surf.present_bgra(
                    dev, cw as u32, ch as u32, scratch, 0.0, 0.0,
                    bounds.right as f32 / cw as f32, bounds.bottom as f32 / ch as f32,
                )
            {
                overlay.presented = Some(source);
                return;
            }
        }

        // GDI fallback for overlays
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: cw as i32,
                    biHeight: -(ch as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let hdc = GetDC(Some(hwnd));
            if !hdc.is_invalid() {
                let _ = StretchDIBits(
                    hdc,
                    0,
                    0,
                    bounds.right,
                    bounds.bottom,
                    0,
                    0,
                    cw as i32,
                    ch as i32,
                    Some(scratch.as_ptr() as *const _),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                let _ = ReleaseDC(Some(hwnd), hdc);
            }
        }
    }

    // Helper: present main window frame (D3D11/DirectComposition GPU path with premultiplied rounded
    // corners & dirty-rect Present1, falling back automatically to 1:1 GDI if needed).
    fn blit_viewer_frame(
        hwnd: HWND,
        shared: &ViewerShared,
        dcomp_dev: Option<&DCompDevice>,
        dcomp_surf: &mut Option<DCompSurface>,
        scratch: &mut Vec<u8>,
        force: bool,
    ) -> bool {
        let zoomed = unsafe { IsZoomed(hwnd).as_bool() };
        let (src_w, src_h, density, (anchor_right, anchor_bottom), edge_bg) = {
            let held = HELD.load(Ordering::SeqCst);
            if PARKED.load(Ordering::SeqCst) && !held {
                return false;
            }
            let mut g = match shared.fb.try_lock() {
                Ok(g) => g,
                Err(_) => return false,
            };
            if !force && !g.dirty {
                return false;
            }
            g.dirty = false;
            let anchor_r = (g.anchor_right, g.anchor_bottom);

            if held {
                let (w, h) = (g.clean_w * g.density, g.clean_h * g.density);
                if HELD_DRAWN.swap(true, Ordering::SeqCst)
                    || g.clean_px.is_empty()
                    || g.clean_px.len() != (w * h * 4) as usize
                {
                    return false;
                }
                scratch.clear();
                scratch.extend_from_slice(&g.clean_px);
                (w as i32, h as i32, g.density as i32, anchor_r, COLORREF(0x00ECECEC))
            } else if let Some(c) = g.crop {
                let d = g.density as usize;
                let fw = g.px_w as usize;
                let pt_w = (c.w as usize).min((g.width as usize).saturating_sub(c.x as usize));
                let pt_h = (c.h as usize).min((g.height as usize).saturating_sub(c.y as usize));
                if pt_w == 0 || pt_h == 0 {
                    return false;
                }
                let (cw, ch) = (pt_w * d, pt_h * d);
                let row_bytes = cw * 4;
                let need = row_bytes * ch;
                if scratch.len() != need {
                    scratch.resize(need, 0);
                }
                for row in 0..ch {
                    let src = ((c.y as usize * d + row) * fw + c.x as usize * d) * 4;
                    let dst = row * row_bytes;
                    if src + row_bytes <= g.pixels.len() && dst + row_bytes <= scratch.len() {
                        scratch[dst..dst + row_bytes]
                            .copy_from_slice(&g.pixels[src..src + row_bytes]);
                    }
                }

                // Per-window occlusion masking: use clean pixel cache when available, or fall back
                // to the window's uncovered background color (WSM histogram pattern) so overlapping
                // windows (like a detaching Web Inspector) NEVER bleed through even for 1 frame!
                if !g.cover_rects.is_empty() {
                    let have_clean = g.clean_w == pt_w as u32
                        && g.clean_h == pt_h as u32
                        && g.clean_px.len() == need;
                    let mut fill = [236u8, 236, 236, 255];
                    if !have_clean {
                        let mut hist: HashMap<u32, u32> = HashMap::new();
                        let step_y = (ch / 16).max(1);
                        let start_y = 60.min(ch.saturating_sub(1));
                        let mut row = start_y;
                        while row < ch {
                            let mut col = 0usize;
                            while col < cw {
                                let covered = g.cover_rects.iter().any(|rc| {
                                    let (x, y) = ((col / d) as u32, (row / d) as u32);
                                    x >= rc.x0 && x < rc.x1 && y >= rc.y0 && y < rc.y1
                                });
                                if !covered {
                                    let off = (row * cw + col) * 4;
                                    let key = (scratch[off] as u32)
                                        | ((scratch[off + 1] as u32) << 8)
                                        | ((scratch[off + 2] as u32) << 16);
                                    *hist.entry(key).or_insert(0) += 1;
                                }
                                col += 4;
                            }
                            row += step_y;
                        }
                        if let Some((&best_key, _)) = hist.iter().max_by_key(|&(_, &cnt)| cnt) {
                            fill[0] = (best_key & 0xFF) as u8;
                            fill[1] = ((best_key >> 8) & 0xFF) as u8;
                            fill[2] = ((best_key >> 16) & 0xFF) as u8;
                        }
                    }
                    for rc in &g.cover_rects {
                        let x0 = (rc.x0 as usize * d).min(cw);
                        let x1 = (rc.x1 as usize * d).min(cw);
                        let y0 = (rc.y0 as usize * d).min(ch);
                        let y1 = (rc.y1 as usize * d).min(ch);
                        if x0 < x1 {
                            let span = (x1 - x0) * 4;
                            for row in y0..y1 {
                                let off = (row * cw + x0) * 4;
                                if have_clean {
                                    scratch[off..off + span]
                                        .copy_from_slice(&g.clean_px[off..off + span]);
                                } else {
                                    for px in scratch[off..off + span].as_chunks_mut::<4>().0 {
                                        px.copy_from_slice(&fill);
                                    }
                                }
                            }
                        }
                    }
                }

                // Keep the previous clean pixels until a later window list confirms this crop.
                if g.cache_allowed && !g.in_size_move && g.stack_changed_at.elapsed() >= Duration::from_millis(250)
                    && g.pending.begin()
                {
                    g.pending.pixels.resize(need, 0);
                    g.pending.pixels.copy_from_slice(scratch);
                }

                // Snapshot for WM_NCHITTEST pixel classifier
                let rows = caption_snapshot_rows(pt_h);
                g.last_crop_w = pt_w as u32;
                g.last_crop_h = rows as u32;
                snapshot_points(scratch, cw, d, pt_w, rows, &mut g.last_crop_px);

                // Detect yellow (minimize) and green (zoom) traffic-light centroids in top-left 110x56
                let scan_h = pt_h.min(CAPTION_HEIGHT);
                let scan_w = pt_w.min(110);
                let (mut yx, mut yy, mut yn) = (0i64, 0i64, 0i64);
                let (mut gx, mut gy, mut gn) = (0i64, 0i64, 0i64);
                for ry in 0..scan_h {
                    for rx in 0..scan_w {
                        let off = (ry * pt_w + rx) * 4;
                        let b = g.last_crop_px[off] as i32;
                        let gr = g.last_crop_px[off + 1] as i32;
                        let r = g.last_crop_px[off + 2] as i32;
                        if r > 220 && gr > 150 && gr < 215 && b < 110 {
                            yx += rx as i64;
                            yy += ry as i64;
                            yn += 1;
                        } else if gr > 160 && r < 130 && b < 130 {
                            gx += rx as i64;
                            gy += ry as i64;
                            gn += 1;
                        }
                    }
                }
                if yn > 25 {
                    g.traffic_min = Some(((yx / yn) as i32, (yy / yn) as i32));
                }
                if gn > 25 {
                    g.traffic_zoom = Some(((gx / gn) as i32, (gy / gn) as i32));
                }

                let sx = cw.saturating_sub(16);
                let sy = ch.saturating_sub(16);
                let off = (sy * cw + sx) * 4;
                let bg_col = if off + 3 < scratch.len() {
                    COLORREF(
                        (scratch[off + 2] as u32)
                            | ((scratch[off + 1] as u32) << 8)
                            | ((scratch[off] as u32) << 16),
                    )
                } else {
                    COLORREF(0x00ECECEC)
                };

                (cw as i32, ch as i32, d as i32, anchor_r, bg_col)
            } else {
                if g.pixels.is_empty() {
                    return false;
                }
                scratch.resize(g.pixels.len(), 0);
                scratch.copy_from_slice(&g.pixels);
                (g.px_w as i32, g.px_h as i32, g.density as i32, (false, false), COLORREF(0x00181818))
            }
        };

        let mut cr = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut cr) };
        let dst_w = (cr.right - cr.left).max(1);
        let dst_h = (cr.bottom - cr.top).max(1);

        // 1. Hardware D3D11 + DXGI Flip-Sequential + DirectComposition GPU path!
        if let Some(dev) = dcomp_dev {
            let corner = if !shared.is_seamless || zoomed {
                Corner::SQUARE
            } else {
                Corner::of(shared.macos, Surface::Window, density as u32, true)
            };
            apply_opaque_and_round_corners(scratch, src_w as usize, src_h as usize, corner);

            let (offset_x, offset_y, scale_x, scale_y) = if shared.is_seamless && !zoomed {
                // One point per window unit, never stretched (right-anchored on left-edge drags).
                // Windows then scales the window to its monitor, using every pixel macOS drew.
                let ox = if anchor_right {
                    (dst_w - src_w / density) as f32
                } else {
                    0.0
                };
                let oy = if anchor_bottom {
                    (dst_h - src_h / density) as f32
                } else {
                    0.0
                };
                (ox, oy, 1.0 / density as f32, 1.0 / density as f32)
            } else {
                // Uniform aspect-preserving scale (centered, razor-sharp 2x integer on 4K)
                let (ox, oy, vw, _vh) =
                    compute_viewport_rect(dst_w, dst_h, src_w as u32, src_h as u32);
                let scale = (vw / (src_w.max(1) as f64)) as f32;
                (ox as f32, oy as f32, scale, scale)
            };

            if dcomp_surf.is_none() {
                *dcomp_surf = dev.create_surface(hwnd, src_w as u32, src_h as u32);
            }
            if let Some(surf) = dcomp_surf.as_mut()
                && surf.present_bgra(
                    dev,
                    src_w as u32,
                    src_h as u32,
                    scratch,
                    offset_x,
                    offset_y,
                    scale_x,
                    scale_y,
                )
            {
                // Full desktop: opaque backdrop so letterbox bars (maximized / snapped)
                // are solid black instead of transparent holes in the window.
                if !shared.is_seamless {
                    surf.set_backdrop(dev, Some((dst_w as u32, dst_h as u32)));
                }
                return true;
            }
        }

        // 2. GDI fallback path (when --win-frame is used or hardware D3D11 is unavailable)
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: src_w,
                    biHeight: -src_h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let hdc = GetDC(Some(hwnd));
            if !hdc.is_invalid() {
                if shared.is_seamless && !zoomed && density == 1 {
                    let dst_x = if anchor_right { dst_w - src_w } else { 0 };
                    let dst_y = if anchor_bottom { dst_h - src_h } else { 0 };
                    let _ = SetDIBitsToDevice(
                        hdc,
                        dst_x,
                        dst_y,
                        src_w as u32,
                        src_h as u32,
                        0,
                        0,
                        0,
                        src_h as u32,
                        scratch.as_ptr() as *const _,
                        &bmi,
                        DIB_RGB_COLORS,
                    );
                    if dst_w > src_w || dst_h > src_h {
                        let brush = CreateSolidBrush(edge_bg);
                        if dst_x > 0 {
                            let r = RECT {
                                left: 0,
                                top: 0,
                                right: dst_x,
                                bottom: dst_h,
                            };
                            let _ = FillRect(hdc, &r, brush);
                        }
                        if dst_x + src_w < dst_w {
                            let r = RECT {
                                left: (dst_x + src_w).max(0),
                                top: 0,
                                right: dst_w,
                                bottom: dst_h,
                            };
                            let _ = FillRect(hdc, &r, brush);
                        }
                        if src_h < dst_h {
                            let r = RECT {
                                left: 0,
                                top: if anchor_bottom { 0 } else { src_h },
                                right: dst_w,
                                bottom: if anchor_bottom { dst_y } else { dst_h },
                            };
                            let _ = FillRect(hdc, &r, brush);
                        }
                        let _ = DeleteObject(brush.into());
                    }
                } else if dst_w == src_w && dst_h == src_h {
                    let _ = SetDIBitsToDevice(
                        hdc,
                        0,
                        0,
                        src_w as u32,
                        src_h as u32,
                        0,
                        0,
                        0,
                        src_h as u32,
                        scratch.as_ptr() as *const _,
                        &bmi,
                        DIB_RGB_COLORS,
                    );
                } else {
                    let _ = SetStretchBltMode(hdc, HALFTONE);
                    let _ = SetBrushOrgEx(hdc, 0, 0, None);
                    let (dst_w, dst_h) = if shared.is_seamless && !zoomed {
                        (src_w / density, src_h / density)
                    } else {
                        (dst_w, dst_h)
                    };
                    let _ = StretchDIBits(
                        hdc,
                        0,
                        0,
                        dst_w,
                        dst_h,
                        0,
                        0,
                        src_w,
                        src_h,
                        Some(scratch.as_ptr() as *const _),
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
                let _ = ReleaseDC(Some(hwnd), hdc);
            }
        }
        true
    }

    // 2. Native Win32 Windows on Foreground Thread
    static CLOSED_FLAG: AtomicBool = AtomicBool::new(false);
    static WINDOW_SHOWN_FLAG: AtomicBool = AtomicBool::new(false);
    static NEEDS_REPAINT: AtomicBool = AtomicBool::new(false);
    static NEEDS_FOCUS: AtomicBool = AtomicBool::new(false);
    // A focus request is on its way to macOS. The first click into a window that was just
    // activated waits for it: otherwise the click reaches macOS while another app's window is
    // still in front at that spot, and lands there instead.
    static FOCUS_PENDING: AtomicBool = AtomicBool::new(false);
    // Set by wnd_proc on WM_KILLFOCUS (a sent message, so it never reaches the PeekMessage
    // switch); the main loop then drops its local button/AltGr/drag state to match the
    // released inputs from `flush_held_inputs`.
    static FOCUS_LOST: AtomicBool = AtomicBool::new(false);
    static PROG_RESIZE_W: AtomicI32 = AtomicI32::new(0);
    static PROG_RESIZE_H: AtomicI32 = AtomicI32::new(0);
    static ACTIVE_VIEWER: Mutex<Option<Arc<ViewerShared>>> = Mutex::new(None);
    // Paint callback run from wnd_proc during modal size/move loops: (hwnd, resizing).
    type ModalPaintFn = Box<dyn Fn(HWND, bool) + Send>;
    static MODAL_PAINT_FN: Mutex<Option<ModalPaintFn>> = Mutex::new(None);
    // The app whose window place is remembered when the window goes (`open_on = "last"`).
    static REMEMBER_PLACE_OF: Mutex<Option<(std::path::PathBuf, String)>> = Mutex::new(None);

    CLOSED_FLAG.store(false, Ordering::SeqCst);
    WINDOW_SHOWN_FLAG.store(false, Ordering::SeqCst);
    NEEDS_REPAINT.store(false, Ordering::SeqCst);
    NEEDS_FOCUS.store(false, Ordering::SeqCst);
    FOCUS_PENDING.store(false, Ordering::SeqCst);
    FOCUS_LOST.store(false, Ordering::SeqCst);
    PROG_RESIZE_W.store(0, Ordering::SeqCst);
    PROG_RESIZE_H.store(0, Ordering::SeqCst);
    *ACTIVE_VIEWER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&shared));

    /// The windows that show a helper's bars, and the part of the macOS screen each one shows.
    static BARS: Mutex<Vec<(isize, CropRect)>> = Mutex::new(Vec::new());

    fn bar_source(hwnd: HWND) -> Option<CropRect> {
        BARS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|b| b.0 == hwnd.0 as isize).map(|b| b.1)
    }

    /// Pass the user's mouse on a helper's bar to macOS.
    fn bar_input(hwnd: HWND, source: CropRect, msg: u32, lparam: LPARAM) {
        // Not the helper's own pointer, which moves over the desktop below the bar.
        if unsafe { GetMessageExtraInfo() }.0 as usize == wsm_daemon::host_desktop::INPUT_MARK {
            return;
        }
        let Some(s) = ACTIVE_VIEWER.try_lock().ok().and_then(|g| g.as_ref().cloned()) else { return };
        let mut bounds = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut bounds) }.is_err() || bounds.right <= 0 || bounds.bottom <= 0 {
            return;
        }
        let (fw, fh) = unpack_dims(s.fb_dims.load(Ordering::Relaxed));
        // Past the edges while a button is held, so the bar can be dragged.
        let at = |start: u32, size: u32, v: i32, len: i32, max: u32| {
            (i64::from(start) + i64::from(v) * i64::from(size) / i64::from(len)).clamp(0, i64::from(max.max(1)) - 1) as u16
        };
        let x = at(source.x, source.w, i32::from(lparam.0 as i16), bounds.right, fw);
        let y = at(source.y, source.h, i32::from((lparam.0 >> 16) as i16), bounds.bottom, fh);
        let held = s.held_buttons.load(Ordering::Relaxed);
        let mask = match msg {
            WM_LBUTTONDOWN => held | 1,
            WM_LBUTTONUP => held & !1,
            WM_RBUTTONDOWN => held | 4,
            WM_RBUTTONUP => held & !4,
            _ => held,
        };
        if mask != held {
            s.held_buttons.store(mask, Ordering::Relaxed);
            unsafe {
                if mask == 0 {
                    let _ = ReleaseCapture();
                } else {
                    SetCapture(hwnd);
                }
            }
        }
        let _ = s.input_tx.send(InputEv::Bar { mask, x, y });
    }

    // Overlay window proc (non-activating topmost macOS menu bar strip & dropdown menu popups)
    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        std::panic::catch_unwind(|| unsafe {
            if matches!(msg, WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP)
                && let Some(source) = bar_source(hwnd)
            {
                bar_input(hwnd, source, msg, lparam);
                return LRESULT(0);
            }
            match msg {
                WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
                    let shared_opt = ACTIVE_VIEWER
                        .try_lock()
                        .ok()
                        .and_then(|g| g.as_ref().cloned());
                    if let Some(s) = shared_opt {
                        let origin = s
                            .overlay_origins
                            .lock()
                            .ok()
                            .and_then(|m| m.get(&(hwnd.0 as isize)).copied());
                        if let Some((source, is_menubar)) = origin {
                            let cx = (lparam.0 & 0xFFFF) as i16 as i32;
                            let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                            let mut bounds = RECT::default();
                            if GetClientRect(hwnd, &mut bounds).is_err() {
                                return LRESULT(0);
                            }
                            let Some((cx, cy)) = map_client_to_source(
                                PresentLayout::Stretch, cx, cy, bounds.right, bounds.bottom,
                                source.w, source.h, true,
                            ) else {
                                return LRESULT(0);
                            };
                            let Some((fw, fh)) = s
                                .fb
                                .lock()
                                .ok()
                                .filter(|g| g.menu_focus.allowed || matches!(msg, WM_LBUTTONUP | WM_RBUTTONUP))
                                .map(|g| (g.width as i32, g.height as i32))
                            else {
                                return LRESULT(0);
                            };
                            let gx = (source.x as i32 + cx).clamp(0, fw - 1) as u16;
                            let gy = (source.y as i32 + cy).clamp(0, fh - 1) as u16;
                            let mut mask = s.held_buttons.load(Ordering::Relaxed);
                            if msg == WM_LBUTTONDOWN {
                                mask |= 1;
                                if is_menubar && let Ok(mut t) = s.menubar_click_at.lock() {
                                    *t = Some(Instant::now());
                                }
                            } else if msg == WM_LBUTTONUP {
                                mask &= !1;
                            } else if msg == WM_RBUTTONDOWN {
                                mask |= 4;
                            } else if msg == WM_RBUTTONUP {
                                mask &= !4;
                            }
                            s.send_ptr(mask, gx, gy);
                        }
                    }
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        })
        .unwrap_or(LRESULT(0))
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        std::panic::catch_unwind(|| unsafe { wnd_proc_inner(hwnd, msg, wparam, lparam) })
            .unwrap_or(LRESULT(0))
    }

    unsafe fn wnd_proc_inner(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let shared_opt = ACTIVE_VIEWER
            .try_lock()
            .ok()
            .and_then(|g| g.as_ref().cloned());

        match msg {
            WM_GETMINMAXINFO => {
                if shared_opt.as_ref().map(|s| s.borderless).unwrap_or(false) && lparam.0 != 0 {
                    let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if unsafe { GetMonitorInfoW(mon, &mut mi).as_bool() } {
                        let work = mi.rcWork;
                        let mon_r = mi.rcMonitor;
                        mmi.ptMaxPosition.x = work.left - mon_r.left;
                        mmi.ptMaxPosition.y = work.top - mon_r.top;
                        mmi.ptMaxSize.x = work.right - work.left;
                        mmi.ptMaxSize.y = work.bottom - work.top;
                        mmi.ptMinTrackSize.x = 320;
                        mmi.ptMinTrackSize.y = 200;
                        if let Some(s) = &shared_opt
                            && s.is_seamless
                        {
                            // Always constrain the track size (maximize, snap, drag) to the
                            // guest display: wait briefly for the lock, then fall back to the
                            // lock-free dimensions with the default menu bar height.
                            let (gw, gh, mb_h) = match lock_within(&s.fb, UI_LOCK_BUDGET) {
                                Some(g) => (g.width, g.height, g.menubar_h),
                                None => {
                                    let (w, h) = unpack_dims(s.fb_dims.load(Ordering::Relaxed));
                                    (w, h, 25)
                                }
                            };
                            mmi.ptMaxTrackSize.x = (gw as i32).max(640);
                            mmi.ptMaxTrackSize.y = (gh.saturating_sub(mb_h) as i32).max(480);
                        }
                        return LRESULT(0);
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) != 0 {
                    NEEDS_FOCUS.store(true, Ordering::Relaxed);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_KILLFOCUS => {
                if let Some(s) = &shared_opt {
                    s.handoff_input.cancel();
                    s.copy_click.take();
                    s.flush_held_inputs();
                }
                FOCUS_LOST.store(true, Ordering::SeqCst);
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCCALCSIZE => {
                if shared_opt.as_ref().map(|s| s.borderless).unwrap_or(false) && wparam.0 != 0 {
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCHITTEST => {
                let Some(s) = &shared_opt else {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                };
                if !s.borderless {
                    return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                }

                let sx = (lparam.0 & 0xFFFF) as i16 as i32;
                let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut pt = POINT { x: sx, y: sy };
                let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
                let mut cr = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut cr) };
                let cw = (cr.right - cr.left).max(1);
                let ch = (cr.bottom - cr.top).max(1);
                let zoomed = unsafe { IsZoomed(hwnd).as_bool() };

                if !zoomed {
                    // All 8 edges resize. The top band is only a few pixels, so the macOS menu bar
                    // (`wsm view`) and an app's title bar stay clickable.
                    let hit = if s.is_seamless { seamless_resize_hit } else { desktop_resize_hit };
                    if let Some(edge) = hit(pt.x, pt.y, cw, ch) {
                        let ht = match edge {
                            ResizeEdge::Left => HTLEFT,
                            ResizeEdge::Right => HTRIGHT,
                            ResizeEdge::Top => HTTOP,
                            ResizeEdge::TopLeft => HTTOPLEFT,
                            ResizeEdge::TopRight => HTTOPRIGHT,
                            ResizeEdge::Bottom => HTBOTTOM,
                            ResizeEdge::BottomLeft => HTBOTTOMLEFT,
                            ResizeEdge::BottomRight => HTBOTTOMRIGHT,
                        };
                        return LRESULT(ht as isize);
                    }
                }

                // Desktop letterbox bars (maximized / snapped to a different aspect ratio):
                // they show the opaque backdrop, so treat them as window caption for moving
                // instead of clamping the pointer onto the macOS screen edge.
                if !s.is_seamless && s.use_dcomp {
                    let (fw, fh) = unpack_dims(s.fb_dims.load(Ordering::Relaxed));
                    if map_client_to_source(PresentLayout::Fit, pt.x, pt.y, cw, ch, fw, fh, false)
                        .is_none()
                    {
                        return LRESULT(HTCAPTION as isize);
                    }
                }

                let alt_down =
                    unsafe { (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
                if alt_down && !zoomed {
                    return LRESULT(HTCAPTION as isize);
                }

                if s.is_seamless {
                    if let Some((_, _, rx, ry)) = s.map_client_point(hwnd, pt.x, pt.y, false) {
                        let ht = s.hit_caption(rx, ry);
                        if ht != 0 {
                            return LRESULT(ht as isize);
                        }
                    }
                    return LRESULT(HTCLIENT as isize);
                }

                // Full desktop viewer: only EMPTY stretches of the macOS menu bar (no menu
                // titles, status items, clock) act as a drag handle for the host window. Every
                // pixel with content stays HTCLIENT so macOS receives the click, and a plain
                // click (no drag) on an empty stretch is still replayed to macOS by the
                // WM_NCLBUTTONDOWN handler.
                // The desktop viewer never crops, so map lock-free from `fb_dims` and only touch
                // the framebuffer lock for points inside the menu bar strip.
                let (fw, fh) = unpack_dims(s.fb_dims.load(Ordering::Relaxed));
                let layout = present_layout(s.use_dcomp, false, zoomed, (false, false), (cw, ch), (fw as i32, fh as i32));
                if let Some((gx, gy)) =
                    map_client_to_source(layout, pt.x, pt.y, cw, ch, fw, fh, false)
                    && gy < DESKTOP_MENUBAR_SRC_H
                    && let Some(g) = lock_within(&s.fb, UI_LOCK_BUDGET)
                    && desktop_menubar_is_empty(&g.pixels, (g.width, g.height), g.density, gx, gy)
                {
                    return LRESULT(HTCAPTION as isize);
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_SETCURSOR => {
                // Borderless WS_POPUP windows omit WS_THICKFRAME at rest, so DefWindowProcW
                // leaves the arrow cursor on resize edges unless we set the native resize cursor.
                let ht = (lparam.0 & 0xFFFF) as u32;
                let cur_id = match ht {
                    HTLEFT | HTRIGHT => Some(IDC_SIZEWE),
                    HTTOP | HTBOTTOM => Some(IDC_SIZENS),
                    HTTOPLEFT | HTBOTTOMRIGHT => Some(IDC_SIZENWSE),
                    HTTOPRIGHT | HTBOTTOMLEFT => Some(IDC_SIZENESW),
                    _ => None,
                };
                if let Some(id) = cur_id
                    && let Ok(cur) = unsafe { LoadCursorW(None, id) }
                {
                    unsafe { SetCursor(Some(cur)) };
                    return LRESULT(1);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCMOUSEMOVE => {
                // Pre-hover the matching macOS window edge BEFORE the user clicks down so macOS
                // WindowServer immediately enters resize-border mode with zero lag/resistance!
                let ht = wparam.0 as u32;
                // Desktop viewer: keep macOS hover tracking alive over empty menu bar
                // stretches (open-menu tracking, auto-hidden menu bar reveal).
                if ht == HTCAPTION
                    && let Some(s) = shared_opt.as_ref().filter(|s| s.borderless && !s.is_seamless)
                {
                    let mut cpt = POINT {
                        x: (lparam.0 & 0xFFFF) as i16 as i32,
                        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                    };
                    let _ = unsafe { ScreenToClient(hwnd, &mut cpt) };
                    if let Some((gx, gy, _, _)) = s.map_client_point(hwnd, cpt.x, cpt.y, false) {
                        s.send_ptr(0, gx, gy);
                    }
                }
                if (ht == HTLEFT
                    || ht == HTRIGHT
                    || ht == HTTOP
                    || ht == HTTOPLEFT
                    || ht == HTTOPRIGHT
                    || ht == HTBOTTOM
                    || ht == HTBOTTOMLEFT
                    || ht == HTBOTTOMRIGHT)
                    && let Some(s) = &shared_opt
                    && s.is_seamless
                {
                    let hover_pt = if let Ok(mut g) = s.fb.try_lock() {
                        if !g.in_size_move
                            && g.last_nc_hover_at.elapsed() >= Duration::from_millis(40)
                        {
                            g.last_nc_hover_at = Instant::now();
                            g.crop.map(|c| {
                                // The hit-test codes are the WMSZ ones plus 9.
                                let (gx, gy) = ResizeEdge::from_wmsz(ht - 9)
                                    .unwrap_or(ResizeEdge::Left)
                                    .grab_point(c);
                                (
                                    gx.clamp(0, g.width as i32 - 1) as u16,
                                    gy.clamp(25, g.height as i32 - 1) as u16,
                                )
                            })
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some((gx, gy)) = hover_pt {
                        s.send_ptr(0, gx, gy);
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCLBUTTONDOWN => {
                let ht = wparam.0 as u32;
                if ht == HTCLOSE {
                    CLOSED_FLAG.store(true, Ordering::SeqCst);
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return LRESULT(0);
                }
                if ht == HTMINBUTTON {
                    let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
                    return LRESULT(0);
                }
                if ht == HTMAXBUTTON {
                    let cmd = if unsafe { IsZoomed(hwnd).as_bool() } {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    };
                    let _ = unsafe { ShowWindow(hwnd, cmd) };
                    return LRESULT(0);
                }
                if ht == HTLEFT
                    || ht == HTRIGHT
                    || ht == HTTOP
                    || ht == HTTOPLEFT
                    || ht == HTTOPRIGHT
                    || ht == HTBOTTOM
                    || ht == HTBOTTOMLEFT
                    || ht == HTBOTTOMRIGHT
                {
                    // Enable WS_THICKFRAME strictly for the duration of the native SC_SIZE loop
                    // (without SWP_FRAMECHANGED so DWM never flashes a border), then strip it again
                    // so normal window drags never trigger tall 4K Aero Snap transparent voids.
                    let prev_style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
                    let added_thick = (prev_style & WS_THICKFRAME.0 as i32) == 0;
                    if added_thick {
                        unsafe {
                            SetWindowLongW(hwnd, GWL_STYLE, prev_style | WS_THICKFRAME.0 as i32);
                        }
                    }
                    let _ = unsafe {
                        SendMessageW(
                            hwnd,
                            WM_SYSCOMMAND,
                            Some(WPARAM(SC_SIZE as usize + (ht as usize - 9))),
                            Some(lparam),
                        )
                    };
                    if added_thick {
                        unsafe {
                            SetWindowLongW(hwnd, GWL_STYLE, prev_style);
                        }
                    }
                    return LRESULT(0);
                }
                if ht == HTCAPTION
                    && let Some(s) = &shared_opt
                {
                    // Seamless titlebars and the desktop viewer's empty menu bar stretches
                    // (both borderless) share this handler, so a plain click there always
                    // still reaches macOS. Letterbox bars map to no guest point: no replay.
                    if s.borderless || s.is_seamless {
                        // Zero-macOS-drag HTCAPTION handler:
                        // NEVER send LBUTTONDOWN to macOS before DragDetect decides!
                        // - Drag: macOS receives ZERO pointer events; Windows moves natively!
                        // - Pure click (< 4px): replay crisp click (down + up) to macOS!
                        let pt = POINT {
                            x: (lparam.0 & 0xFFFF) as i16 as i32,
                            y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                        };
                        let dragged = unsafe { DragDetect(hwnd, pt).as_bool() };
                        let still_down = primary_down();
                        if dragged && still_down {
                            // Borderless WS_POPUP windows need explicit restore when dragging
                            // from a maximized state (like native Aero drag-to-unmaximize).
                            if unsafe { IsZoomed(hwnd).as_bool() } {
                                let mut cur = POINT::default();
                                let _ = unsafe { GetCursorPos(&mut cur) };
                                let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
                                let mut wr = RECT::default();
                                let _ = unsafe { GetWindowRect(hwnd, &mut wr) };
                                let rw = (wr.right - wr.left).max(320);
                                let nx = cur.x - rw / 2;
                                let ny = (cur.y - 18).max(0);
                                let _ = unsafe {
                                    SetWindowPos(
                                        hwnd,
                                        None,
                                        nx,
                                        ny,
                                        0,
                                        0,
                                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                                    )
                                };
                                let _ = unsafe {
                                    SendMessageW(
                                        hwnd,
                                        WM_SYSCOMMAND,
                                        Some(WPARAM(0xF012)),
                                        Some(LPARAM(0)),
                                    )
                                };
                                return LRESULT(0);
                            }
                            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                        }
                        let mut cpt = pt;
                        let _ = unsafe { ScreenToClient(hwnd, &mut cpt) };
                        if let Some((gx, gy, _, _)) = s.map_client_point(hwnd, cpt.x, cpt.y, true) {
                            s.send_ptr(1, gx, gy);
                            s.send_ptr(0, gx, gy);
                        }
                        return LRESULT(0);
                    }
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCLBUTTONUP => {
                let ht = wparam.0 as u32;
                if ht == HTCLOSE || ht == HTMINBUTTON || ht == HTMAXBUTTON {
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_NCLBUTTONDBLCLK => {
                if wparam.0 == HTCAPTION as usize {
                    let cmd = if unsafe { IsZoomed(hwnd).as_bool() } {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    };
                    let _ = unsafe { ShowWindow(hwnd, cmd) };
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_ENTERSIZEMOVE => {
                let mut cr = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut cr) };
                let cw = (cr.right - cr.left).max(1);
                let ch = (cr.bottom - cr.top).max(1);
                if let Some(s) = &shared_opt
                    && let Ok(mut g) = s.fb.lock()
                {
                    g.in_size_move = true;
                    g.pre_move_size = (cw, ch);
                }
                let _ = unsafe { SetTimer(Some(hwnd), 1, 16, None) };
                LRESULT(0)
            }
            WM_SIZING => {
                if let Some(s) = &shared_opt {
                    if s.is_seamless && lparam.0 != 0 {
                        let r = unsafe { &*(lparam.0 as *const RECT) };
                        let edge = wparam.0 as i32;
                        if let Some(dragged) = ResizeEdge::from_wmsz(edge as u32) {
                            let new_w = (r.right - r.left).max(160);
                            let new_h = (r.bottom - r.top).max(120);
                            let mut phase0_grab: Option<(u16, u16)> = None;
                            let mut drag_target: Option<(u16, u16)> = None;

                            if let Ok(mut g) = s.fb.lock() {
                                g.anchor_right = dragged.is_left();
                                g.anchor_bottom = dragged.is_top();
                                if g.sizing_edge == 0
                                    && let Some(c) = g.crop
                                {
                                    let mut wr = RECT::default();
                                    let _ = unsafe { GetWindowRect(hwnd, &mut wr) };
                                    let cur_w = (wr.right - wr.left).max(1);
                                    let cur_h = (wr.bottom - wr.top).max(1);
                                    g.sizing_edge = edge;
                                    g.resize_start_crop = Some(c);
                                    g.resize_start_win = (cur_w, cur_h);
                                    let (gx, gy) = dragged.grab_point(c);
                                    let gxu = gx.clamp(0, g.width as i32 - 1) as u16;
                                    let gyu = gy.clamp(25, g.height as i32 - 1) as u16;
                                    phase0_grab = Some((gxu, gyu));
                                }
                                if let Some(sc) = g.resize_start_crop {
                                    let dw = new_w - g.resize_start_win.0;
                                    let dh = new_h - g.resize_start_win.1;
                                    let (tx, ty) = dragged.drag_point(sc, dw, dh);
                                    let txu = tx.clamp(0, g.width as i32 - 1) as u16;
                                    let tyu = ty.clamp(25, g.height as i32 - 1) as u16;
                                    g.resize_last_ptr = (txu, tyu);
                                    drag_target = Some((txu, tyu));
                                }
                            }

                            if let Some((gx, gy)) = phase0_grab {
                                // WM_NCMOUSEMOVE already pre-hovered the edge, so only a tiny 15ms
                                // settle is needed before pressing down (eliminates drag lag/resistance).
                                s.send_ptr(0, gx, gy);
                                let _ = s.input_tx.send(InputEv::DelayMs(15));
                                s.send_ptr(1, gx, gy);
                            }
                            if let Some((tx, ty)) = drag_target {
                                s.send_ptr(1, tx, ty);
                            }
                        }
                    } else if !s.is_seamless && s.borderless && lparam.0 != 0 {
                        // Lock-free dims: never skip the aspect lock because the VNC reader
                        // thread happens to hold the framebuffer mutex.
                        let (fw, fh) = unpack_dims(s.fb_dims.load(Ordering::Relaxed));
                        if fw > 0 && fh > 0 {
                            let edge = wparam.0 as u32;
                            let r = unsafe { &mut *(lparam.0 as *mut RECT) };
                            let locked = compute_aspect_locked_rect(
                                edge,
                                (r.left, r.top, r.right, r.bottom),
                                fw,
                                fh,
                                320,
                                200,
                            );
                            // Stay within the max tracking size (the WM_GETMINMAXINFO default
                            // for desktop mode) so Windows never clamps just one axis afterwards.
                            let (max_w, max_h) = unsafe {
                                (GetSystemMetrics(SM_CXMAXTRACK), GetSystemMetrics(SM_CYMAXTRACK))
                            };
                            let (nl, nt, nr, nb) =
                                fit_aspect_rect_within(edge, locked, fw, fh, max_w, max_h);
                            r.left = nl;
                            r.top = nt;
                            r.right = nr;
                            r.bottom = nb;
                        }
                    }
                }
                if let Ok(guard) = MODAL_PAINT_FN.try_lock()
                    && let Some(paint) = guard.as_ref()
                {
                    paint(hwnd, true);
                }
                LRESULT(1)
            }
            WM_EXITSIZEMOVE => {
                let _ = unsafe { KillTimer(Some(hwnd), 1) };
                let mut cr = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut cr) };
                let target_w = (cr.right - cr.left).max(160);
                let target_h = (cr.bottom - cr.top).max(120);
                if let Some(s) = &shared_opt {
                    let (release_pt, aero_snapped) = if let Ok(mut g) = s.fb.lock() {
                        g.in_size_move = false;
                        g.anchor_right = false;
                        g.anchor_bottom = false;
                        if g.sizing_edge != 0 {
                            g.sizing_edge = 0;
                            g.resize_start_crop = None;
                            g.resize_target_win = Some((target_w, target_h));
                            g.resize_ended_at = Some(Instant::now());
                            (Some(g.resize_last_ptr), false)
                        } else {
                            // Window was moved (not edge-resized): if Windows Aero Snap / drag-maximize
                            // changed the client dimensions, sync macOS to the snapped size!
                            let snapped = (target_w - g.pre_move_size.0).abs() > 4
                                || (target_h - g.pre_move_size.1).abs() > 4;
                            (None, snapped)
                        }
                    } else {
                        (None, false)
                    };
                    if let Some((rx, ry)) = release_pt {
                        s.send_ptr(0, rx, ry);
                    }
                    if aero_snapped {
                        PROG_RESIZE_W.store(target_w, Ordering::SeqCst);
                        PROG_RESIZE_H.store(target_h, Ordering::SeqCst);
                    }
                }
                NEEDS_REPAINT.store(true, Ordering::Relaxed);
                LRESULT(0)
            }
            WM_SIZE => {
                if WINDOW_SHOWN_FLAG.load(Ordering::Relaxed) && (wparam.0 == 0 || wparam.0 == 2) {
                    let nw = (lparam.0 & 0xFFFF) as i32;
                    let nh = ((lparam.0 >> 16) & 0xFFFF) as i32;
                    if nw > 100 && nh > 80 {
                        let in_drag = shared_opt
                            .as_ref()
                            .and_then(|s| lock_within(&s.fb, UI_LOCK_BUDGET))
                            .map(|g| g.in_size_move || g.sizing_edge != 0)
                            .unwrap_or(false);
                        if !in_drag {
                            PROG_RESIZE_W.store(nw, Ordering::SeqCst);
                            PROG_RESIZE_H.store(nh, Ordering::SeqCst);
                        }
                        if let Ok(guard) = MODAL_PAINT_FN.try_lock()
                            && let Some(paint) = guard.as_ref()
                        {
                            paint(hwnd, true);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if let Ok(guard) = MODAL_PAINT_FN.try_lock()
                    && let Some(paint) = guard.as_ref()
                {
                    paint(hwnd, false);
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                NEEDS_REPAINT.store(true, Ordering::Relaxed);
                LRESULT(0)
            }
            WM_SYSCOMMAND => {
                if (wparam.0 & 0xFFF0) == (SC_CLOSE as usize) {
                    CLOSED_FLAG.store(true, Ordering::SeqCst);
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return LRESULT(0);
                }
                // Alt / Alt+key is Option for macOS: never enter Win32 menu mode (which would
                // swallow the next keystroke and beep on unknown mnemonics).
                if (wparam.0 & 0xFFF0) == (SC_KEYMENU as usize) {
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CLOSE => {
                CLOSED_FLAG.store(true, Ordering::SeqCst);
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                CLOSED_FLAG.store(true, Ordering::SeqCst);
                if let Some((dir, app)) = REMEMBER_PLACE_OF.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    crate::place::remember_window(hwnd, &dir, &app);
                }
                let _ = unsafe { KillTimer(Some(hwnd), 1) };
                wsm_integration::win_shell::clear_window_app_identity(hwnd);
                if let Some(s) = &shared_opt {
                    use windows::Win32::UI::WindowsAndMessaging::RemovePropW;
                    let _ = unsafe { RemovePropW(hwnd, &s.order_property) };
                    s.flush_held_inputs();
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    // Distinct Windows 11 AppUserModelID per macOS app (the same one its Start Menu shortcut
    // carries, so both share a taskbar button).
    let app_model_id = if let Some(app_name) = &opts.seamless_app {
        wsm_integration::shortcuts::app_user_model_id(app_name)
    } else {
        "Orchard.macOS.Desktop".to_string()
    };
    unsafe {
        let aumid = HSTRING::from(app_model_id.as_str());
        let _ = SetCurrentProcessExplicitAppUserModelID(&aumid);
    }

    let fetched_icon = match (&opts.seamless_app, &agent) {
        (Some(app_name), Some(ag)) => ag.get_app_icon_bgra(app_name, 64),
        (None, Some(ag)) => ag
            .get_app_icon_bgra("Finder", 64)
            .or_else(|| ag.get_app_icon_bgra("/System/Library/CoreServices/Finder.app", 64)),
        _ => None,
    };

    // Cache the app's icon as .ico: a pinned taskbar button (RelaunchIconResource) and the Start
    // Menu shortcut show it.
    if let (Some(app_name), Some((sz, pixels))) = (&opts.seamless_app, &fetched_icon) {
        let ico = wsm_integration::shortcuts::app_icon_ico_path(app_name);
        let _ = crate::agent_client::write_bgra_as_ico(*sz, pixels, &ico);
    }

    let app_icon = unsafe {
        let (size, bgra) = if let Some((sz, pixels)) = fetched_icon {
            (sz as usize, pixels)
        } else {
            let size = 32usize;
            let mut bgra = vec![0u8; size * size * 4];
            for y in 0..size {
                for x in 0..size {
                    let idx = (y * size + x) * 4;
                    let dx = (x as f32 - 15.5).abs();
                    let dy = (y as f32 - 15.5).abs();
                    let corner = (dx - 10.0).max(0.0).hypot((dy - 10.0).max(0.0));
                    if corner <= 5.5 {
                        let t = y as f32 / size as f32;
                        let r = (36.0 + t * 24.0) as u8;
                        let g = (44.0 + t * 32.0) as u8;
                        let b = (78.0 + t * 72.0) as u8;
                        bgra[idx..idx + 4].copy_from_slice(&[b, g, r, 0xFF]);
                    }
                }
            }
            (size, bgra)
        };
        let color_bmp =
            CreateBitmap(size as i32, size as i32, 1, 32, Some(bgra.as_ptr() as *const _));
        let mask_bits = vec![0u8; (size * size) / 8];
        let mask_bmp =
            CreateBitmap(size as i32, size as i32, 1, 1, Some(mask_bits.as_ptr() as *const _));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color_bmp.into());
        let _ = DeleteObject(mask_bmp.into());
        icon
    };

    crate::launch_notice::opened();
    let class_str = if let Some(app_name) = &opts.seamless_app {
        let clean: String = app_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        format!("OrchardMacOsApp_{clean}")
    } else {
        "OrchardMacOsNativeViewer".to_string()
    };
    let class_name = HSTRING::from(class_str.as_str());
    let overlay_class = HSTRING::from("OrchardMacOsMenuOverlay");
    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hIcon: app_icon.unwrap_or_default(),
            hCursor: cursor,
            lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let ovc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: windows::core::PCWSTR(overlay_class.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&ovc);
    }

    let title_h = HSTRING::from(opts.title.as_str());
    // Match mxhm11cr/WSM: omit WS_THICKFRAME on WS_EX_NOREDIRECTIONBITMAP borderless popups
    // (our WM_NCHITTEST + SC_SIZE handles edge resizing directly without DWM frame glitches
    // or tall Aero Snap transparent voids on 4K displays).
    let style = if opts.windows_frame {
        WS_OVERLAPPEDWINDOW
    } else if use_dcomp && is_seamless {
        WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX
    } else {
        // The full desktop viewer keeps WS_THICKFRAME at rest so Win+Arrow / Aero Snap work.
        // WM_NCCALCSIZE returns 0 (no non-client area) and DWM border color is NONE, so no
        // frame is drawn; letterbox bars from snapping are filled by the DComp backdrop.
        WS_POPUP | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX
    };
    let ex_style = if use_dcomp {
        WS_EX_NOREDIRECTIONBITMAP
    } else {
        WINDOW_EX_STYLE(0)
    };
    let config = viewer_config();
    let native_keys = config.compositor.keyboard_remap == wsm_core::KeyboardRemapMode::Native;
    let place_name = opts.seamless_app.clone().unwrap_or_else(|| "macOS desktop".into());
    let (monitor, monitor_dpi) = crate::place::monitor_for(&config, Some(&place_name));
    let (screen_w, screen_h) = (monitor.2 - monitor.0, monitor.3 - monitor.1);
    let (win_w, win_h) = if let Some(c) = init_crop_rect {
        (
            (c.w as i32).clamp(240, (screen_w - 40).max(240)),
            (c.h as i32).clamp(160, (screen_h - 40).max(160)),
        )
    } else {
        // As large as a Windows app of that size would be on this monitor, if it fits.
        compute_desktop_initial_size(init_w * monitor_dpi / 96, init_h * monitor_dpi / 96, screen_w, screen_h)
    };
    let (win_x, win_y) = crate::place::centered(monitor, (win_w, win_h));

    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            &class_name,
            &title_h,
            style,
            win_x,
            win_y,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }?;
    if config.compositor.open_on == wsm_core::config::OpenOn::Last && !is_child_viewer {
        *REMEMBER_PLACE_OF.lock().unwrap_or_else(|e| e.into_inner()) = Some((config.data_dir(), place_name));
    }
    let _mac_keys = if native_keys { crate::mac_keys::take(hwnd) } else { None };
    // Taskbar identity: pinning this window pins `wsm run <App>` with the app's name and icon,
    // and the window groups with the app's Start Menu shortcut.
    if let Some(app_name) = &opts.seamless_app {
        use wsm_integration::shortcuts::{app_icon_ico_path, app_relaunch_command, app_shortcut_label};
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("wsm.exe"));
        let ico = app_icon_ico_path(app_name);
        let icon_resource = format!("{},0", if ico.is_file() { ico.display() } else { exe.display() });
        // Best effort: without it the window still works, it just pins as wsm.exe.
        let _ = wsm_integration::win_shell::set_window_app_identity(
            hwnd,
            &app_model_id,
            &app_relaunch_command(&exe, app_name),
            &format!("{} (macOS)", app_shortcut_label(app_name)),
            &icon_resource,
        );
    }
    unsafe {
        // macOS has its own input sources. A Windows input method (Pinyin, Japanese, Korean) would
        // swallow every key as VK_PROCESSKEY before it reaches macOS.
        windows::Win32::UI::Input::Ime::ImmAssociateContext(hwnd, windows::Win32::UI::Input::Ime::HIMC::default());
        DragAcceptFiles(hwnd, true);
        if let Some(ic) = app_icon {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(ic.0 as isize)),
            );
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(ic.0 as isize)),
            );
        }
        if use_dcomp {
            // WSM DirectComposition pattern: corners come from our premultiplied-alpha pixels,
            // so disable Windows' own hard frame rounding and border line.
            let pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            let border_none: u32 = 0xFFFFFFFE; // DWMWA_COLOR_NONE
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border_none as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            );
        } else {
            let pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
        }
    }

    // Wrap DCompDevice + main DCompSurface in a thread-safe holder so both the main loop and
    // modal WM_SIZING / WM_TIMER callbacks present through the exact same GPU swap chain!
    struct MainPresenter {
        dev: Option<DCompDevice>,
        main_surf: Option<DCompSurface>,
        scratch: Vec<u8>,
    }
    // SAFETY: D3D11 device has SetMultithreadProtected(true) and presentation only occurs on the Win32 thread.
    unsafe impl Send for MainPresenter {}

    let main_presenter = Arc::new(Mutex::new(MainPresenter {
        dev: dcomp_dev,
        main_surf: None,
        scratch: Vec::new(),
    }));
    {
        let pres_modal = Arc::clone(&main_presenter);
        let shared_modal = Arc::clone(&shared);
        *MODAL_PAINT_FN.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(Box::new(move |h: HWND, force: bool| {
                if let Ok(mut p) = pres_modal.try_lock() {
                    let MainPresenter {
                        dev,
                        main_surf,
                        scratch,
                    } = &mut *p;
                    blit_viewer_frame(h, &shared_modal, dev.as_ref(), main_surf, scratch, force);
                }
            }));
    }

    /// The window in front belongs to a `wsm` process, so to a macOS app.
    fn foreground_is_orchard() -> bool {
        let mut class = [0u16; 64];
        let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(GetForegroundWindow(), &mut class) };
        String::from_utf16_lossy(&class[..n.max(0) as usize]).starts_with("Orchard")
    }

    let host_desktop_port = viewer_config().daemon.host_desktop_port();
    // Dedicated non-blocking programmatic resize (Maximize/Restore/Snap) & focus worker
    enum AgentAction {
        Resize(u32, u32),
        Focus,
        ShowHostDesktop,
    }
    let (agent_tx, agent_rx) = unbounded::<AgentAction>();
    // Detached windows need their guest app's menu bar too. Only the primary
    // viewer may resize the app's main window.
    let focus_waits = opts.seamless_app.is_some() && agent.is_some();
    if let (Some(app_name), Some(ag)) = (opts.seamless_app.clone(), agent.clone()) {
        let app_hwnd = hwnd.0 as isize;
        let fb_act = Arc::clone(&fb);
        let frame_tx_act = frame_tx.clone();
        std::thread::spawn(move || {
            while let Ok(first) = agent_rx.recv() {
                if fb_act.lock().unwrap_or_else(|e| e.into_inner()).closed {
                    break;
                }
                let mut latest_resize: Option<(u32, u32)> = None;
                let mut want_focus = false;
                let mut show_host = false;
                let mut handle_ev = |ev: AgentAction| match ev {
                    AgentAction::Resize(w, h) => latest_resize = Some((w, h)),
                    AgentAction::Focus => want_focus = true,
                    AgentAction::ShowHostDesktop => show_host = true,
                };
                handle_ev(first);
                while let Ok(more) = agent_rx.try_recv() {
                    handle_ev(more);
                }
                if show_host && !want_focus {
                    // Let a menu, sheet or helper window of a macOS app take over first.
                    std::thread::sleep(Duration::from_millis(400));
                    if !foreground_is_orchard() && wsm_daemon::host_desktop::is_shared(host_desktop_port) {
                        PARKED.store(true, Ordering::SeqCst);
                        crate::host_desktop::switch_space(&ag, None);
                    }
                }
                // A resize can delay this request past an Alt+Tab to another application.
                if want_focus && unsafe { GetForegroundWindow() }.0 as isize == app_hwnd {
                    if PARKED.load(Ordering::SeqCst) {
                        crate::host_desktop::switch_space(&ag, Some(&app_name));
                    }
                    let _ = ag.focus_app(&app_name);
                    // macOS raises the app's windows just after activation returns.
                    std::thread::sleep(Duration::from_millis(60));
                }
                if want_focus {
                    FOCUS_PENDING.store(false, Ordering::SeqCst);
                }
                if let Some((rw, rh)) = latest_resize
                    && !is_child_viewer
                    && let Ok(Some(win)) = ag.resize_window(&app_name, rw, rh)
                {
                    let mut g = fb_act.lock().unwrap_or_else(|e| e.into_inner());
                    let fw = g.width;
                    let fh = g.height;
                    g.crop = Some(CropRect {
                        x: (win.x.max(0) as u32).min(fw.saturating_sub(1)),
                        y: (win.y.max(0) as u32).min(fh.saturating_sub(1)),
                        w: win.w.max(120).min(fw),
                        h: win.h.max(80).min(fh),
                    });
                    g.dirty = true;
                    let _ = frame_tx_act.send(false);
                }
            }
        });
    }

    hide_from_host_desktop(host_desktop_port, agent.clone().filter(|_| !is_seamless));
    let helper_sharing = opts.seamless_app.as_deref().filter(|_| !is_child_viewer && agent.is_some()).and_then(|app| {
        let notice_hwnd = hwnd.0 as isize;
        let name = app.to_string();
        crate::host_desktop::HelperSharing::start(app, viewer_config(), move |helper| {
            sharing_notice(notice_hwnd, helper.map(|h| (h, name.as_str())));
        })
    });

    if helper_sharing.is_some() {
        let fb_bars = Arc::clone(&fb);
        std::thread::spawn(move || {
            let mut display: Option<wsm_daemon::host_desktop::MainDisplay> = None;
            let mut finder = crate::helper_bar::Finder::default();
            loop {
                std::thread::sleep(Duration::from_millis(if display.is_some() { 120 } else { 300 }));
                let (panels, density, screen, guest) = {
                    let mut g = fb_bars.lock().unwrap_or_else(|e| e.into_inner());
                    if g.closed {
                        return;
                    }
                    let Some(area) = crate::helper_bar::Finder::area(&g.helper_panels) else {
                        g.helper_bars.clear();
                        drop(g);
                        finder = Default::default();
                        // Read the display's size again next time.
                        display = None;
                        continue;
                    };
                    let (d, stride) = (g.density as usize, g.px_w as usize);
                    let (x, w) = (area.x as usize * d, area.w as usize * d);
                    let rows = area.y as usize * d..(area.y + area.h) as usize * d;
                    let px: Vec<u8> = rows
                        .filter_map(|y| g.pixels.get((y * stride + x) * 4..(y * stride + x + w) * 4))
                        .flatten()
                        .copied()
                        .collect();
                    (g.helper_panels.clone(), g.density, (g.width, g.height), (px, w))
                };
                if display.is_none() {
                    display = wsm_daemon::host_desktop::MainDisplay::new().ok();
                }
                let (Some(shot), Some(area)) = (display.as_mut(), crate::helper_bar::Finder::area(&panels)) else { continue };
                let (dw, dh) = (shot.size().0 as i32, shot.size().1 as i32);
                let fit = crate::helper_bar::Fit::new(screen, (dw as u32, dh as u32));
                let (l, t, r, b) = fit.to_host(area);
                let part = (l.clamp(0, dw), t.clamp(0, dh), r.clamp(0, dw), b.clamp(0, dh));
                let (w, h) = ((part.2 - part.0) as usize, (part.3 - part.1) as usize);
                let Ok(host) = shot.part(part.0 as usize, part.1 as usize, w, h) else { continue };
                let picture = |px, w| crate::helper_bar::Picture { px, w };
                let bars = finder.observe(&panels, density, &picture(&guest.0, guest.1), fit, part, &picture(&host, w));
                fb_bars.lock().unwrap_or_else(|e| e.into_inner()).helper_bars = bars;
            }
        });
    }

    // Shared two-way Windows <-> macOS text clipboard state: (last_win_seq, last_mac_count, last_text)
    let clip_sync: Arc<Mutex<(u32, i64, String)>> = Arc::new(Mutex::new((0, -1, String::new())));

    // Background two-way Windows <-> macOS clipboard sync (text every 350ms + exported files every 3s)
    let clipboard_config = viewer_config();
    let clipboard_enabled = clipboard_config.compositor.clipboard_sync;
    if clipboard_enabled && !is_child_viewer && let Some(ag_exp) = agent.clone() {
        let fb_exp = Arc::clone(&fb);
        let clip_bg = Arc::clone(&clip_sync);
        let viewer_handle = hwnd.0 as isize;
        let copy_source = tracked_owner.as_deref()
            .filter(|owner| matches!(*owner, "ChatGPT" | "Codex"))
            .map(|_| (hwnd.0 as isize, Arc::clone(&shared), clipboard_config));
        std::thread::spawn(move || {
            // Initial handshake: seed macOS clipboard if Windows has text, otherwise record baseline
            let mut init_win_seq = windows_clipboard_seq();
            let init_clip = peek_windows_clipboard();
            if init_clip == HostClip::Busy {
                init_win_seq = 0; // the loop below reads it
            }
            if let HostClip::Text(wtxt) = init_clip {
                if !wtxt.is_empty()
                    && let Ok(mc) = ag_exp.set_clipboard_text(&wtxt)
                    && let Ok(mut st) = clip_bg.lock()
                {
                    *st = (init_win_seq, mc, wtxt);
                }
            } else if let Ok((mc, mtxt)) = ag_exp.get_clipboard_text()
                && let Ok(mut st) = clip_bg.lock()
            {
                *st = (init_win_seq, mc, mtxt);
            }

            let mut last_file_poll = Instant::now() - Duration::from_secs(5);
            let mut copy_wait = CopyWait::default();
            while !fb_exp.lock().unwrap_or_else(|e| e.into_inner()).closed {
                std::thread::sleep(Duration::from_millis(350));

                // 1. Windows -> macOS text change detection (lock-free sequence check). The
                // clipboard itself is opened only when no Windows program is likely to need it.
                let cur_win_seq = windows_clipboard_seq();
                let (prev_win_seq, prev_mac_cnt, prev_txt) = clip_bg
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or((0, -1, String::new()));

                let clip = if copy_wait.ready(
                    cur_win_seq,
                    prev_win_seq,
                    Instant::now(),
                    unsafe { GetForegroundWindow() }.0 as isize == viewer_handle,
                ) {
                    peek_windows_clipboard()
                } else {
                    HostClip::Busy
                };
                if clip != HostClip::Busy {
                    if let HostClip::Text(wtxt) = clip
                        && !wtxt.is_empty()
                        && wtxt != prev_txt
                        && let Ok(new_mc) = ag_exp.set_clipboard_text(&wtxt)
                    {
                        if let Ok(mut st) = clip_bg.lock() {
                            *st = (cur_win_seq, new_mc, wtxt);
                        }
                        continue;
                    }
                    if let Ok(mut st) = clip_bg.lock() {
                        st.0 = cur_win_seq;
                    }
                }

                // 2. macOS -> Windows text change detection
                if let Ok((mc, mtxt)) = ag_exp.get_clipboard_text()
                    && mc != prev_mac_cnt
                {
                    if let Some((handle, state, cfg)) = &copy_source
                        && state.copy_click.take()
                        && prev_mac_cnt >= 0 && mc > prev_mac_cnt
                        && unsafe { GetForegroundWindow() }.0 as isize == *handle
                        && cfg.interop.enabled
                    {
                        crate::browser::open_copied_link(cfg, &mtxt);
                    }
                    if !mtxt.is_empty() && mtxt != prev_txt {
                        if write_windows_clipboard_text(&mtxt) {
                            let new_seq = windows_clipboard_seq();
                            if let Ok(mut st) = clip_bg.lock() {
                                *st = (new_seq, mc, mtxt);
                            }
                        }
                    } else if let Ok(mut st) = clip_bg.lock() {
                        st.1 = mc;
                    }
                }

                // 3. macOS -> Windows exported file clipboard (every 3s)
                if last_file_poll.elapsed() >= Duration::from_secs(3) {
                    last_file_poll = Instant::now();
                    if let Ok(files) = ag_exp.get_clipboard_files()
                        && !files.is_empty()
                    {
                        stage_macos_files_to_windows_clipboard(&files);
                        if let Ok(mut st) = clip_bg.lock() {
                            st.0 = windows_clipboard_seq();
                        }
                    }
                }
            }
        });
    }

    // Floating Hover macOS Menu Bar Strip & Non-Activating Dropdown Popup Overlay Manager
    struct OverlayWin {
        hwnd: HWND,
        surf: Option<DCompSurface>,
        presented: Option<CropRect>,
        rect: (i32, i32, i32, i32),
        visible: bool,
    }
    let create_overlay_hwnd = |x: i32, y: i32, w: i32, h: i32| -> Option<HWND> {
        let mut ov_ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        if use_dcomp {
            ov_ex |= WS_EX_NOREDIRECTIONBITMAP;
        }
        let h = unsafe {
            CreateWindowExW(
                ov_ex,
                &overlay_class,
                &HSTRING::from("macOS Menu"),
                WS_POPUP,
                x,
                y,
                w.max(16),
                h.max(16),
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .ok()?
        };
        unsafe {
            let pref: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                h,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            let border_none: u32 = 0xFFFFFFFE;
            let _ = DwmSetWindowAttribute(
                h,
                DWMWA_BORDER_COLOR,
                &border_none as *const _ as *const _,
                std::mem::size_of::<u32>() as u32,
            );
        }
        Some(h)
    };

    let mut menubar_ov: Option<OverlayWin> = None;
    let mut menubar_hover_until: Option<Instant> = None;
    let mut menubar_edge_since: Option<Instant> = None;
    let mut menubar_edge_last: Option<Instant> = None;
    let mut popup_ovs: HashMap<u32, OverlayWin> = HashMap::new();
    let mut bar_ovs: Vec<OverlayWin> = Vec::new();
    let mut bars_lowered: Option<Instant> = None;
    let mut overlay_scratch: Vec<u8> = Vec::new();
    let mut last_overlay_tick = Instant::now() - Duration::from_millis(50);

    let mut btn_mask: u8 = 0;
    let mut window_shown = false;
    let mut last_fit = None;
    let mut last_prog_size: (i32, i32) = (win_w, win_h);
    let mut applying_snap = false;
    let mut resize_cooldown_until: Option<Instant> = None;
    // Ironclad top-bar deferred press shield (0 <= ry < 56):
    // Holds LBUTTONDOWN on ANY HTCLIENT pixel in the macOS titlebar/toolbar until we know
    // whether the user is clicking (< 4px) or dragging (>= 4px -> native Windows SC_MOVE 0xF012
    // without macOS EVER receiving LBUTTONDOWN!).
    // Fields: (start_cx, start_cy, guest_gx, guest_gy, in_url_text)
    let mut pending_topbar_press: Option<(i32, i32, u16, u16, bool)> = None;
    let mut url_bar_focused_at: Option<Instant> = None;
    // Wheel remainders (WHEEL_DELTA units) for vertical and horizontal scrolling
    let mut wheel_acc_v: i32 = 0;
    let mut wheel_acc_h: i32 = 0;
    let mut wheel = Wheel::default();
    // When a character that needed another Shift state was last typed
    let mut last_typed: Option<Instant> = None;
    // AltGr (synthetic LCtrl + RAlt) currently held: neither modifier is forwarded and the
    // Ctrl -> Cmd shortcut path is bypassed so WM_CHAR delivers the composed character.
    let mut altgr_active = false;
    let mut last_lctrl_down_time: Option<u32> = None;
    // Pending high surrogate from WM_CHAR (supplementary-plane characters)
    let mut pending_high_surrogate: Option<u16> = None;
    // macOS -> Windows drag-out probe: at most one agent query per left-drag gesture, run off
    // the UI thread. `drag_out_gen` identifies the gesture whose result is awaited.
    #[derive(PartialEq, Eq)]
    enum DragOut {
        Idle,
        Pending(u64),
        Done,
    }
    let mut drag_out = DragOut::Idle;
    let mut was_foreground = false;
    let mut drag_out_gen: u64 = 0;
    let (drag_out_tx, drag_out_rx) = unbounded::<(u64, Vec<String>)>();

    while !CLOSED_FLAG.load(Ordering::SeqCst) {
        let order_update = {
            let mut g = fb.lock().unwrap_or_else(|e| e.into_inner());
            if g.closed { break; }
            g.order_update.take()
        };
        if let Some((id, order)) = order_update {
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::UI::WindowsAndMessaging::{GetPropW, SetPropW, GetWindow, GW_HWNDNEXT};
            // Only lower our own HWND within an adjacent group of this instance's windows.
            // Do not raise it over unrelated programs or redirect keyboard focus.
            unsafe {
                let _ = SetPropW(hwnd, &shared.order_property, Some(HANDLE(id as usize as *mut _)));
                let mut current = hwnd;
                let mut behind = None;
                for _ in 0..128 {
                    let Ok(next) = GetWindow(current, GW_HWNDNEXT) else { break };
                    current = next;
                    if !IsWindowVisible(next).as_bool() || IsIconic(next).as_bool() { continue; }
                    let other = GetPropW(next, &shared.order_property).0 as usize as u32;
                    if other == 0 { break; }
                    if order.iter().take_while(|&&w| w != id).any(|&w| w == other) {
                        behind = Some(next);
                    }
                }
                if let Some(other) = behind {
                    let _ = SetWindowPos(hwnd, Some(other), 0, 0, 0, 0,
                        SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
                }
            }
        }

        // WM_ACTIVATE is not enough: a window that is already its thread's active window (one
        // created by a background `wsm` without the right to take the foreground) gets none
        // when a click brings it forward. Watch the foreground window itself.
        let is_foreground = unsafe { GetForegroundWindow() } == hwnd;
        if is_foreground && !was_foreground {
            NEEDS_FOCUS.store(true, Ordering::Relaxed);
        } else if !is_foreground && was_foreground {
            fb.lock().unwrap_or_else(|e| e.into_inner()).menu_focus.set_focus(false);
            if focus_waits {
                let _ = agent_tx.send(AgentAction::ShowHostDesktop);
            }
        }
        was_foreground = is_foreground;
        if NEEDS_FOCUS.swap(false, Ordering::Relaxed) && is_foreground {
            fb.lock().unwrap_or_else(|e| e.into_inner()).menu_focus.set_focus(true);
            FOCUS_PENDING.store(focus_waits, Ordering::SeqCst);
            let _ = agent_tx.send(AgentAction::Focus);
        }

        // Focus loss already released every held key/button in macOS (flush_held_inputs);
        // drop the matching local state so the next mouse move does not re-press a button.
        macro_rules! reset_after_focus_loss {
            () => {
                if FOCUS_LOST.swap(false, Ordering::SeqCst) {
                    btn_mask = 0;
                    pending_topbar_press = None;
                    altgr_active = false;
                    last_lctrl_down_time = None;
                    pending_high_surrogate = None;
                    wheel_acc_v = 0;
                    wheel_acc_h = 0;
                    drag_out = DragOut::Idle;
                }
            };
        }
        reset_after_focus_loss!();

        // macOS -> Windows drag-out: the agent answered for this drag gesture.
        while let Ok((gesture, win_files)) = drag_out_rx.try_recv() {
            if drag_out != DragOut::Pending(gesture) {
                continue;
            }
            drag_out = DragOut::Done;
            let still_held = (btn_mask & 1) != 0
                && primary_down();
            if win_files.is_empty() || !still_held {
                continue;
            }
            let _ = unsafe { ReleaseCapture() };
            btn_mask &= !1;
            // Cleanly cancel the macOS drag ghost, then release the button. DoDragDrop also takes
            // the release of keys that are held now.
            shared.send_steps(cancel_drag(&shared.take_held_keys()));
            let mut cur = POINT::default();
            let _ = unsafe { GetCursorPos(&mut cur) };
            let _ = unsafe { ScreenToClient(hwnd, &mut cur) };
            if let Some((gx, gy, _, _)) =
                shared.map_client_point_clamped(hwnd, cur.x, cur.y, is_seamless)
            {
                shared.send_ptr(btn_mask, gx, gy);
            }
            // Hand off directly into native Windows Explorer drag-and-drop (OLE needs the
            // UI thread). DoDragDrop consumes the button release, so re-arm for the next drag.
            let refuse = crate::ole_drag::RefuseDrops::new(hwnd);
            let _ = crate::ole_drag::start_windows_file_drag(&win_files);
            drop(refuse);
            drag_out = DragOut::Idle;
        }

        MINIMIZED.store(unsafe { IsIconic(hwnd).as_bool() }, Ordering::Relaxed);

        // Programmatic resizes (Maximize / Restore / Snap)
        let pw = PROG_RESIZE_W.swap(0, Ordering::SeqCst);
        let ph = PROG_RESIZE_H.swap(0, Ordering::SeqCst);
        if !applying_snap && pw > 0 && ph > 0 && (pw != last_prog_size.0 || ph != last_prog_size.1) {
            last_prog_size = (pw, ph);
            resize_cooldown_until = Some(Instant::now() + Duration::from_millis(1200));
            NEEDS_REPAINT.store(true, Ordering::Relaxed);
            let _ = agent_tx.send(AgentAction::Resize(pw as u32, ph as u32));
        }
        applying_snap = false;

        // Post-edge-resize sync (~180ms after WM_EXITSIZEMOVE):
        // If HID edge-drag already resized macOS close to the user's target, keep it 1:1.
        // If macOS didn't reach the target (e.g. fast drag or past screen edge), cleanly apply
        // the user's requested size via the agent instead of fighting them and snapping back!
        if is_seamless && unsafe { !IsZoomed(hwnd).as_bool() && !IsIconic(hwnd).as_bool() } {
            let settle_info = {
                let mut g = fb.lock().unwrap_or_else(|e| e.into_inner());
                if !g.in_size_move {
                    if let Some(ended) = g.resize_ended_at {
                        if ended.elapsed() >= Duration::from_millis(180) {
                            g.resize_ended_at = None;
                            let target = g.resize_target_win.take();
                            let crop = g.crop.map(|c| (c.w as i32, c.h as i32));
                            Some((target, crop, g.width as i32, (g.height.saturating_sub(g.menubar_h)) as i32))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((Some((tw, th)), Some((cw, ch)), max_w, max_h)) = settle_info {
                let clamped_tw = tw.clamp(320, max_w);
                let clamped_th = th.clamp(200, max_h);
                if (cw - clamped_tw).abs() > 14 || (ch - clamped_th).abs() > 14 {
                    if !is_child_viewer {
                        last_prog_size = (clamped_tw, clamped_th);
                        resize_cooldown_until = Some(Instant::now() + Duration::from_millis(1200));
                        let _ = agent_tx.send(AgentAction::Resize(clamped_tw as u32, clamped_th as u32));
                    } else {
                        resize_cooldown_until = Some(Instant::now() + Duration::from_millis(600));
                    }
                }
                // Only adjust Windows window if user dragged larger than the macOS guest display
                if tw > max_w + 4 || th > max_h + 4 {
                    applying_snap = true;
                    last_prog_size = (clamped_tw, clamped_th);
                    let _ = unsafe {
                        SetWindowPos(
                            hwnd,
                            None,
                            0,
                            0,
                            clamped_tw,
                            clamped_th,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                        )
                    };
                    NEEDS_REPAINT.store(true, Ordering::Relaxed);
                }
            } else if window_shown
                && resize_cooldown_until
                    .map(|t| Instant::now() >= t)
                    .unwrap_or(true)
            {
                // Keep Windows HWND 1:1 locked to macOS's settled window size whenever macOS
                // itself resizes/tiles the window (e.g. tiling Safari next to Web Inspector,
                // or enforcing an app minimum size), avoiding transparent dead margins or clipping!
                let sync_dims = {
                    let g = fb.lock().unwrap_or_else(|e| e.into_inner());
                    if !g.in_size_move
                        && g.sizing_edge == 0
                        && g.resize_ended_at.is_none()
                        && g.stack_changed_at.elapsed() >= Duration::from_millis(350)
                    {
                        g.crop.map(|c| (c.w as i32, c.h as i32))
                    } else {
                        None
                    }
                };
                if let Some((cw, ch)) = sync_dims {
                    let mut cr = RECT::default();
                    let _ = unsafe { GetClientRect(hwnd, &mut cr) };
                    let cur_w = cr.right - cr.left;
                    let cur_h = cr.bottom - cr.top;
                    let mut wr = RECT::default();
                    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                    if unsafe { GetMonitorInfoW(monitor, &mut mi).as_bool() && GetWindowRect(hwnd, &mut wr).is_ok() } {
                        let work = mi.rcWork;
                        let area = (work.left, work.top, work.right, work.bottom);
                        let outer = (wr.right - wr.left, wr.bottom - wr.top);
                        let frame = ((outer.0 - cur_w).max(0), (outer.1 - cur_h).max(0));
                        let (x, y, w, h) = crate::window_sync::fit_window(
                            (wr.left, wr.top), (cw, ch), frame, area,
                        );
                        let target = ((w - frame.0).max(1), (h - frame.1).max(1));
                        let fit = (cw, ch, area, target);
                        let changed = last_fit != Some(fit);
                        last_fit = Some(fit);
                        if changed && target != (cw, ch) && !is_child_viewer {
                            let _ = agent_tx.send(AgentAction::Resize(target.0 as u32, target.1 as u32));
                        }
                        if (outer.0 - w).abs() > 4 || (outer.1 - h).abs() > 4
                            || (changed && (x, y) != (wr.left, wr.top))
                        {
                            applying_snap = true;
                            last_prog_size = target;
                            let _ = unsafe {
                                SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER)
                            };
                            NEEDS_REPAINT.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }
        }

        // Pump Win32 messages (both main HWND and overlay HWNDs!)
        unsafe {
            let mut msg = MSG::default();
            'pump: while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                // Sent messages (WM_KILLFOCUS) are delivered inside PeekMessageW/DispatchMessageW
                reset_after_focus_loss!();
                // Only intercept client input messages aimed at our MAIN app window;
                // overlay HWNDs handle their own input inside `overlay_wnd_proc`!
                if msg.hwnd == hwnd {
                    match msg.message {
                        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP
                        | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP | WM_MBUTTONDOWN
                        | WM_MBUTTONDBLCLK | WM_MBUTTONUP => {
                            let cx = (msg.lParam.0 & 0xFFFF) as i16 as i32;
                            let cy = ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as i32;

                            // Double-clicking empty titlebar caption toggles Windows maximize;
                            // ALL other double-clicks (Finder folders, drives, files, text) MUST
                            // forward straight to macOS as LBUTTONDOWN so double-clicking works on
                            // the very first try!
                            if msg.message == WM_LBUTTONDBLCLK
                                && is_seamless
                                && let Some((_, _, rx, ry)) =
                                    shared.map_client_point(hwnd, cx, cy, false)
                                && shared.hit_caption(rx, ry) == HTCAPTION as i32
                            {
                                let cmd = if IsZoomed(hwnd).as_bool() {
                                    SW_RESTORE
                                } else {
                                    SW_MAXIMIZE
                                };
                                let _ = ShowWindow(hwnd, cmd);
                                continue;
                            }

                            let is_button_down = matches!(
                                msg.message,
                                WM_LBUTTONDOWN
                                    | WM_LBUTTONDBLCLK
                                    | WM_RBUTTONDOWN
                                    | WM_RBUTTONDBLCLK
                                    | WM_MBUTTONDOWN
                                    | WM_MBUTTONDBLCLK
                            );
                            if is_button_down && focus_waits {
                                // The click that activated this window: bring its app to the
                                // front in macOS first. One that kept the focus may be behind the
                                // host desktop there.
                                if NEEDS_FOCUS.swap(false, Ordering::Relaxed)
                                    || !was_foreground
                                    || PARKED.load(Ordering::SeqCst)
                                {
                                    fb.lock().unwrap_or_else(|e| e.into_inner()).menu_focus.set_focus(true);
                                    FOCUS_PENDING.store(true, Ordering::SeqCst);
                                    let _ = agent_tx.send(AgentAction::Focus);
                                }
                                was_foreground = true;
                                let waited = Instant::now();
                                while FOCUS_PENDING.load(Ordering::SeqCst)
                                    && waited.elapsed() < Duration::from_millis(500)
                                {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                            }

                            let is_l_down =
                                msg.message == WM_LBUTTONDOWN || msg.message == WM_LBUTTONDBLCLK;
                            let is_r_down =
                                msg.message == WM_RBUTTONDOWN || msg.message == WM_RBUTTONDBLCLK;
                            let is_m_down =
                                msg.message == WM_MBUTTONDOWN || msg.message == WM_MBUTTONDBLCLK;
                            let is_up = msg.message == WM_LBUTTONUP
                                || msg.message == WM_RBUTTONUP
                                || msg.message == WM_MBUTTONUP;

                            // Layer 2: Ironclad Top-Bar Deferred-Click Shield (0 <= ry < 56) for
                            // ALL seamless HTCLIENT pixels (URL bar border, icons, margins, etc.).
                            // Guarantees macOS NEVER receives a titlebar drag from ANY pixel!
                            if is_seamless
                                && let Some((gx, gy, rx, ry)) =
                                    shared.map_client_point(hwnd, cx, cy, true)
                            {
                                let crop_w = fb
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .crop
                                    .map(|c| c.w as i32)
                                    .unwrap_or(1200);
                                let in_url_text = (17..=36).contains(&ry)
                                    && rx > (crop_w * 25 / 100)
                                    && rx < (crop_w * 75 / 100);

                                if msg.message == WM_LBUTTONDOWN {
                                    if ry < 56 {
                                        let _ = SetCapture(hwnd);
                                        pending_topbar_press = Some((cx, cy, gx, gy, in_url_text));
                                        continue;
                                    } else {
                                        pending_topbar_press = None;
                                        url_bar_focused_at = None;
                                    }
                                } else if msg.message == WM_MOUSEMOVE {
                                    if (msg.wParam.0 & 0x0001) == 0
                                        && pending_topbar_press.is_some()
                                    {
                                        pending_topbar_press = None;
                                        let _ = ReleaseCapture();
                                    }
                                    if let Some((sx, sy, sgx, sgy, started_in_url)) =
                                        pending_topbar_press
                                    {
                                        let dx = (cx - sx).abs();
                                        let dy = (cy - sy).abs();
                                        let url_was_focused = url_bar_focused_at
                                            .map(|t| t.elapsed() < Duration::from_secs(30))
                                            .unwrap_or(false);
                                        if started_in_url && url_was_focused && dx >= 5 && dy <= 4 {
                                            // Pure horizontal text highlight inside focused URL bar
                                            pending_topbar_press = None;
                                            btn_mask |= 1;
                                            shared.send_ptr(btn_mask, sgx, sgy);
                                            shared.send_ptr(btn_mask, gx, gy);
                                            continue;
                                        } else if dx >= 4 || dy >= 4 {
                                            // Window drag: macOS NEVER received LBUTTONDOWN ->
                                            // start native Windows move (SC_MOVE | HTCAPTION = 0xF012)
                                            pending_topbar_press = None;
                                            let _ = ReleaseCapture();
                                            if IsZoomed(hwnd).as_bool() {
                                                let mut cur = POINT::default();
                                                let _ = GetCursorPos(&mut cur);
                                                let _ = ShowWindow(hwnd, SW_RESTORE);
                                                let mut wr = RECT::default();
                                                let _ = GetWindowRect(hwnd, &mut wr);
                                                let rw = (wr.right - wr.left).max(320);
                                                let _ = SetWindowPos(
                                                    hwnd,
                                                    None,
                                                    cur.x - rw / 2,
                                                    (cur.y - 18).max(0),
                                                    0,
                                                    0,
                                                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                                                );
                                            }
                                            let _ = SendMessageW(
                                                hwnd,
                                                WM_SYSCOMMAND,
                                                Some(WPARAM(0xF012)),
                                                Some(LPARAM(0)),
                                            );
                                            continue;
                                        } else {
                                            // Still inside 4px click deadzone: hold
                                            continue;
                                        }
                                    }
                                } else if msg.message == WM_LBUTTONUP
                                    && let Some((_, _, sgx, sgy, was_url)) =
                                        pending_topbar_press.take()
                                {
                                    let _ = ReleaseCapture();
                                    if was_url {
                                        url_bar_focused_at = Some(Instant::now());
                                    }
                                    shared.send_ptr(btn_mask | 1, sgx, sgy);
                                    shared.send_ptr(btn_mask & !1, sgx, sgy);
                                    continue;
                                }
                            }

                            // Letterbox bars: presses and hover outside the presented image never
                            // reach macOS (clamping them onto the screen edge would trigger the Dock
                            // and hot corners). While a button is held, keep tracking clamped so
                            // drags and releases are never lost.
                            let strict_pt = shared.map_client_point(hwnd, cx, cy, is_seamless);
                            if strict_pt.is_none()
                                && (btn_mask == 0 || is_l_down || is_r_down || is_m_down)
                            {
                                continue;
                            }

                            if is_l_down || is_r_down || is_m_down {
                                let _ = SetCapture(hwnd);
                            } else if is_up {
                                let next_mask = if msg.message == WM_LBUTTONUP {
                                    btn_mask & !1
                                } else if msg.message == WM_RBUTTONUP {
                                    btn_mask & !4
                                } else {
                                    btn_mask & !2
                                };
                                if next_mask == 0 {
                                    let _ = ReleaseCapture();
                                }
                            }

                            if is_l_down {
                                btn_mask |= 1;
                                drag_out = DragOut::Idle;
                            } else if msg.message == WM_LBUTTONUP {
                                btn_mask &= !1;
                                drag_out = DragOut::Idle;
                            } else if is_r_down {
                                btn_mask |= 4;
                            } else if msg.message == WM_RBUTTONUP {
                                btn_mask &= !4;
                            } else if is_m_down {
                                btn_mask |= 2;
                            } else if msg.message == WM_MBUTTONUP {
                                btn_mask &= !2;
                            }

                            // Native macOS -> Windows Drag-Out (OLE DoDragDrop):
                            // When dragging with Left Mouse Button held past the edge of the Orchard
                            // window onto the Windows desktop/Explorer, ask macOS (once per drag
                            // gesture, on a worker thread) for the dragged file(s); the result is
                            // handed to Win32 DoDragDrop at the top of the main loop.
                            if msg.message == WM_MOUSEMOVE
                                && (btn_mask & 1) != 0
                                && drag_out == DragOut::Idle
                            {
                                let mut cr = RECT::default();
                                let _ = GetClientRect(hwnd, &mut cr);
                                let cw = cr.right - cr.left;
                                let ch = cr.bottom - cr.top;
                                if (cx < -6 || cy < -6 || cx > cw + 6 || cy > ch + 6)
                                    && let Some(ag) = agent.clone()
                                {
                                    drag_out_gen += 1;
                                    let gesture = drag_out_gen;
                                    drag_out = DragOut::Pending(gesture);
                                    let tx = drag_out_tx.clone();
                                    std::thread::spawn(move || {
                                        let files = ag.export_drag_files().unwrap_or_default();
                                        let _ = tx.send((gesture, files));
                                    });
                                }
                            }

                            let mapped = strict_pt.or_else(|| {
                                shared.map_client_point_clamped(hwnd, cx, cy, is_seamless)
                            });
                            if let Some((gx, gy, _, _)) = mapped {
                                shared.send_ptr(btn_mask, gx, gy);
                            }
                        }
                        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                            let delta = ((msg.wParam.0 >> 16) & 0xFFFF) as i16 as i32;
                            let horizontal = msg.message == WM_MOUSEHWHEEL;
                            let notches = if horizontal {
                                accumulate_wheel(&mut wheel_acc_h, delta)
                            } else {
                                accumulate_wheel(&mut wheel_acc_v, delta)
                            };
                            if notches != 0 {
                                let to = match (horizontal, notches > 0) {
                                    (false, true) => Scroll::Up,
                                    (false, false) => Scroll::Down,
                                    (true, true) => Scroll::Right,
                                    (true, false) => Scroll::Left,
                                };
                                let mut pt = POINT {
                                    x: (msg.lParam.0 & 0xFFFF) as i16 as i32,
                                    y: ((msg.lParam.0 >> 16) & 0xFFFF) as i16 as i32,
                                };
                                let _ = ScreenToClient(hwnd, &mut pt);
                                if let Some((gx, gy, _, _)) =
                                    shared.map_client_point(hwnd, pt.x, pt.y, is_seamless)
                                {
                                    if let Ok(mut lp) = shared.last_ptr_xy.lock() {
                                        *lp = (gx, gy);
                                    }
                                    shared.send_steps(wheel.steps(
                                        Instant::now(),
                                        to,
                                        notches.unsigned_abs(),
                                        btn_mask,
                                        shared.shift_held(),
                                    ));
                                }
                            }
                            // Handled: do not let DefWindowProc bubble the wheel elsewhere
                            continue;
                        }
                        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => 'key: {
                            let down = msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN;
                            let vk = msg.wParam.0 as u32;
                            let extended = (msg.lParam.0 & (1 << 24)) != 0;
                            let is_repeat = down && ((msg.lParam.0 & (1 << 30)) != 0);

                            // AltGr = synthetic LCtrl + RAlt. Neither is forwarded (macOS would
                            // see Ctrl+Option), and `break 'key` still runs TranslateMessage so
                            // WM_CHAR delivers the composed character (e.g. AltGr+Q = '@').
                            if vk == VK_CONTROL.0 as u32 && !extended {
                                let mut next = MSG::default();
                                let next_info = if PeekMessageW(
                                    &mut next,
                                    Some(hwnd),
                                    WM_KEYFIRST,
                                    WM_KEYLAST,
                                    PM_NOREMOVE,
                                )
                                .as_bool()
                                {
                                    Some((
                                        next.wParam.0 as u32,
                                        (next.lParam.0 & (1 << 24)) != 0,
                                        next.time,
                                    ))
                                } else {
                                    None
                                };
                                if is_altgr_synthetic_ctrl(vk, extended, msg.time, next_info) {
                                    if down {
                                        altgr_active = true;
                                    }
                                    break 'key;
                                }
                                if altgr_active {
                                    // Synthetic LCtrl release/repeat while AltGr is held
                                    break 'key;
                                }
                                if down {
                                    last_lctrl_down_time = Some(msg.time);
                                }
                            }
                            if vk == VK_MENU.0 as u32 && extended {
                                if down
                                    && !altgr_active
                                    && last_lctrl_down_time == Some(msg.time)
                                    && (GetKeyState(VK_LCONTROL.0 as i32) as u16 & 0x8000) != 0
                                {
                                    // RAlt was queued after its synthetic LCtrl had already been
                                    // forwarded as Control: switch to AltGr and release Control.
                                    altgr_active = true;
                                    let ctrl_held = shared
                                        .held_keys
                                        .lock()
                                        .map(|hk| hk.contains(&0xFFE3))
                                        .unwrap_or(false);
                                    if ctrl_held {
                                        shared.send_key(false, 0xFFE3);
                                    }
                                }
                                if altgr_active {
                                    if !down {
                                        altgr_active = false;
                                        last_lctrl_down_time = None;
                                    }
                                    break 'key;
                                }
                            }

                            let ctrl_down = !altgr_active
                                && (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                            let shift_down =
                                (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;

                            let alt_down = (msg.lParam.0 & (1 << 29)) != 0;
                            // F11 or Alt+Enter toggles host fullscreen/maximized mode (WSM parity).
                            if vk == 0x7A || (vk == 0x0D && alt_down) {
                                if down && !is_repeat {
                                    let cmd = if IsZoomed(hwnd).as_bool() {
                                        SW_RESTORE
                                    } else {
                                        SW_MAXIMIZE
                                    };
                                    let _ = ShowWindow(hwnd, cmd);
                                }
                                continue 'pump;
                            }
                            // Esc exits host fullscreen/maximized mode when zoomed (WSM parity).
                            if vk == 0x1B && IsZoomed(hwnd).as_bool() {
                                if down && !is_repeat {
                                    let _ = ShowWindow(hwnd, SW_RESTORE);
                                }
                                continue 'pump;
                            }
                            if vk == 0x7B || (!native_keys && ctrl_down && shift_down && vk == b'I' as u32) {
                                if down && !is_repeat {
                                    send_macos_chord(&input_tx, &[0xFFEB, 0xFFE9, b'i' as u32]);
                                }
                                continue 'pump;
                            }
                            if vk == 0x74 {
                                if down && !is_repeat {
                                    send_macos_chord(&input_tx, &[0xFFEB, b'r' as u32]);
                                }
                                continue 'pump;
                            }
                            let cmd_held = native_keys
                                && shared.held_keys.lock().is_ok_and(|hk| hk.contains(&0xFFEB));
                            // A key of a shortcut, not text: macOS holds the same modifiers.
                            if native_keys
                                && (ctrl_down || cmd_held)
                                && !(cmd_held && matches!(vk as u8, b'C' | b'V' | b'X'))
                                && vk_to_x11_keysym(vk).is_none()
                                && let Some(ks) = char_of_key(vk)
                            {
                                if down {
                                    for down in [true, false] {
                                        let _ = input_tx.send(InputEv::Key { down, keysym: ks });
                                    }
                                }
                                continue 'pump;
                            }
                            // Ctrl is Command, or with native keys: Command with C, V or X.
                            let command = if native_keys { cmd_held } else { ctrl_down };
                            if command && (b'A' as u32..=b'Z' as u32).contains(&vk) {
                                if down && !is_repeat {
                                    let lower = (vk as u8).to_ascii_lowercase() as u32;
                                    // Instant pre-paste sync on Ctrl+V so Windows clipboard is ALWAYS
                                    // inside macOS NSPasteboard BEFORE Cmd+V arrives!
                                    if clipboard_enabled && lower == b'v' as u32
                                        && let Some(ag) = &agent
                                    {
                                        let seq = windows_clipboard_seq();
                                        if let Some(wtxt) = read_windows_clipboard_text() {
                                            // Password prompts can ignore Cmd+V: type instead.
                                            if !shift_down
                                                && let Some(steps) = crate::paste::typed_for_prompt(ag, &wtxt)
                                            {
                                                shared.send_steps(steps);
                                                continue 'pump;
                                            }
                                            let need_push = clip_sync
                                                .lock()
                                                .map(|g| g.0 != seq || g.2 != wtxt)
                                                .unwrap_or(true);
                                            if need_push
                                                && !wtxt.is_empty()
                                                && let Ok(new_mc) = ag.set_clipboard_text(&wtxt)
                                                && let Ok(mut st) = clip_sync.lock()
                                            {
                                                *st = (seq, new_mc, wtxt);
                                            }
                                        }
                                    }

                                    if native_keys {
                                        send_macos_chord(&input_tx, &[lower]);
                                    } else if shift_down {
                                        send_macos_chord(&input_tx, &[0xFFEB, 0xFFE1, lower]);
                                    } else {
                                        send_macos_chord(&input_tx, &[0xFFEB, lower]);
                                    }

                                    // Instant post-copy sync on Ctrl+C / Ctrl+X so macOS clipboard
                                    // lands in Windows clipboard within ~90ms!
                                    if clipboard_enabled && (lower == b'c' as u32 || lower == b'x' as u32)
                                        && let Some(ag_c) = agent.clone()
                                    {
                                        let clip_c = Arc::clone(&clip_sync);
                                        std::thread::spawn(move || {
                                            for delay_ms in [90u64, 180u64] {
                                                std::thread::sleep(Duration::from_millis(delay_ms));
                                                if let Ok((mc, mtxt)) = ag_c.get_clipboard_text() {
                                                    let changed = clip_c
                                                        .lock()
                                                        .map(|g| {
                                                            g.1 != mc
                                                                && !mtxt.is_empty()
                                                                && g.2 != mtxt
                                                        })
                                                        .unwrap_or(false);
                                                    if changed {
                                                        if write_windows_clipboard_text(&mtxt) {
                                                            let new_seq = windows_clipboard_seq();
                                                            if let Ok(mut st) = clip_c.lock() {
                                                                *st = (new_seq, mc, mtxt);
                                                            }
                                                        }
                                                        break;
                                                    }
                                                }
                                            }
                                        });
                                    }
                                }
                                continue 'pump;
                            }

                            if let Some(ks) = vk_to_x11_keysym(vk) {
                                if is_repeat
                                    && shared
                                        .held_keys
                                        .lock()
                                        .map(|hk| hk.contains(&ks))
                                        .unwrap_or(false)
                                {
                                    continue 'pump;
                                }
                                shared.send_key(down, ks);
                            }
                        }
                        WM_SYSCHAR => {
                            // Alt(+Shift)+key: Option is already held in macOS, so typing the
                            // plain character produces the Option-modified one. Never dispatch
                            // it: DefWindowProc would look for a menu mnemonic and beep.
                            let unit = msg.wParam.0 as u32;
                            let ctrl_down =
                                (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                            if syschar_should_type(unit, altgr_active, ctrl_down)
                                && let Some(ks) = feed_utf16_unit(&mut pending_high_surrogate, unit)
                                    .and_then(unicode_to_keysym)
                            {
                                let _ = input_tx.send(InputEv::Key {
                                    down: true,
                                    keysym: ks,
                                });
                                let _ = input_tx.send(InputEv::Key {
                                    down: false,
                                    keysym: ks,
                                });
                            }
                            continue 'pump;
                        }
                        WM_CHAR => {
                            // Any Unicode character (incl. AltGr / dead-key compositions and
                            // UTF-16 surrogate pairs) is typed via its X11 keysym.
                            let unit = msg.wParam.0 as u32;
                            let ks = feed_utf16_unit(&mut pending_high_surrogate, unit)
                                .and_then(unicode_to_keysym);
                            let held: &[u32] = if shared.shift_held() { &[SHIFT_L] } else { &[] };
                            if let Some(steps) =
                                ks.and_then(char::from_u32).and_then(|c| typed_char(c, held))
                            {
                                let is_repeat = (msg.lParam.0 & (1 << 30)) != 0;
                                if !is_repeat || last_typed.is_none_or(|t| t.elapsed() >= TYPED_REPEAT) {
                                    last_typed = Some(Instant::now());
                                    shared.send_steps(steps);
                                }
                            } else if let Some(ks) = ks {
                                let _ = input_tx.send(InputEv::Key {
                                    down: true,
                                    keysym: ks,
                                });
                                let _ = input_tx.send(InputEv::Key {
                                    down: false,
                                    keysym: ks,
                                });
                            }
                        }
                        WM_DROPFILES => {
                            let hdrop = HDROP(msg.wParam.0 as *mut _);
                            let count = DragQueryFileW(hdrop, u32::MAX, None);
                            let mut dropped = Vec::new();
                            for i in 0..count {
                                let len = DragQueryFileW(hdrop, i, None);
                                if len > 0 {
                                    let mut buf = vec![0u16; (len + 1) as usize];
                                    DragQueryFileW(hdrop, i, Some(&mut buf));
                                    let path = String::from_utf16_lossy(&buf[..len as usize]);
                                    dropped.push(path);
                                }
                            }
                            DragFinish(hdrop);
                            if !dropped.is_empty() {
                                let app_clone = opts.seamless_app.clone();
                                let ag_clone = agent.clone();
                                std::thread::spawn(move || {
                                    handle_host_to_macos_drop(
                                        &dropped,
                                        app_clone.as_deref(),
                                        ag_clone.as_ref(),
                                    );
                                });
                            }
                        }
                        _ => {}
                    }
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Present main window via D3D11/DirectComposition (or GDI fallback)
        let force_repaint = NEEDS_REPAINT.swap(false, Ordering::Relaxed);
        let blitted = if let Ok(mut p) = main_presenter.lock() {
            let MainPresenter {
                dev,
                main_surf,
                scratch,
            } = &mut *p;
            blit_viewer_frame(hwnd, &shared, dev.as_ref(), main_surf, scratch, force_repaint)
        } else {
            false
        };
        if blitted && !window_shown {
            window_shown = true;
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            }
            // Clear any startup WM_SIZE so launching an app NEVER triggers an odd initial resize!
            PROG_RESIZE_W.store(0, Ordering::SeqCst);
            PROG_RESIZE_H.store(0, Ordering::SeqCst);
            let mut cr = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut cr) };
            last_prog_size = ((cr.right - cr.left).max(1), (cr.bottom - cr.top).max(1));
            WINDOW_SHOWN_FLAG.store(true, Ordering::SeqCst);
        }

        // Update Floating Hover macOS Menu Bar Strip & Non-Activating Dropdown Menu Popups (~30 Hz)
        if is_seamless
            && window_shown
            && last_overlay_tick.elapsed() >= Duration::from_millis(32)
        {
            last_overlay_tick = Instant::now();
            let (mb_x0, mb_x1, mb_h, mut popups, crop_opt, show_overlays, fb_size, damage) = {
                let mut g = fb.lock().unwrap_or_else(|e| e.into_inner());
                (
                    g.menubar_x0,
                    g.menubar_x1,
                    g.menubar_h,
                    g.active_popups.clone(),
                    g.crop,
                    !g.in_size_move && g.menu_focus.allowed,
                    (g.width, g.height),
                    std::mem::take(&mut g.overlay_damage),
                )
            };

            popups.retain_mut(|p| p.clip_to_frame(fb_size.0, fb_size.1));
            let is_fg = unsafe { GetForegroundWindow() == hwnd };
            let visible_and_open = is_fg && show_overlays
                && unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
            if !visible_and_open {
                menubar_hover_until = None;
                menubar_edge_since = None;
            }
            let mut wr = RECT::default();
            let _ = unsafe { GetWindowRect(hwnd, &mut wr) };
            let mut cur = POINT::default();
            let _ = unsafe { GetCursorPos(&mut cur) };
            let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = unsafe { GetMonitorInfoW(mon, &mut mi) };
            let work = mi.rcWork;

            let bar_h = mb_h.clamp(18, 44) as i32;
            let bar_w = (mb_x1.saturating_sub(mb_x0) as i32)
                .clamp(120, (wr.right - wr.left).max(120));
            let room_above = wr.top - work.top >= bar_h;
            let strip_left = wr.left;
            let strip_top = if room_above { wr.top - bar_h } else { work.top };
            let strip_right = strip_left + bar_w;
            let strip_bottom = strip_top + bar_h;
            let menubar_strip_pos = (strip_left, strip_top);

            let shown_now = menubar_ov.as_ref().map(|o| o.visible).unwrap_or(false);
            let mut over_space = visible_and_open
                && cur.x >= wr.left
                && cur.x < wr.right
                && if room_above {
                    cur.y >= strip_top && cur.y < wr.top
                } else {
                    cur.y >= work.top && cur.y <= work.top + 1
                };

            // When maximized (no room above), require a 450ms top-edge dwell so moving quickly
            // to Safari tabs or the URL bar never accidentally drops the menu bar over them!
            if !room_above && over_space && !shown_now {
                let now = Instant::now();
                if menubar_edge_since.is_none()
                    || menubar_edge_last
                        .map(|t| now.duration_since(t) > Duration::from_millis(200))
                        .unwrap_or(true)
                {
                    menubar_edge_since = Some(now);
                }
                menubar_edge_last = Some(now);
                over_space = menubar_edge_since
                    .map(|t| now.duration_since(t) >= Duration::from_millis(450))
                    .unwrap_or(false);
            } else if !over_space {
                menubar_edge_since = None;
            }

            let over_bar = shown_now
                && cur.x >= strip_left
                && cur.x < strip_right
                && cur.y >= strip_top
                && cur.y < strip_bottom;
            let has_mb_dropdown = popups.iter().any(|p| p.menubar_child);
            let recent_click = shared
                .menubar_click_at
                .lock()
                .ok()
                .and_then(|t| *t)
                .map(|t| t.elapsed() < Duration::from_millis(650))
                .unwrap_or(false);

            let now = Instant::now();
            if visible_and_open && (over_space || over_bar || has_mb_dropdown || recent_click) {
                menubar_hover_until = Some(now + Duration::from_millis(250));
            }
            let want_bar = visible_and_open
                && menubar_hover_until.map(|u| now <= u).unwrap_or(false);

            if want_bar {
                if menubar_ov.is_none()
                    && let Some(h) = create_overlay_hwnd(strip_left, strip_top, bar_w, bar_h)
                {
                    menubar_ov = Some(OverlayWin {
                        hwnd: h,
                        surf: None,
                        presented: None,
                        rect: (strip_left, strip_top, bar_w, bar_h),
                        visible: false,
                    });
                }
                if let Some(ov) = menubar_ov.as_mut() {
                    let target_rect = (strip_left, strip_top, bar_w, bar_h);
                    if ov.rect != target_rect || !ov.visible {
                        ov.rect = target_rect;
                        ov.presented = None;
                        unsafe {
                            let _ = SetWindowPos(
                                ov.hwnd,
                                Some(HWND_TOPMOST),
                                strip_left,
                                strip_top,
                                bar_w,
                                bar_h,
                                SWP_NOACTIVATE,
                            );
                            if !ov.visible {
                                let _ = ShowWindow(ov.hwnd, SW_SHOWNOACTIVATE);
                                ov.visible = true;
                            }
                        }
                    }
                    let source = CropRect::new(mb_x0, 0, bar_w as u32, bar_h as u32);
                    if let Ok(mut map) = shared.overlay_origins.lock() {
                        map.insert(ov.hwnd.0 as isize, (source, true));
                    }
                    if let Ok(p) = main_presenter.lock() {
                        present_overlay_crop(
                            ov,
                            p.dev.as_ref(),
                            &fb,
                            source,
                            damage,
                            &mut overlay_scratch,
                            (shared.macos, Surface::Other),
                        );
                    }
                }
            } else if let Some(ov) = menubar_ov.as_mut()
                && ov.visible
            {
                unsafe {
                    let _ = ShowWindow(ov.hwnd, SW_HIDE);
                }
                ov.visible = false;
            }

            // The helper's bars, at the same place on the real main display.
            let bars = fb.lock().unwrap_or_else(|e| e.into_inner()).helper_bars.clone();
            let logical = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
            let fit = crate::helper_bar::Fit::new(fb_size, (logical.0 as u32, logical.1 as u32));
            for ov in bar_ovs.drain(bars.len().min(bar_ovs.len())..) {
                BARS.lock().unwrap_or_else(|e| e.into_inner()).retain(|b| b.0 != ov.hwnd.0 as isize);
                unsafe {
                    let _ = DestroyWindow(ov.hwnd);
                }
            }
            // A click made by the helper sends a bar in its way to the back.
            let lowered = bar_ovs.iter().any(|o| unsafe { GetWindowLongW(o.hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 == 0);
            bars_lowered = lowered.then(|| bars_lowered.unwrap_or_else(Instant::now));
            let raise = bars_lowered.is_some_and(|t| t.elapsed() > Duration::from_millis(600));
            for (i, source) in bars.iter().copied().enumerate() {
                let (l, t, r, b) = fit.to_host(source);
                let rect = (l, t, r - l, b - t);
                if i == bar_ovs.len() {
                    let Some(h) = create_overlay_hwnd(rect.0, rect.1, rect.2, rect.3) else { break };
                    unsafe {
                        // Before it is first shown, or macOS would see its own bar.
                        let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
                    }
                    bar_ovs.push(OverlayWin { hwnd: h, surf: None, presented: None, rect: (0, 0, 0, 0), visible: false });
                }
                let ov = &mut bar_ovs[i];
                {
                    let mut known = BARS.lock().unwrap_or_else(|e| e.into_inner());
                    known.retain(|b| b.0 != ov.hwnd.0 as isize);
                    known.push((ov.hwnd.0 as isize, source));
                }
                if ov.rect != rect || raise {
                    if (ov.rect.2, ov.rect.3) != (rect.2, rect.3) {
                        ov.surf = None;
                    }
                    ov.rect = rect;
                    ov.presented = None;
                    unsafe {
                        let _ = SetWindowPos(ov.hwnd, Some(HWND_TOPMOST), rect.0, rect.1, rect.2, rect.3, SWP_NOACTIVATE);
                    }
                }
                if let Ok(p) = main_presenter.lock() {
                    present_overlay_crop(ov, p.dev.as_ref(), &fb, source, damage, &mut overlay_scratch, (shared.macos, Surface::Other));
                }
                if !ov.visible {
                    ov.visible = true;
                    unsafe {
                        let _ = ShowWindow(ov.hwnd, SW_SHOWNOACTIVATE);
                    }
                }
            }

            // Reconcile non-activating dropdown / context menu popups (layer >= 20)
            let alive_popup_ids: HashSet<u32> = popups.iter().map(|p| p.id).collect();
            let dead_ids: Vec<u32> = popup_ovs
                .keys()
                .filter(|id| !alive_popup_ids.contains(id))
                .copied()
                .collect();
            for id in dead_ids {
                if let Some(ov) = popup_ovs.remove(&id) {
                    if let Ok(mut map) = shared.overlay_origins.lock() {
                        map.remove(&(ov.hwnd.0 as isize));
                    }
                    unsafe {
                        let _ = DestroyWindow(ov.hwnd);
                    }
                }
            }

            let mut client = RECT::default();
            let mut origin = POINT::default();
            if visible_and_open
                && unsafe { GetClientRect(hwnd, &mut client) }.is_ok()
                && unsafe { ClientToScreen(hwnd, &mut origin) }.as_bool()
            {
                let zoomed = unsafe { IsZoomed(hwnd).as_bool() };
                for pop in &popups {
                    let (px, py, pw_i, ph_i) = if pop.menubar_child {
                        (
                            menubar_strip_pos.0 + (pop.x - mb_x0 as i32),
                            menubar_strip_pos.1 + pop.y,
                            pop.w as i32,
                            pop.h as i32,
                        )
                    } else if let Some(c) = crop_opt {
                        let layout = present_layout(
                            use_dcomp, true, zoomed, (false, false),
                            (client.right, client.bottom), (c.w as i32, c.h as i32),
                        );
                        let (x, y, w, h) = pop.client_rect(
                            layout, (client.right, client.bottom), (c.x, c.y, c.w, c.h),
                        );
                        (origin.x + x, origin.y + y, w, h)
                    } else {
                        (origin.x + pop.x, origin.y + pop.y, pop.w as i32, pop.h as i32)
                    };
                    let entry = popup_ovs.entry(pop.id).or_insert_with(|| {
                        let h = create_overlay_hwnd(px, py, pw_i, ph_i).unwrap_or_default();
                        OverlayWin {
                            hwnd: h,
                            surf: None,
                            presented: None,
                            rect: (px, py, pw_i, ph_i),
                            visible: false,
                        }
                    });
                    if entry.hwnd.0.is_null() {
                        continue;
                    }
                    let target_rect = (px, py, pw_i, ph_i);
                    if entry.rect != target_rect || !entry.visible {
                        entry.rect = target_rect;
                        entry.presented = None;
                        unsafe {
                            let _ = SetWindowPos(
                                entry.hwnd,
                                Some(HWND_TOPMOST),
                                px,
                                py,
                                pw_i,
                                ph_i,
                                SWP_NOACTIVATE,
                            );
                            if !entry.visible {
                                let _ = ShowWindow(entry.hwnd, SW_SHOWNOACTIVATE);
                                entry.visible = true;
                            }
                        }
                    }
                    let source = CropRect::new(pop.x as u32, pop.y as u32, pop.w, pop.h);
                    if let Ok(mut map) = shared.overlay_origins.lock() {
                        map.insert(entry.hwnd.0 as isize, (source, false));
                    }
                    if let Ok(p) = main_presenter.lock() {
                        present_overlay_crop(
                            entry,
                            p.dev.as_ref(),
                            &fb,
                            source,
                            damage,
                            &mut overlay_scratch,
                            (shared.macos, Surface::popup(pop.layer, pop.menubar_child)),
                        );
                    }
                }
            } else {
                // Hide owned popups/overlays when the parent app window is minimized or in the
                // background so they never float over unrelated Windows apps; clicking back on
                // the parent app window immediately brings the overlay dialog back on top!
                for ov in popup_ovs.values_mut() {
                    if ov.visible {
                        unsafe {
                            let _ = ShowWindow(ov.hwnd, SW_HIDE);
                        }
                        ov.visible = false;
                    }
                }
            }
        }

        if !blitted {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    // The app quit in macOS: the window is still there. Otherwise WM_DESTROY has done this.
    if let Some((dir, app)) = REMEMBER_PLACE_OF.lock().unwrap_or_else(|e| e.into_inner()).take() {
        crate::place::remember_window(hwnd, &dir, &app);
    }
    for ov in bar_ovs.drain(..) {
        unsafe {
            let _ = DestroyWindow(ov.hwnd);
        }
    }
    // Clean up floating menu bar & popup overlay windows immediately
    if let Some(ov) = menubar_ov.take() {
        unsafe {
            let _ = DestroyWindow(ov.hwnd);
        }
    }
    for (_, ov) in popup_ovs.drain() {
        unsafe {
            let _ = DestroyWindow(ov.hwnd);
        }
    }

    let _ = unsafe { KillTimer(Some(hwnd), 1) };
    shared.flush_held_inputs();
    *MODAL_PAINT_FN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *ACTIVE_VIEWER.lock().unwrap_or_else(|e| e.into_inner()) = None;

    // Terminate spawned child viewer windows IMMEDIATELY before closing macOS windows
    if !is_child_viewer && let Ok(mut procs) = child_procs.lock() {
        for mut p in procs.drain(..) {
            // Not waited for: the display driver can take seconds to release a killed process,
            // and the macOS app below would stay open that long.
            let _ = p.kill();
        }
    }

    if is_child_viewer {
        if CLOSED_FLAG.load(Ordering::SeqCst)
            && let (Some(ag), Some(id)) = (&agent, opts.window_id)
            && let Some((close_x, close_y)) = crate::handoff::close_point(ag, id)
        {
            let _ = input_tx.send(InputEv::Pointer {
                mask: 0,
                x: close_x,
                y: close_y,
            });
            let _ = input_tx.send(InputEv::DelayMs(35));
            let _ = input_tx.send(InputEv::Pointer {
                mask: 1,
                x: close_x,
                y: close_y,
            });
            let _ = input_tx.send(InputEv::DelayMs(20));
            let _ = input_tx.send(InputEv::Pointer {
                mask: 0,
                x: close_x,
                y: close_y,
            });
            // Scrolling can still be ahead of the click, and macOS needs its release.
            let limit = Instant::now() + Duration::from_secs(1);
            while !input_tx.is_empty() && Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(65));
        }
    } else if let (Some(app_name), Some(ag)) = (&opts.seamless_app, &agent) {
        if let Some(sharing) = &helper_sharing {
            sharing.finish();
            sharing_notice(hwnd.0 as isize, None);
        }
        let _ = ag.close_app(app_name);
    }

    fb.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
    Ok(())
}

#[cfg(target_os = "windows")]
fn handle_host_to_macos_drop(
    win_paths: &[String],
    target_app: Option<&str>,
    agent: Option<&crate::agent_client::AgentClient>,
) {
    let drop_dir = wsm_core::default_data_dir().join("drops").join("to-macos");
    let _ = std::fs::create_dir_all(&drop_dir);
    let mut guest_paths = Vec::new();
    for p in win_paths {
        let src = std::path::Path::new(p);
        if let Some(name) = src.file_name().and_then(|n| n.to_str()) {
            let dst = drop_dir.join(name);
            let _ = std::fs::copy(src, &dst);
            guest_paths.push(name.to_string());
        }
    }
    if let Some(ag) = agent {
        let _ = ag.drop_files(target_app, &guest_paths);
    }
}

#[cfg(target_os = "windows")]
#[link(name = "winmm")]
unsafe extern "system" {
    #[link_name = "timeBeginPeriod"]
    fn winmm_time_begin_period(u_period: u32) -> u32;
    #[link_name = "timeEndPeriod"]
    fn winmm_time_end_period(u_period: u32) -> u32;
}

/// Retry OpenClipboard up to 40x25ms (1s) so Windows Clipboard History or another app
/// briefly holding the clipboard never drops copy/paste events (WSM issue #163 parity).
#[cfg(target_os = "windows")]
unsafe fn open_clipboard_retry() -> bool {
    use windows::Win32::System::DataExchange::OpenClipboard;
    for _ in 0..40 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    false
}

#[cfg(target_os = "windows")]
fn windows_clipboard_seq() -> u32 {
    use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
    unsafe { GetClipboardSequenceNumber() }
}

#[cfg(target_os = "windows")]
fn read_windows_clipboard_text() -> Option<String> {
    unsafe { if open_clipboard_retry() { take_open_clipboard_text() } else { None } }
}

/// The clipboard for the background sync: one try to open it, and only when it has text that its
/// owner did not mark as private (password managers do).
#[cfg(target_os = "windows")]
fn peek_windows_clipboard() -> crate::clip_wait::HostClip {
    use crate::clip_wait::HostClip;
    use windows::Win32::System::DataExchange::{
        IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    };
    use windows::core::w;

    unsafe {
        let private = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        // CF_UNICODETEXT = 13. Neither check opens the clipboard.
        if IsClipboardFormatAvailable(13).is_err()
            || (private != 0 && IsClipboardFormatAvailable(private).is_ok())
        {
            return HostClip::Nothing;
        }
        if OpenClipboard(None).is_err() {
            return HostClip::Busy;
        }
        take_open_clipboard_text().map_or(HostClip::Nothing, HostClip::Text)
    }
}

/// The text of the clipboard this thread has just opened, which is closed again.
///
/// # Safety
/// The calling thread must have the clipboard open.
#[cfg(target_os = "windows")]
unsafe fn take_open_clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    unsafe {
        let result = (|| {
            // CF_UNICODETEXT = 13
            let handle = GetClipboardData(13).ok()?;
            let hglobal = HGLOBAL(handle.0);
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < 4 * 1024 * 1024 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hglobal);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(target_os = "windows")]
fn write_windows_clipboard_text(text: &str) -> bool {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len() * 2;
    unsafe {
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);

        if open_clipboard_retry() {
            let _ = EmptyClipboard();
            let ok = SetClipboardData(13, Some(windows::Win32::Foundation::HANDLE(hmem.0))).is_ok();
            let _ = CloseClipboard();
            return ok;
        }
        false
    }
}

#[cfg(target_os = "windows")]
fn stage_macos_files_to_windows_clipboard(win_paths: &[String]) {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    let mut wide: Vec<u16> = Vec::new();
    for p in win_paths {
        if std::path::Path::new(p).exists() {
            wide.extend(p.encode_utf16());
            wide.push(0);
        }
    }
    if wide.is_empty() {
        return;
    }
    wide.push(0);

    let header_size = 20usize;
    let total = header_size + wide.len() * 2;
    unsafe {
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, total) else {
            return;
        };
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            return;
        }
        std::ptr::write_bytes(ptr, 0, total);
        std::ptr::copy_nonoverlapping((header_size as u32).to_le_bytes().as_ptr(), ptr, 4);
        std::ptr::copy_nonoverlapping(1u32.to_le_bytes().as_ptr(), ptr.add(16), 4);
        std::ptr::copy_nonoverlapping(
            wide.as_ptr() as *const u8,
            ptr.add(header_size),
            wide.len() * 2,
        );
        let _ = GlobalUnlock(hmem);

        if open_clipboard_retry() {
            let _ = EmptyClipboard();
            let _ = SetClipboardData(15, Some(windows::Win32::Foundation::HANDLE(hmem.0)));
            let _ = CloseClipboard();
        }
    }
}

#[cfg(target_os = "linux")]
pub fn run_viewer_with_options(opts: ViewerOptions) -> anyhow::Result<()> {
    crate::viewer_linux::run_viewer_with_options_linux(opts)
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn run_viewer_with_options(opts: ViewerOptions) -> anyhow::Result<()> {
    println!("{}", tr!("Connect a VNC client to {} to view macOS on this platform.", opts.vnc_addr));
    Ok(())
}

#[cfg(target_os = "windows")]
fn write_ptr(stream: &mut std::net::TcpStream, mask: u8, x: u16, y: u16) -> std::io::Result<()> {
    let mut pkt = [0u8; 6];
    pkt[0] = 5;
    pkt[1] = mask;
    pkt[2..4].copy_from_slice(&x.to_be_bytes());
    pkt[4..6].copy_from_slice(&y.to_be_bytes());
    std::io::Write::write_all(stream, &pkt)
}

#[cfg(target_os = "windows")]
fn build_fb_update_req(incremental: bool, x: u16, y: u16, w: u16, h: u16) -> [u8; 10] {
    let mut b = [0u8; 10];
    b[0] = 3;
    b[1] = if incremental { 1 } else { 0 };
    b[2..4].copy_from_slice(&x.to_be_bytes());
    b[4..6].copy_from_slice(&y.to_be_bytes());
    b[6..8].copy_from_slice(&w.to_be_bytes());
    b[8..10].copy_from_slice(&h.to_be_bytes());
    b
}

/// The character a key types without Shift, as an X11 keysym.
#[cfg(target_os = "windows")]
fn char_of_key(vk: u32) -> Option<u32> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_CHAR, MapVirtualKeyW};
    // Bit 31 marks a dead key.
    let c = char::from_u32(unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_CHAR) } & 0x7FFF_FFFF)?;
    unicode_to_keysym(c.to_lowercase().next()? as u32)
}

#[cfg(target_os = "windows")]
fn vk_to_x11_keysym(vk: u32) -> Option<u32> {
    Some(match vk {
        0x08 => 0xFF08, // BackSpace
        0x09 => 0xFF09, // Tab
        0x0D => 0xFF0D, // Return
        0x1B => 0xFF1B, // Escape
        0x21 => 0xFF55, // PageUp
        0x22 => 0xFF56, // PageDown
        0x23 => 0xFF57, // End
        0x24 => 0xFF50, // Home
        0x25 => 0xFF51, // Left
        0x26 => 0xFF52, // Up
        0x27 => 0xFF53, // Right
        0x28 => 0xFF54, // Down
        0x2E => 0xFFFF, // Delete
        0x10 => 0xFFE1, // Shift
        0x11 => 0xFFE3, // Control
        0x12 => 0xFFE9, // Alt
        0x5B => 0xFFEB, // Super/Cmd
        0x70..=0x7B => 0xFFBE + (vk - 0x70), // F1..F12
        _ => return None,
    })
}

/// How a same-app secondary macOS window should be presented on the host desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildWindowRole {
    /// Attached modal sheet/alert contained inside the parent window bounds:
    /// keep rendered in-place inside the parent window (no occlusion cover, no separate window,
    /// no auto-tiling) so clicking the parent keeps the dialog visible and focused naturally.
    InPlaceModal,
    /// Attached modal sheet/alert sitting above/centered over a smaller parent window and
    /// extending past one or more edges: render as an owned non-burying overlay anchored to
    /// the parent window so it stays on top of the parent and is never clipped or tiled away.
    OwnedOverlayModal,
    /// Independent secondary window (e.g. Safari Web Inspector, 2nd browser or IDE window):
    /// spawn as its own host window and auto-tile non-overlapping.
    DetachedWindow,
}

/// Pick the primary window index for `app_lower` from a front-to-back `normal_wins` slice.
/// Prefers the largest non-inspector window so a front-most modal alert or sheet (index 0)
/// is never mistaken for the main app window.
pub(crate) fn select_primary_window_index(
    normal_wins: &[&crate::agent_client::GuestWindowInfo],
    app_lower: &str,
) -> Option<usize> {
    let mut best: Option<(usize, u64)> = None;
    for (idx, w) in normal_wins.iter().enumerate() {
        if !w.owner.eq_ignore_ascii_case(app_lower) {
            continue;
        }
        let title_l = w.title.to_ascii_lowercase();
        if title_l.contains("web inspector") || title_l.contains("inspector") {
            continue;
        }
        let area = (w.w as u64) * (w.h as u64);
        if best.map(|(_, ba)| area > ba).unwrap_or(true) {
            best = Some((idx, area));
        }
    }
    best.map(|(i, _)| i)
}

/// Classify a same-app secondary window relative to its primary `parent` window.
pub(crate) fn classify_same_app_child(
    child: &crate::agent_client::GuestWindowInfo,
    parent: &crate::agent_client::GuestWindowInfo,
    child_above_parent: bool,
) -> ChildWindowRole {
    let title_l = child.title.to_ascii_lowercase();
    if title_l.contains("web inspector")
        || title_l.contains("inspector")
        || title_l.contains("developer tools")
    {
        return ChildWindowRole::DetachedWindow;
    }

    let cx0 = child.x;
    let cy0 = child.y;
    let cx1 = child.x + child.w as i32;
    let cy1 = child.y + child.h as i32;
    let px0 = parent.x;
    let py0 = parent.y;
    let px1 = parent.x + parent.w as i32;
    let py1 = parent.y + parent.h as i32;

    let fully_inside_parent = cx0 >= px0 && cy0 >= py0 && cx1 <= px1 && cy1 <= py1;
    let ov_w = (cx1.min(px1) - cx0.max(px0)).max(0) as u64;
    let ov_h = (cy1.min(py1) - cy0.max(py0)).max(0) as u64;
    let overlap_area = ov_w * ov_h;
    let child_area = (child.w as u64) * (child.h as u64);
    let parent_area = ((parent.w as u64) * (parent.h as u64)).max(1);

    // 1. Small alerts / popovers (e.g. App Store 260x248 alert, Xcodes 260x232 alert)
    if child.w < 320 || child.h < 240 {
        if fully_inside_parent {
            return ChildWindowRole::InPlaceModal;
        }
        if overlap_area > 0 || child_above_parent {
            return ChildWindowRole::OwnedOverlayModal;
        }
        return ChildWindowRole::DetachedWindow;
    }

    // A wide list or popover hanging from the parent's toolbar (Safari's address bar
    // suggestions, WSM #162). As a window of its own it took the focus and a taskbar button.
    let in_toolbar_list = cx0 >= px0 - 2 && cy0 >= py0 && cx1 <= px1 + 2 && cy1 <= py1 + 2 && cy0 - py0 <= 140;
    // A window with a title of its own is a document (macOS reports the app's name without one).
    let untitled = child.title.is_empty() || child.title == child.owner;
    if child_above_parent && child.layer == 0 && untitled && in_toolbar_list && child_area * 2 < parent_area {
        return ChildWindowRole::InPlaceModal;
    }

    // 2. Standard macOS modal sheets and dialogs (e.g. App Store "Stay up to date with
    // notifications", Sign In sheets, Open/Save dialogs) sitting above the parent window.
    if child_above_parent && child.w <= 760 && child.h <= 640 {
        let smaller_than_parent =
            child.w + 40 <= parent.w && child.h + 40 <= parent.h && child_area * 100 < parent_area * 70;
        let nearly_inside_parent =
            cx0 >= px0 - 20 && cy0 >= py0 - 20 && cx1 <= px1 + 20 && cy1 <= py1 + 20;

        if smaller_than_parent && fully_inside_parent {
            return ChildWindowRole::InPlaceModal;
        }
        if smaller_than_parent && nearly_inside_parent {
            return ChildWindowRole::OwnedOverlayModal;
        }

        // Oversized modal sheet centered over a compact parent window (e.g. 540x380 modal
        // centered over a resized 500x400 App Store window)
        let child_cx = (cx0 + cx1) / 2;
        let child_cy = (cy0 + cy1) / 2;
        let parent_cx = (px0 + px1) / 2;
        let parent_cy = (py0 + py1) / 2;
        let min_area = child_area.min(parent_area).max(1);
        if (child_cx - parent_cx).abs() <= 72
            && (child_cy - parent_cy).abs() <= 96
            && overlap_area * 100 >= min_area * 55
        {
            return ChildWindowRole::OwnedOverlayModal;
        }
    }

    ChildWindowRole::DetachedWindow
}

/// Compute the centered, aspect-preserving viewport `(offset_x, offset_y, vw, vh)` for
/// presenting a `src_w x src_h` framebuffer inside a `dst_w x dst_h` client area.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn compute_viewport_rect(
    dst_w: i32,
    dst_h: i32,
    src_w: u32,
    src_h: u32,
) -> (f64, f64, f64, f64) {
    let dw = dst_w.max(1) as f64;
    let dh = dst_h.max(1) as f64;
    let sw = src_w.max(1) as f64;
    let sh = src_h.max(1) as f64;
    let scale = (dw / sw).min(dh / sh);
    let vw = (sw * scale).max(1.0);
    let vh = (sh * scale).max(1.0);
    ((dw - vw) * 0.5, (dh - vh) * 0.5, vw, vh)
}

/// Compute the initial window size for the full macOS desktop viewer (`wsm view`),
/// uniformly scaling down to fit inside the host screen while preserving exact aspect ratio
/// so borderless DirectComposition windows never open with transparent side/vertical margins.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn compute_desktop_initial_size(
    fb_w: u32,
    fb_h: u32,
    screen_w: i32,
    screen_h: i32,
) -> (i32, i32) {
    let sw = fb_w.max(640) as f64;
    let sh = fb_h.max(480) as f64;
    let max_w = (screen_w - 80).max(640) as f64;
    let max_h = (screen_h - 80).max(400) as f64;
    let scale = (max_w / sw).min(max_h / sh).min(1.0);
    let w = (sw * scale).round() as i32;
    let h = (sh * scale).round() as i32;
    (w.max(320), h.max(200))
}

/// Constrain a Win32 `WM_SIZING` rectangle `(left, top, right, bottom)` to match the guest
/// framebuffer's aspect ratio `fb_w / fb_h` according to the dragged `WMSZ_*` edge (1..=8).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn compute_aspect_locked_rect(
    edge: u32,
    rect: (i32, i32, i32, i32),
    fb_w: u32,
    fb_h: u32,
    min_w: i32,
    min_h: i32,
) -> (i32, i32, i32, i32) {
    let (mut left, mut top, mut right, mut bottom) = rect;
    let sw = fb_w.max(1) as f64;
    let sh = fb_h.max(1) as f64;
    let aspect = sw / sh;
    let eff_min_w = min_w.max(((min_h as f64) * aspect).round() as i32).max(1);
    let eff_min_h = min_h.max(((min_w as f64) / aspect).round() as i32).max(1);

    match edge {
        // WMSZ_LEFT (1)
        1 => {
            let w = (right - left).max(eff_min_w);
            let h = ((w as f64) / aspect).round() as i32;
            left = right - w;
            bottom = top + h.max(eff_min_h);
        }
        // WMSZ_RIGHT (2)
        2 => {
            let w = (right - left).max(eff_min_w);
            let h = ((w as f64) / aspect).round() as i32;
            right = left + w;
            bottom = top + h.max(eff_min_h);
        }
        // WMSZ_TOP (3)
        3 => {
            let h = (bottom - top).max(eff_min_h);
            let w = ((h as f64) * aspect).round() as i32;
            top = bottom - h;
            right = left + w.max(eff_min_w);
        }
        // WMSZ_BOTTOM (6)
        6 => {
            let h = (bottom - top).max(eff_min_h);
            let w = ((h as f64) * aspect).round() as i32;
            bottom = top + h;
            right = left + w.max(eff_min_w);
        }
        // Corners: WMSZ_TOPLEFT (4), WMSZ_TOPRIGHT (5), WMSZ_BOTTOMLEFT (7), WMSZ_BOTTOMRIGHT (8)
        4 | 5 | 7 | 8 => {
            let cur_w = (right - left).max(eff_min_w) as f64;
            let cur_h = (bottom - top).max(eff_min_h) as f64;
            let scale = ((cur_w / sw) + (cur_h / sh)) * 0.5;
            let w = ((sw * scale).round() as i32).max(eff_min_w);
            let h = (((w as f64) / aspect).round() as i32).max(eff_min_h);
            match edge {
                4 => {
                    left = right - w;
                    top = bottom - h;
                }
                5 => {
                    right = left + w;
                    top = bottom - h;
                }
                7 => {
                    left = right - w;
                    bottom = top + h;
                }
                _ => {
                    right = left + w;
                    bottom = top + h;
                }
            }
        }
        _ => {}
    }

    (left, top, right, bottom)
}

/// Shrink an aspect-locked `WM_SIZING` rectangle so it never exceeds the window's maximum
/// tracking size (`max_w x max_h`), keeping the edge opposite the dragged one anchored.
/// Without this Windows clamps only the overflowing axis after `WM_SIZING`, breaking the ratio.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn fit_aspect_rect_within(
    edge: u32,
    rect: (i32, i32, i32, i32),
    fb_w: u32,
    fb_h: u32,
    max_w: i32,
    max_h: i32,
) -> (i32, i32, i32, i32) {
    let (left, top, right, bottom) = rect;
    let w = right - left;
    let h = bottom - top;
    if max_w <= 0 || max_h <= 0 || (w <= max_w && h <= max_h) {
        return rect;
    }
    let aspect = fb_w.max(1) as f64 / fb_h.max(1) as f64;
    let mut nw = w.min(max_w);
    let mut nh = ((nw as f64) / aspect).round() as i32;
    if nh > max_h {
        nh = max_h;
        nw = ((nh as f64) * aspect).round() as i32;
    }
    // WMSZ_LEFT (1), WMSZ_TOPLEFT (4), WMSZ_BOTTOMLEFT (7) keep the right edge fixed;
    // WMSZ_TOP (3), WMSZ_TOPLEFT (4), WMSZ_TOPRIGHT (5) keep the bottom edge fixed.
    let anchor_right = matches!(edge, 1 | 4 | 7);
    let anchor_bottom = matches!(edge, 3..=5);
    let (nl, nr) = if anchor_right {
        (right - nw, right)
    } else {
        (left, left + nw)
    };
    let (nt, nb) = if anchor_bottom {
        (bottom - nh, bottom)
    } else {
        (top, top + nh)
    };
    (nl, nt, nr, nb)
}

/// How the presenter places the source image inside the host client area. Input mapping must
/// use exactly the same layout, otherwise clicks land somewhere other than where they appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) enum PresentLayout {
    /// 1:1 pixels at offset `ox`, `oy` (seamless app window, not maximized).
    OneToOne { ox: i32, oy: i32 },
    /// Centered, uniformly scaled and letterboxed (DirectComposition scaled path).
    Fit,
    /// Non-uniform stretch to fill the client area (GDI `StretchDIBits` fallback).
    Stretch,
}

/// Mirror of the layout decision in `blit_viewer_frame` (both the DirectComposition and
/// GDI branches): seamless and not maximized is 1:1, otherwise DComp letterboxes and GDI
/// stretches.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn present_layout(
    use_dcomp: bool,
    is_seamless: bool,
    zoomed: bool,
    (anchor_right, anchor_bottom): (bool, bool),
    dst: (i32, i32),
    src: (i32, i32),
) -> PresentLayout {
    if is_seamless && !zoomed {
        PresentLayout::OneToOne {
            ox: if anchor_right { dst.0 - src.0 } else { 0 },
            oy: if anchor_bottom { dst.1 - src.1 } else { 0 },
        }
    } else if use_dcomp {
        PresentLayout::Fit
    } else {
        PresentLayout::Stretch
    }
}

/// Map a client-area point to source-image pixel coordinates for `layout`.
/// `OneToOne` returns the raw (unclamped) offset point. `Fit` returns `None` for points in
/// the letterbox bars unless `allow_outside` is set (then the point is clamped onto the image,
/// which is only wanted while a button is held so releases are never lost).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn map_client_to_source(
    layout: PresentLayout,
    cx: i32,
    cy: i32,
    dst_w: i32,
    dst_h: i32,
    src_w: u32,
    src_h: u32,
    allow_outside: bool,
) -> Option<(i32, i32)> {
    let sw = src_w.max(1) as i32;
    let sh = src_h.max(1) as i32;
    match layout {
        PresentLayout::OneToOne { ox, oy } => Some((cx - ox, cy - oy)),
        PresentLayout::Fit => {
            let (ox, oy, vw, vh) = compute_viewport_rect(dst_w, dst_h, src_w, src_h);
            let fx = cx as f64 + 0.5 - ox;
            let fy = cy as f64 + 0.5 - oy;
            let inside = fx >= 0.0 && fy >= 0.0 && fx < vw && fy < vh;
            if !inside && !allow_outside {
                return None;
            }
            let rx = ((fx / vw).clamp(0.0, 1.0) * sw as f64) as i32;
            let ry = ((fy / vh).clamp(0.0, 1.0) * sh as f64) as i32;
            Some((rx.clamp(0, sw - 1), ry.clamp(0, sh - 1)))
        }
        PresentLayout::Stretch => {
            let dw = dst_w.max(1) as f64;
            let dh = dst_h.max(1) as f64;
            let rx = (((cx as f64 + 0.5) / dw).clamp(0.0, 1.0) * sw as f64) as i32;
            let ry = (((cy as f64 + 0.5) / dh).clamp(0.0, 1.0) * sh as f64) as i32;
            Some((rx.clamp(0, sw - 1), ry.clamp(0, sh - 1)))
        }
    }
}

/// Borderless resize edges, independent of the Win32 `HT*` constants so it is testable anywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) enum ResizeEdge {
    Left,
    Right,
    Top,
    TopLeft,
    TopRight,
    Bottom,
    BottomLeft,
    BottomRight,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl ResizeEdge {
    /// The edge of a `WMSZ_*` code.
    pub(crate) fn from_wmsz(code: u32) -> Option<Self> {
        Some(match code {
            1 => Self::Left,
            2 => Self::Right,
            3 => Self::Top,
            4 => Self::TopLeft,
            5 => Self::TopRight,
            6 => Self::Bottom,
            7 => Self::BottomLeft,
            8 => Self::BottomRight,
            _ => return None,
        })
    }

    pub(crate) fn is_left(self) -> bool {
        matches!(self, Self::Left | Self::TopLeft | Self::BottomLeft)
    }

    pub(crate) fn is_right(self) -> bool {
        matches!(self, Self::Right | Self::TopRight | Self::BottomRight)
    }

    pub(crate) fn is_top(self) -> bool {
        matches!(self, Self::Top | Self::TopLeft | Self::TopRight)
    }

    pub(crate) fn is_bottom(self) -> bool {
        matches!(self, Self::Bottom | Self::BottomLeft | Self::BottomRight)
    }

    /// Where macOS takes hold of this edge of the window `c`. The square corner of a window lies
    /// outside its rounded one (26 points in macOS 26), where macOS finds no window to resize, so
    /// a corner is held a little further in (after WSM PR #290).
    #[cfg(any(windows, test))]
    pub(crate) fn grab_point(self, c: CropRect) -> (i32, i32) {
        let (x, y, w, h) = (c.x as i32, c.y as i32, c.w as i32, c.h as i32);
        let corner = (self.is_left() || self.is_right()) && (self.is_top() || self.is_bottom());
        let inset = if corner { 6.min(w / 4).min(h / 4) } else { 0 };
        let along = |low: bool, high: bool, at: i32, len: i32| match (low, high) {
            (true, _) => at + inset,
            (_, true) => at + len - 1 - inset,
            _ => at + len / 2,
        };
        (along(self.is_left(), self.is_right(), x, w), along(self.is_top(), self.is_bottom(), y, h))
    }

    /// Where the pointer is after the window, `start` before, became `dw` wider and `dh` higher.
    #[cfg(any(windows, test))]
    pub(crate) fn drag_point(self, start: CropRect, dw: i32, dh: i32) -> (i32, i32) {
        let (x, y) = self.grab_point(start);
        let by = |low: bool, high: bool, d: i32| if low { -d } else if high { d } else { 0 };
        (x + by(self.is_left(), self.is_right(), dw), y + by(self.is_top(), self.is_bottom(), dh))
    }
}

/// Edge hit-test for a single app's window: as on the desktop, but below the top band the title
/// bar's height is left to macOS (traffic lights, toolbar) and to moving the window.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn seamless_resize_hit(x: i32, y: i32, cw: i32, ch: i32) -> Option<ResizeEdge> {
    desktop_resize_hit(x, y, cw, ch).filter(|e| e.is_top() || y > 52)
}

/// Thin top resize band for the full desktop viewer: the macOS menu bar (Apple logo, app menus,
/// status items) lives at the very top of the image, so anything thicker steals its clicks.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const DESKTOP_TOP_BAND: i32 = 4;

/// Edge hit-test for the borderless full macOS desktop viewer (`wsm view`) in client pixels.
/// Sides and bottom use a 10px band with 16px corners; the top uses a 4px band and its corners
/// never extend below that band.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn desktop_resize_hit(x: i32, y: i32, cw: i32, ch: i32) -> Option<ResizeEdge> {
    let band = 10;
    let corner = 16;
    let l = x < band;
    let r = x >= cw - band;
    let cl = x < corner;
    let cr = x >= cw - corner;
    let t = y < DESKTOP_TOP_BAND;
    let b = y >= ch - band;
    let cb = y >= ch - corner;
    if t && cl {
        return Some(ResizeEdge::TopLeft);
    }
    if t && cr {
        return Some(ResizeEdge::TopRight);
    }
    if cb && cl {
        return Some(ResizeEdge::BottomLeft);
    }
    if cb && cr {
        return Some(ResizeEdge::BottomRight);
    }
    if t {
        return Some(ResizeEdge::Top);
    }
    if b {
        return Some(ResizeEdge::Bottom);
    }
    if l {
        return Some(ResizeEdge::Left);
    }
    if r {
        return Some(ResizeEdge::Right);
    }
    None
}

/// Accumulate a wheel delta (`WHEEL_DELTA` = 120 per detent) and return how many whole RFB
/// notches to emit (signed). High-resolution touchpads send many small deltas; reversing
/// direction discards the opposite-direction remainder.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn accumulate_wheel(acc: &mut i32, delta: i32) -> i32 {
    if (*acc > 0 && delta < 0) || (*acc < 0 && delta > 0) {
        *acc = 0;
    }
    *acc = acc.saturating_add(delta);
    let notches = *acc / 120;
    *acc -= notches * 120;
    notches
}

/// Feed one UTF-16 code unit from `WM_CHAR` and return a complete Unicode scalar when available
/// (BMP characters directly; supplementary characters once both surrogates have arrived).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn feed_utf16_unit(pending_high: &mut Option<u16>, unit: u32) -> Option<u32> {
    let unit = (unit & 0xFFFF) as u16;
    match unit {
        0xD800..=0xDBFF => {
            *pending_high = Some(unit);
            None
        }
        0xDC00..=0xDFFF => {
            let high = pending_high.take()?;
            Some(0x10000 + (((high as u32) - 0xD800) << 10) + ((unit as u32) - 0xDC00))
        }
        _ => {
            *pending_high = None;
            Some(unit as u32)
        }
    }
}

/// Convert a Unicode scalar to an X11 keysym for RFB `KeyEvent`. Control characters return
/// `None` (Return, Tab, Backspace, Escape are sent from `WM_KEYDOWN` instead).
/// Latin-1 maps 1:1; everything else uses the `0x01000000 | codepoint` Unicode keysym range.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn unicode_to_keysym(cp: u32) -> Option<u32> {
    match cp {
        0x20..=0x7E | 0xA0..=0xFF => Some(cp),
        0x00..=0x1F | 0x7F..=0x9F | 0xD800..=0xDFFF => None,
        0x100..=0x10FFFF => Some(0x0100_0000 | cp),
        _ => None,
    }
}

/// AltGr on Windows is delivered as a synthetic left-Ctrl key message immediately followed by
/// an extended (right) Alt message carrying the same timestamp. Returns true when the current
/// key message is that synthetic left Ctrl.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn is_altgr_synthetic_ctrl(
    vk: u32,
    extended: bool,
    time: u32,
    next: Option<(u32, bool, u32)>,
) -> bool {
    const VK_CONTROL: u32 = 0x11;
    const VK_MENU: u32 = 0x12;
    if vk != VK_CONTROL || extended {
        return false;
    }
    matches!(next, Some((nvk, true, ntime)) if nvk == VK_MENU && ntime == time)
}

/// Pick the RFB security type. Only `None` (1) is implemented; VNC password authentication
/// (type 2) and other schemes are rejected with an actionable error.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn choose_rfb_security(offered: &[u8]) -> Result<u8, String> {
    if offered.contains(&1) {
        return Ok(1);
    }
    let pw_hint = if offered.contains(&2) {
        " The server requires VNC password authentication (type 2), which the Orchard viewer does not support:"
    } else {
        ""
    };
    Err(format!(
        "VNC server does not offer security type None (offered types: {offered:?}).{pw_hint} \
         run the QEMU display without a VNC password on loopback (e.g. -vnc 127.0.0.1:0)."
    ))
}

/// Read and discard exactly `len` bytes without allocating a buffer of that size.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn discard_exact<R: std::io::Read>(r: &mut R, len: u64) -> std::io::Result<()> {
    let copied = std::io::copy(&mut <&mut R as std::io::Read>::take(r, len), &mut std::io::sink())?;
    if copied != len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "RFB stream ended early",
        ));
    }
    Ok(())
}

/// Read an RFB failure reason (`u32` length + text), keeping at most 4 KiB of it.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn read_rfb_reason<R: std::io::Read>(r: &mut R) -> String {
    let mut len_b = [0u8; 4];
    if r.read_exact(&mut len_b).is_err() {
        return "no reason given".to_string();
    }
    let len = u32::from_be_bytes(len_b) as u64;
    let keep = len.min(4096);
    let mut buf = vec![0u8; keep as usize];
    if r.read_exact(&mut buf).is_err() {
        return "no reason given".to_string();
    }
    let _ = discard_exact(r, len - keep);
    String::from_utf8_lossy(&buf).trim().to_string()
}

/// Pack framebuffer dimensions for lock-free reads from the UI thread.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn pack_dims(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | (h as u64)
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn unpack_dims(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32)
}

/// Upper bound for UI-thread waits on the shared framebuffer lock. The RFB reader only holds
/// it for short memcpys, so a few milliseconds of polling nearly always succeeds without the
/// window procedure ever blocking (or deadlocking on a re-entrant lock held by this thread).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const UI_LOCK_BUDGET: std::time::Duration = std::time::Duration::from_millis(12);

/// Acquire `m` by polling `try_lock` for at most `budget`. A plain `try_lock` silently gives
/// up whenever the reader thread happens to be copying a rect; this retries until the lock
/// frees, and returns `None` only when it is still held after `budget`. Poisoning is ignored.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn lock_within<T>(
    m: &std::sync::Mutex<T>,
    budget: std::time::Duration,
) -> Option<std::sync::MutexGuard<'_, T>> {
    use std::sync::TryLockError;
    let start = std::time::Instant::now();
    let mut spins = 0u32;
    loop {
        match m.try_lock() {
            Ok(g) => return Some(g),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        if start.elapsed() >= budget {
            return None;
        }
        spins += 1;
        if spins < 64 {
            std::thread::yield_now();
        } else {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    }
}

/// Height (guest pixels) of the macOS menu bar strip that the full desktop viewer may use as
/// a host-window drag area.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const DESKTOP_MENUBAR_SRC_H: i32 = 24;

/// Half-width (guest pixels) of the neighbourhood that must be empty around a menu bar point.
/// macOS menu titles and status items pad their hit areas by roughly 8-10px, so 14px keeps a
/// drag well clear of anything clickable.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const DESKTOP_MENUBAR_HALF_W: i32 = 14;

/// True when guest pixel `(x, y)` of a 32bpp framebuffer (`fw` x `fh`) lies in an empty stretch
/// of the macOS menu bar: across the bar's full height and +-`DESKTOP_MENUBAR_HALF_W` pixels
/// around `x` there are no edges (no Apple logo, menu titles, status icons or clock). Only such
/// spots may act as `HTCAPTION`; everything else in the menu bar must reach macOS.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn desktop_menubar_is_empty(px: &[u8], size: (u32, u32), density: u32, x: i32, y: i32) -> bool {
    let (fw, fh) = (size.0 as i32, size.1 as i32);
    let d = density as usize;
    let bar_h = DESKTOP_MENUBAR_SRC_H.min(fh);
    if fw <= 0 || bar_h < 4 || x < 0 || y < 0 || x >= fw || y >= bar_h {
        return false;
    }
    if px.len() < (fw as usize * d) * (bar_h as usize * d) * 4 {
        return false;
    }
    let at = |xx: i32, yy: i32| -> &[u8] {
        let off = (yy as usize * d * fw as usize * d + xx as usize * d) * 4;
        &px[off..off + 3]
    };
    let diff = |a: &[u8], b: &[u8]| -> i32 {
        a.iter()
            .zip(b)
            .map(|(p, q)| (*p as i32 - *q as i32).abs())
            .max()
            .unwrap_or(0)
    };
    // Skip the outermost rows (screen edge, bottom separator line of the bar).
    let y0 = 1;
    let y1 = bar_h - 2;
    let x0 = (x - DESKTOP_MENUBAR_HALF_W).max(0);
    let x1 = (x + DESKTOP_MENUBAR_HALF_W).min(fw - 1);
    for yy in y0..=y1 {
        for xx in x0..=x1 {
            let p = at(xx, yy);
            if xx < x1 && diff(p, at(xx + 1, yy)) > 10 {
                return false;
            }
            if yy < y1 && diff(p, at(xx, yy + 1)) > 10 {
                return false;
            }
        }
    }
    true
}

/// Whether a `WM_SYSCHAR` code unit should be typed into macOS. `WM_SYSCHAR` arrives for
/// Alt+key: the matching Alt (Option) key is already held in macOS via `WM_SYSKEYDOWN`, so
/// typing the plain character yields the Option-modified character (Option+e, Option+a = a-ring)
/// exactly like a Mac keyboard. Real Ctrl+Alt chords are already sent as Cmd chords from
/// `WM_SYSKEYDOWN`, and control characters (Alt+Backspace, Alt+Enter) are sent as keys, so
/// both are skipped here. While AltGr is held the unit is the composed character and is
/// typed as-is (AltGr itself is never forwarded, so it can never become Cmd or Option).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn syschar_should_type(unit: u32, altgr_active: bool, ctrl_down: bool) -> bool {
    let unit = unit & 0xFFFF;
    if unit < 0x20 || unit == 0x7F {
        return false;
    }
    altgr_active || !ctrl_down
}

#[cfg(test)]
mod tests {
    use super::{
        ChildWindowRole, DESKTOP_TOP_BAND, PopupWin, PresentLayout, ResizeEdge, accumulate_wheel,
        choose_rfb_security, classify_same_app_child, compute_aspect_locked_rect,
        compute_desktop_initial_size, compute_viewport_rect, desktop_resize_hit, discard_exact,
        feed_utf16_unit, fit_aspect_rect_within, is_altgr_synthetic_ctrl, map_client_to_source,
        pack_dims, present_layout, read_rfb_reason, select_primary_window_index,
        unicode_to_keysym, unpack_dims,
    };
    use super::{
        DESKTOP_MENUBAR_HALF_W, DESKTOP_MENUBAR_SRC_H, desktop_menubar_is_empty, lock_within,
        syschar_should_type,
    };
    use crate::agent_client::GuestWindowInfo;

    #[test]
    fn retina_pixels_map_to_points() {
        use super::{CropRect, snapshot_points, to_points};
        // Partly touched points count as damaged, also at the far edge.
        assert_eq!(to_points(CropRect::new(3, 4, 4, 1), 2), CropRect::new(1, 2, 3, 1));
        assert_eq!(to_points(CropRect::new(0, 0, 3840, 2160), 2), CropRect::new(0, 0, 1920, 1080));
        assert_eq!(to_points(CropRect::new(3, 4, 5, 6), 1), CropRect::new(3, 4, 5, 6));
        assert!(to_points(CropRect::new(3, 4, 0, 1), 2).is_empty());

        let px: Vec<u8> = (0..4 * 4).flat_map(|i| [i as u8; 4]).collect();
        let mut out = Vec::new();
        snapshot_points(&px, 4, 2, 2, 2, &mut out);
        assert_eq!(out, [[0u8; 4], [2; 4], [8; 4], [10; 4]].concat());
        snapshot_points(&px, 4, 1, 4, 2, &mut out);
        assert_eq!(out, px[..32]);
    }

    #[test]
    fn damage_redraws_only_the_destination_view() {
        use super::{CropRect, affects_view};
        let crop = Some(CropRect::new(100, 50, 800, 600));
        let menu = CropRect::new(100, 0, 800, 50);
        assert!(!affects_view(crop, menu));
        assert!(affects_view(None, menu));
        assert!(!affects_view(crop, CropRect::new(900, 50, 40, 80)));
        assert!(!affects_view(crop, CropRect::new(100, 650, 40, 80)));
        assert!(!affects_view(crop, CropRect::new(120, 80, 0, 1)));
        assert!(affects_view(crop, CropRect::new(99, 49, 2, 2)));
        assert!(affects_view(crop, CropRect::new(899, 649, 2, 2)));
        assert!(affects_view(crop, CropRect::new(0, 0, 1920, 1080)));
    }

    #[test]
    fn caption_snapshot_keeps_every_row_sampled_at_the_lower_edge() {
        use super::{CAPTION_HEIGHT, CAPTION_RADIUS_Y, caption_snapshot_rows};
        for height in [1, 55, 56, 60, 61, 62, 1080, 2160] {
            let rows = caption_snapshot_rows(height);
            assert!(rows <= height);
            for y in 0..height.min(CAPTION_HEIGHT) {
                let last = y + CAPTION_RADIUS_Y as usize + 1;
                assert!(last.min(height - 1) < rows);
            }
        }
        assert_eq!(caption_snapshot_rows(2160), 62);
    }

    /// Run with `cargo test -p wsm-cli --release bench_caption_copy -- --ignored --nocapture`.
    #[test]
    #[ignore = "synthetic copy benchmark, excludes RFB decoding and GPU presentation"]
    fn bench_caption_copy() {
        use super::caption_snapshot_rows;
        use std::hint::black_box;
        use std::time::Instant;

        let (width, height, frames) = (1920, 1080, 120);
        let source = vec![0x7fu8; width * height * 4];
        for rows in [height, caption_snapshot_rows(height)] {
            let bytes = rows * width * 4;
            let mut snapshot = vec![0u8; bytes];
            snapshot.copy_from_slice(&source[..bytes]);
            let start = Instant::now();
            for _ in 0..frames {
                snapshot.copy_from_slice(black_box(&source[..bytes]));
                black_box(&snapshot);
            }
            println!("{frames} snapshots of {width}x{rows}, {} bytes in {:?}", frames * bytes, start.elapsed());
        }
    }

    #[test]
    fn popup_clips_all_four_edges_and_skips_invisible_windows() {
        let mut p = PopupWin { id: 1, x: -30, y: -15, w: 210, h: 95, menubar_child: false, layer: 0 };
        assert!(p.clip_to_frame(160, 70));
        assert_eq!((p.x, p.y, p.w, p.h), (0, 0, 160, 70));
        assert!(!PopupWin { x: -160, ..p }.clip_to_frame(160, 70));
        assert!(!PopupWin { y: 70, ..p }.clip_to_frame(160, 70));
        assert!(!PopupWin { x: i32::MAX, w: u32::MAX, ..p }.clip_to_frame(160, 70));
    }

    #[test]
    fn popup_projection_matches_letterboxed_app_and_input() {
        let p = PopupWin { id: 1, x: 200, y: 150, w: 200, h: 100, menubar_child: false, layer: 0 };
        let crop = (100, 50, 800, 600);
        let client = (1600, 900);
        let (x, y, w, h) = p.client_rect(PresentLayout::Fit, client, crop);
        assert_eq!((x, y, w, h), (350, 150, 300, 150));
        // The same point resolves to the same guest pixel through either window.
        for (cx, cy) in [(0, 0), (150, 75), (299, 149)] {
            let (rx, ry) = map_client_to_source(
                PresentLayout::Fit, x + cx, y + cy, client.0, client.1, crop.2, crop.3, false,
            ).unwrap();
            let (dx, dy) = map_client_to_source(
                PresentLayout::Stretch, cx, cy, w, h, p.w, p.h, true,
            ).unwrap();
            assert_eq!((rx + crop.0 as i32, ry + crop.1 as i32), (p.x + dx, p.y + dy));
        }
        assert_eq!(p.client_rect(PresentLayout::Stretch, client, crop), (200, 150, 400, 150));
        assert_eq!(p.client_rect(PresentLayout::OneToOne { ox: 0, oy: 0 }, client, crop), (100, 100, 200, 100));
    }

    #[test]
    fn fractional_scale_keeps_adjacent_popup_edges_together() {
        let p = PopupWin { id: 1, x: 9, y: 12, w: 101, h: 80, menubar_child: false, layer: 0 };
        let next = PopupWin { id: 2, x: 110, ..p };
        let project = |popup: PopupWin| popup.client_rect(PresentLayout::Fit, (1000, 750), (0, 0, 800, 600));
        let (x, _, width, _) = project(p);
        assert_eq!(x + width, project(next).0);
    }

    #[allow(clippy::too_many_arguments)]
    fn mk(id: u32, owner: &str, title: &str, x: i32, y: i32, w: u32, h: u32, layer: i32) -> GuestWindowInfo {
        GuestWindowInfo {
            id,
            owner: owner.to_string(),
            title: title.to_string(),
            x,
            y,
            w,
            h,
            layer,
        }
    }

    #[test]
    fn detached_terminal_preserves_config_and_opens_a_gui_window() {
        use clap::Parser;
        use std::path::Path;
        let config = Path::new("Other VM/wsm.toml");
        let cmd = super::detached_command(Path::new("wsm"), Some(config), "Terminal",
            super::BoundWindow { id: 71, handoff: false }, true);
        let cli = crate::Cli::try_parse_from(std::iter::once(cmd.get_program()).chain(cmd.get_args())).unwrap();
        assert_eq!(cli.config.as_deref(), Some(config));
        assert!(matches!(cli.command, crate::Commands::Run {
            gui: true, win_frame: true, window_id: Some(71), handoff: false, target, args,
        } if target == "Terminal" && args.is_empty()));
    }

    #[test]
    fn menu_requires_a_new_guest_confirmation_after_host_focus_changes() {
        use std::time::{Duration, Instant};
        let stale = Instant::now() - Duration::from_secs(1);
        let mut focus = super::MenuFocus::default();
        focus.observe(Instant::now(), true);
        assert!(!focus.allowed);
        focus.set_focus(true);
        focus.observe(stale, true);
        assert!(!focus.allowed);
        focus.observe(Instant::now(), true);
        assert!(focus.allowed);
        focus.observe(Instant::now(), false);
        assert!(!focus.allowed);
        focus.observe(Instant::now(), true);
        assert!(focus.allowed);
        focus.set_focus(false);
        assert!(!focus.allowed);
        focus.set_focus(true);
        assert!(!focus.allowed);
    }

    #[test]
    fn detached_inspector_collects_its_off_crop_menu_but_not_the_parent_dialog() {
        let windows = [
            mk(44, "Finder", "Other", 402, 330, 210, 90, 101),
            mk(43, "Safari", "Inspect", 402, 330, 210, 90, 101),
            mk(42, "Safari", "Save", 375, 305, 260, 232, 3),
            mk(41, "Safari", "Web Inspector", 100, 100, 300, 320, 0),
        ];
        let popups = super::app_popups(&windows, &windows[3], true, 25, false);
        assert_eq!(popups, [PopupWin {
            id: 43, x: 402, y: 330, w: 210, h: 90, menubar_child: false, layer: 101,
        }]);
    }

    #[test]
    fn nested_menu_inherits_bar_anchor_and_stacks_above_parent() {
        let windows = [
            mk(3, "Safari", "Recent", 225, 130, 240, 130, 101),
            mk(2, "Safari", "File", 25, 25, 210, 200, 101),
            mk(1, "Safari", "Browser", 80, 60, 700, 420, 0),
        ];
        for detached in [false, true] {
            let popups = super::app_popups(&windows, &windows[2], detached, 25, false);
            assert_eq!(popups.iter().map(|p| p.id).collect::<Vec<_>>(), [2, 3]);
            assert!(popups.iter().all(|p| p.menubar_child));
        }
    }

    #[test]
    fn overlay_damage_is_independent_of_app_damage_and_retries_failed_frames() {
        use super::{CropRect, affects_view, repaint_overlay};
        let app = CropRect::new(100, 100, 300, 320);
        let menu = CropRect::new(402, 330, 210, 90);
        let empty = CropRect::default();
        let hover = CropRect::new(410, 335, 20, 10);
        assert!(!affects_view(Some(app), hover));
        assert!(repaint_overlay(Some(menu), menu, hover));
        assert!(repaint_overlay(Some(menu), menu, hover.union(&app)));
        assert!(!repaint_overlay(Some(menu), menu, app));
        assert!(!repaint_overlay(Some(menu), menu, empty));
        assert!(repaint_overlay(None, menu, empty));
        assert!(repaint_overlay(Some(menu), CropRect { x: 410, ..menu }, empty));
    }

    #[test]
    fn app_store_notifications_dialog_renders_in_place_inside_parent() {
        let store = mk(52, "App Store", "App Store", 370, 108, 1180, 724, 0);
        // "Stay up to date with notifications" modal dialog centered inside App Store
        let notif_dialog = mk(62, "App Store", "", 730, 300, 460, 340, 0);
        assert_eq!(
            classify_same_app_child(&notif_dialog, &store, true),
            ChildWindowRole::InPlaceModal
        );
    }

    #[test]
    fn app_store_small_alert_renders_in_place_and_primary_selection_ignores_it() {
        let alert = mk(61, "App Store", "", 830, 346, 260, 248, 0);
        let store = mk(52, "App Store", "App Store", 370, 108, 1180, 724, 0);
        assert_eq!(
            classify_same_app_child(&alert, &store, true),
            ChildWindowRole::InPlaceModal
        );
        // Alert sits at z-index 0 (above App Store at z-index 1), yet primary selection must pick App Store
        let wins = [&alert, &store];
        assert_eq!(select_primary_window_index(&wins, "app store"), Some(1));
    }

    #[test]
    fn oversized_modal_dialog_over_small_parent_uses_owned_overlay() {
        let small_store = mk(52, "App Store", "App Store", 500, 200, 520, 400, 0);
        // 560x360 modal centered over a narrower 520x400 parent overflows left & right by 20px
        let sheet = mk(63, "App Store", "", 480, 220, 560, 360, 0);
        assert_eq!(
            classify_same_app_child(&sheet, &small_store, true),
            ChildWindowRole::OwnedOverlayModal
        );
    }

    #[test]
    fn safari_web_inspector_stays_detached_window() {
        let safari = mk(540, "Safari", "Safari", 0, 25, 1116, 960, 0);
        let inspector = mk(541, "Safari", "Safari", 1120, 25, 800, 1055, 0);
        assert_eq!(
            classify_same_app_child(&inspector, &safari, true),
            ChildWindowRole::DetachedWindow
        );
        let titled_inspector = mk(542, "Safari", "Web Inspector - Example", 100, 100, 500, 400, 0);
        assert_eq!(
            classify_same_app_child(&titled_inspector, &safari, true),
            ChildWindowRole::DetachedWindow
        );
    }

    #[test]
    fn second_browser_or_vscode_window_stays_detached_window() {
        let code1 = mk(66, "Code", "Code", 360, 140, 1200, 800, 0);
        let code2 = mk(67, "Code", "Code", 400, 170, 1200, 800, 0);
        assert_eq!(
            classify_same_app_child(&code2, &code1, true),
            ChildWindowRole::DetachedWindow
        );
    }

    #[test]
    fn wide_toolbar_list_stays_in_its_window() {
        let safari = mk(540, "Safari", "Safari", 100, 25, 1600, 1000, 0);
        let list = mk(541, "Safari", "", 300, 80, 1000, 420, 0);
        assert_eq!(classify_same_app_child(&list, &safari, true), ChildWindowRole::InPlaceModal);
        let named = mk(541, "Safari", "Safari", 300, 80, 1000, 420, 0);
        assert_eq!(classify_same_app_child(&named, &safari, true), ChildWindowRole::InPlaceModal);
        // A smaller document over a larger one.
        let document = mk(541, "Safari", "Notes.pdf", 300, 80, 1000, 420, 0);
        assert_eq!(classify_same_app_child(&document, &safari, true), ChildWindowRole::DetachedWindow);
        // Too low under the toolbar, or half the window: a window of its own.
        let low = mk(542, "Safari", "", 300, 200, 1000, 420, 0);
        assert_eq!(classify_same_app_child(&low, &safari, true), ChildWindowRole::DetachedWindow);
        let large = mk(543, "Safari", "", 150, 80, 1500, 700, 0);
        assert_eq!(classify_same_app_child(&large, &safari, true), ChildWindowRole::DetachedWindow);
        assert_eq!(classify_same_app_child(&list, &safari, false), ChildWindowRole::DetachedWindow);
    }

    #[test]
    fn dialog_behind_parent_is_not_classified_as_in_place_modal() {
        let store = mk(52, "App Store", "App Store", 370, 108, 1180, 724, 0);
        let other = mk(70, "App Store", "", 730, 300, 460, 340, 0);
        assert_eq!(
            classify_same_app_child(&other, &store, false),
            ChildWindowRole::DetachedWindow
        );
    }

    #[test]
    fn desktop_initial_size_preserves_aspect_ratio_without_transparent_margins() {
        // 1920x1080 guest on a 1920x1080 host must fit inside 1840x1000 with exact 16:9 ratio
        let (w, h) = compute_desktop_initial_size(1920, 1080, 1920, 1080);
        assert_eq!((w, h), (1778, 1000));
        let (ox, oy, vw, vh) = compute_viewport_rect(w, h, 1920, 1080);
        assert!(ox.abs() < 1.0 && oy.abs() < 1.0);
        assert!((vw - w as f64).abs() < 1.0 && (vh - h as f64).abs() < 1.0);

        // 1920x1080 guest on a 2560x1440 host opens 1:1
        assert_eq!(
            compute_desktop_initial_size(1920, 1080, 2560, 1440),
            (1920, 1080)
        );
    }

    #[test]
    fn aspect_locked_rect_supports_all_eight_edges_and_corners() {
        // Dragging right edge inward from 1920x1080 -> 1280 width adjusts bottom to 720 height
        let r = compute_aspect_locked_rect(2, (100, 100, 1380, 1180), 1920, 1080, 320, 200);
        assert_eq!(r, (100, 100, 1380, 820));

        // Dragging bottom edge upward adjusts width proportionally
        let b = compute_aspect_locked_rect(6, (100, 100, 2020, 640), 1920, 1080, 320, 200);
        assert_eq!(b, (100, 100, 1060, 640));

        // Dragging top edge downward keeps bottom anchored and adjusts width proportionally
        let t = compute_aspect_locked_rect(3, (100, 540, 2020, 1080), 1920, 1080, 320, 200);
        assert_eq!(t, (100, 540, 1060, 1080));

        // Dragging top-left corner keeps bottom-right anchored
        let tl = compute_aspect_locked_rect(4, (400, 280, 1680, 1000), 1920, 1080, 320, 200);
        assert_eq!(tl.2, 1680);
        assert_eq!(tl.3, 1000);
        assert_eq!((tl.2 - tl.0, tl.3 - tl.1), (1280, 720));

        // Enforces minimum size while preserving aspect ratio
        let tiny = compute_aspect_locked_rect(8, (0, 0, 100, 50), 1920, 1080, 320, 200);
        assert!(tiny.2 - tiny.0 >= 320);
        assert!(tiny.3 - tiny.1 >= 200);
    }

    #[test]
    fn aspect_rect_is_shrunk_to_max_track_size_without_breaking_ratio() {
        // 16:10 guest dragged by the right edge to 1940 wide on a 1100-high max track
        let r = compute_aspect_locked_rect(2, (0, 0, 1940, 900), 1920, 1200, 320, 200);
        assert_eq!(r, (0, 0, 1940, 1213));
        let f = fit_aspect_rect_within(2, r, 1920, 1200, 1940, 1100);
        assert_eq!(f, (0, 0, 1760, 1100));
        // Top-left drag keeps the bottom-right corner anchored
        let tl = fit_aspect_rect_within(4, (-500, -400, 1600, 1000), 1600, 1000, 1200, 1100);
        assert_eq!((tl.2, tl.3), (1600, 1000));
        assert_eq!((tl.2 - tl.0, tl.3 - tl.1), (1200, 750));
        // Already inside the limits: unchanged
        assert_eq!(
            fit_aspect_rect_within(8, (0, 0, 800, 450), 1920, 1080, 1940, 1100),
            (0, 0, 800, 450)
        );
    }

    #[test]
    fn app_windows_resize_from_every_edge() {
        use super::{ResizeEdge as E, seamless_resize_hit};
        let (cw, ch) = (1000, 700);
        for (x, y, edge) in [
            (500, 0, Some(E::Top)),
            (3, 1, Some(E::TopLeft)),
            (998, 3, Some(E::TopRight)),
            // Traffic lights, title bar and toolbar belong to macOS.
            (500, 4, None),
            (3, 20, None),
            (998, 52, None),
            (3, 53, Some(E::Left)),
            (998, 300, Some(E::Right)),
            (500, 695, Some(E::Bottom)),
            (2, 698, Some(E::BottomLeft)),
            (998, 690, Some(E::BottomRight)),
            (500, 300, None),
        ] {
            assert_eq!(seamless_resize_hit(x, y, cw, ch), edge, "{x},{y}");
        }

        let c = super::CropRect::new(100, 50, 800, 600);
        assert_eq!(E::Top.grab_point(c), (500, 50));
        assert_eq!(E::Left.grab_point(c), (100, 350));
        assert_eq!(E::Bottom.grab_point(c), (500, 649));
        assert_eq!(E::TopLeft.grab_point(c), (106, 56));
        assert_eq!(E::BottomRight.grab_point(c), (893, 643));
        // 40 wider and 30 higher: the held edge moves outwards, the others stay.
        assert_eq!(E::Top.drag_point(c, 0, 30), (500, 20));
        assert_eq!(E::TopLeft.drag_point(c, 40, 30), (66, 26));
        assert_eq!(E::BottomRight.drag_point(c, 40, 30), (933, 673));
        assert_eq!((1..=8).filter_map(E::from_wmsz).count(), 8);
        assert_eq!((E::from_wmsz(0), E::from_wmsz(3)), (None, Some(E::Top)));
    }

    #[test]
    fn layout_mirrors_presenter() {
        // Seamless not maximized is always 1:1, even without a crop and with DComp
        assert_eq!(
            present_layout(true, true, false, (false, false), (900, 700), (800, 600)),
            PresentLayout::OneToOne { ox: 0, oy: 0 }
        );
        assert_eq!(
            present_layout(true, true, false, (true, true), (900, 700), (800, 550)),
            PresentLayout::OneToOne { ox: 100, oy: 150 }
        );
        assert_eq!(present_layout(true, true, true, (false, false), (900, 700), (800, 600)), PresentLayout::Fit);
        assert_eq!(present_layout(true, false, false, (false, false), (900, 700), (800, 600)), PresentLayout::Fit);
        assert_eq!(
            present_layout(false, false, false, (false, false), (900, 700), (800, 600)),
            PresentLayout::Stretch
        );
    }

    #[test]
    fn fit_mapping_rejects_letterbox_bars() {
        // 1920x1080 guest in a 2000x1080 client: 40px pillarbox bars on each side
        let fit = PresentLayout::Fit;
        assert_eq!(map_client_to_source(fit, 10, 500, 2000, 1080, 1920, 1080, false), None);
        assert_eq!(map_client_to_source(fit, 1990, 500, 2000, 1080, 1920, 1080, false), None);
        assert_eq!(
            map_client_to_source(fit, 40, 0, 2000, 1080, 1920, 1080, false),
            Some((0, 0))
        );
        assert_eq!(
            map_client_to_source(fit, 1959, 1079, 2000, 1080, 1920, 1080, false),
            Some((1919, 1079))
        );
        // While a button is held, outside points clamp onto the image edge
        assert_eq!(
            map_client_to_source(fit, 10, 500, 2000, 1080, 1920, 1080, true),
            Some((0, 500))
        );
        // Half-size window maps 2:1 into the guest
        assert_eq!(
            map_client_to_source(fit, 480, 270, 960, 540, 1920, 1080, false),
            Some((961, 541))
        );
        // 1:1 layout passes the offset point through unclamped
        assert_eq!(
            map_client_to_source(
                PresentLayout::OneToOne { ox: 100, oy: 5 },
                50,
                25,
                900,
                600,
                800,
                600,
                false
            ),
            Some((-50, 20))
        );
        // Stretch never rejects
        assert_eq!(
            map_client_to_source(PresentLayout::Stretch, 999, 0, 1000, 500, 2000, 1000, false),
            Some((1999, 1))
        );
    }

    #[test]
    fn desktop_hit_test_keeps_menu_bar_clickable() {
        let (cw, ch) = (1778, 1000);
        // Apple logo / menu bar row (y = 6..20) is never a resize edge away from the sides
        for y in DESKTOP_TOP_BAND..24 {
            assert_eq!(desktop_resize_hit(20, y, cw, ch), None, "y={y}");
            assert_eq!(desktop_resize_hit(cw - 20, y, cw, ch), None, "y={y}");
        }
        assert_eq!(desktop_resize_hit(800, 0, cw, ch), Some(ResizeEdge::Top));
        assert_eq!(desktop_resize_hit(800, 4, cw, ch), None);
        assert_eq!(desktop_resize_hit(12, 2, cw, ch), Some(ResizeEdge::TopLeft));
        assert_eq!(desktop_resize_hit(cw - 12, 3, cw, ch), Some(ResizeEdge::TopRight));
        // Top corners do not extend below the thin band
        assert_eq!(desktop_resize_hit(12, 8, cw, ch), None);
        assert_eq!(desktop_resize_hit(5, 8, cw, ch), Some(ResizeEdge::Left));
        assert_eq!(desktop_resize_hit(12, ch - 12, cw, ch), Some(ResizeEdge::BottomLeft));
        assert_eq!(desktop_resize_hit(cw - 3, ch - 3, cw, ch), Some(ResizeEdge::BottomRight));
        assert_eq!(desktop_resize_hit(800, ch - 5, cw, ch), Some(ResizeEdge::Bottom));
        assert_eq!(desktop_resize_hit(800, 500, cw, ch), None);
    }

    #[test]
    fn wheel_accumulator_emits_one_notch_per_120() {
        let mut acc = 0;
        assert_eq!(accumulate_wheel(&mut acc, 120), 1);
        assert_eq!(acc, 0);
        // Precision touchpad: 8 x 15 = one notch
        let mut total = 0;
        for _ in 0..8 {
            total += accumulate_wheel(&mut acc, 15);
        }
        assert_eq!(total, 1);
        assert_eq!(acc, 0);
        assert_eq!(accumulate_wheel(&mut acc, 60), 0);
        // Reversing direction drops the opposite remainder
        assert_eq!(accumulate_wheel(&mut acc, -100), 0);
        assert_eq!(acc, -100);
        assert_eq!(accumulate_wheel(&mut acc, -20), -1);
        assert_eq!(accumulate_wheel(&mut acc, -360), -3);
        assert_eq!(acc, 0);
    }

    #[test]
    fn unicode_chars_map_to_x11_keysyms() {
        assert_eq!(unicode_to_keysym('a' as u32), Some(0x61));
        assert_eq!(unicode_to_keysym('@' as u32), Some(0x40));
        assert_eq!(unicode_to_keysym(0xE9), Some(0xE9)); // e acute, Latin-1
        assert_eq!(unicode_to_keysym(0x20AC), Some(0x0100_20AC)); // euro sign
        assert_eq!(unicode_to_keysym(0x0D), None);
        assert_eq!(unicode_to_keysym(0x7F), None);
        assert_eq!(unicode_to_keysym(0x85), None);
        assert_eq!(unicode_to_keysym(0xD83D), None);

        // U+1F600 arrives as the surrogate pair D83D DE00
        let mut pending = None;
        assert_eq!(feed_utf16_unit(&mut pending, 0xD83D), None);
        let cp = feed_utf16_unit(&mut pending, 0xDE00);
        assert_eq!(cp, Some(0x1F600));
        assert_eq!(unicode_to_keysym(cp.unwrap()), Some(0x0101_F600));
        assert_eq!(pending, None);
        // Lone low surrogate is dropped; BMP chars pass straight through
        assert_eq!(feed_utf16_unit(&mut pending, 0xDE00), None);
        assert_eq!(feed_utf16_unit(&mut pending, 0x00FC), Some(0xFC));
        // A dangling high surrogate is discarded by the next BMP char
        assert_eq!(feed_utf16_unit(&mut pending, 0xD83D), None);
        assert_eq!(feed_utf16_unit(&mut pending, 'x' as u32), Some('x' as u32));
        assert_eq!(pending, None);
    }

    #[test]
    fn altgr_synthetic_ctrl_detection() {
        // LCtrl (not extended) followed by extended VK_MENU with the same timestamp
        assert!(is_altgr_synthetic_ctrl(0x11, false, 1000, Some((0x12, true, 1000))));
        // Real LCtrl followed later by RAlt
        assert!(!is_altgr_synthetic_ctrl(0x11, false, 1000, Some((0x12, true, 1040))));
        // LCtrl followed by left Alt
        assert!(!is_altgr_synthetic_ctrl(0x11, false, 1000, Some((0x12, false, 1000))));
        // Right Ctrl is never synthetic
        assert!(!is_altgr_synthetic_ctrl(0x11, true, 1000, Some((0x12, true, 1000))));
        assert!(!is_altgr_synthetic_ctrl(0x11, false, 1000, None));
        assert!(!is_altgr_synthetic_ctrl(0x41, false, 1000, Some((0x12, true, 1000))));
    }

    #[test]
    fn rfb_security_requires_none() {
        assert_eq!(choose_rfb_security(&[2, 1]), Ok(1));
        let err = choose_rfb_security(&[2]).unwrap_err();
        assert!(err.contains("password"));
        assert!(choose_rfb_security(&[19]).is_err());
    }

    #[test]
    fn rfb_discard_and_reason_do_not_overallocate() {
        let data = vec![7u8; 100];
        let mut cur = std::io::Cursor::new(&data);
        discard_exact(&mut cur, 60).unwrap();
        assert_eq!(cur.position(), 60);
        assert!(discard_exact(&mut cur, 41).is_err());

        let mut msg = (5u32).to_be_bytes().to_vec();
        msg.extend_from_slice(b"nope!");
        assert_eq!(read_rfb_reason(&mut std::io::Cursor::new(msg)), "nope!");
        // Claimed 4 GiB reason with a short stream: no huge allocation, no panic
        let bogus = u32::MAX.to_be_bytes().to_vec();
        assert_eq!(read_rfb_reason(&mut std::io::Cursor::new(bogus)), "no reason given");
    }

    #[test]
    fn dims_pack_roundtrip() {
        assert_eq!(unpack_dims(pack_dims(3840, 2160)), (3840, 2160));
    }
    fn menubar_fb(w: u32, h: u32) -> Vec<u8> {
        // Flat light-grey menu bar over a darker desktop.
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let v = if (y as i32) < DESKTOP_MENUBAR_SRC_H { 230 } else { 40 };
                px[off..off + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        px
    }

    fn draw_glyph(px: &mut [u8], w: u32, x0: u32, x1: u32) {
        for y in 6..16u32 {
            for x in x0..x1 {
                let off = ((y * w + x) * 4) as usize;
                px[off..off + 3].copy_from_slice(&[20, 20, 20]);
            }
        }
    }

    #[test]
    fn desktop_menubar_empty_only_away_from_menu_titles() {
        let (w, h) = (400u32, 120u32);
        let mut px = menubar_fb(w, h);
        // "File" menu title at x 40..70, a status icon at x 360..372
        draw_glyph(&mut px, w, 40, 70);
        draw_glyph(&mut px, w, 360, 372);
        // Empty middle of the bar is a drag area at any height within the bar.
        assert!(desktop_menubar_is_empty(&px, (w, h), 1, 200, 2));
        assert!(desktop_menubar_is_empty(&px, (w, h), 1, 200, 12));
        // On a title, or within the padding around it, macOS must get the click.
        assert!(!desktop_menubar_is_empty(&px, (w, h), 1, 55, 12));
        assert!(!desktop_menubar_is_empty(&px, (w, h), 1, 70 + DESKTOP_MENUBAR_HALF_W - 1, 3));
        assert!(desktop_menubar_is_empty(&px, (w, h), 1, 70 + DESKTOP_MENUBAR_HALF_W + 2, 3));
        assert!(!desktop_menubar_is_empty(&px, (w, h), 1, 366, 12));
        // Below the menu bar is never a caption.
        assert!(!desktop_menubar_is_empty(&px, (w, h), 1, 200, DESKTOP_MENUBAR_SRC_H));
        assert!(!desktop_menubar_is_empty(&px, (w, h), 1, 200, 80));
        // Out of range / short buffers are rejected.
        assert!(!desktop_menubar_is_empty(&px, (w, h), 1, -1, 5));
        assert!(!desktop_menubar_is_empty(&px, (w, h), 1, w as i32, 5));
        assert!(!desktop_menubar_is_empty(&px[..100], (w, h), 1, 200, 5));
    }

    #[test]
    fn desktop_menubar_tolerates_smooth_gradients() {
        let (w, h) = (300u32, 60u32);
        let mut px = menubar_fb(w, h);
        // Translucent bar over a horizontal wallpaper gradient: 1 level per 2 pixels.
        for y in 0..DESKTOP_MENUBAR_SRC_H as u32 {
            for x in 0..w {
                let off = ((y * w + x) * 4) as usize;
                let v = (100 + x / 2) as u8;
                px[off..off + 3].copy_from_slice(&[v, v, v]);
            }
        }
        assert!(desktop_menubar_is_empty(&px, (w, h), 1, 150, 10));
    }

    #[test]
    fn syschar_types_option_characters_but_not_control_or_cmd_chords() {
        // Alt+e / Alt+Shift+A: typed while Option is held in macOS.
        assert!(syschar_should_type('e' as u32, false, false));
        assert!(syschar_should_type('A' as u32, false, false));
        assert!(syschar_should_type(' ' as u32, false, false));
        // Ctrl+Alt+letter is already a Cmd chord from WM_SYSKEYDOWN.
        assert!(!syschar_should_type('e' as u32, false, true));
        // AltGr composed characters (AltGr is synthetic LCtrl + RAlt) are typed as-is.
        assert!(syschar_should_type('@' as u32, true, true));
        assert!(syschar_should_type(0x20AC, true, false));
        // Control characters are sent as keys from WM_SYSKEYDOWN instead.
        assert!(!syschar_should_type(0x08, false, false));
        assert!(!syschar_should_type(0x0D, false, false));
        assert!(!syschar_should_type(0x7F, false, false));
    }

    #[test]
    fn lock_within_waits_for_brief_holders_and_gives_up_on_long_ones() {
        use std::sync::{Arc, Barrier, Mutex};
        use std::time::{Duration, Instant};

        let m = Arc::new(Mutex::new(5u32));
        assert_eq!(*lock_within(&m, Duration::from_millis(1)).unwrap(), 5);

        // A brief holder (like the RFB reader copying a rect) is waited out.
        let barrier = Arc::new(Barrier::new(2));
        let (m2, b2) = (Arc::clone(&m), Arc::clone(&barrier));
        let t = std::thread::spawn(move || {
            let mut g = m2.lock().unwrap();
            b2.wait();
            std::thread::sleep(Duration::from_millis(20));
            *g = 6;
        });
        barrier.wait();
        let g = lock_within(&m, Duration::from_secs(5)).expect("brief holder waited out");
        assert_eq!(*g, 6);
        drop(g);
        t.join().unwrap();

        // A long holder makes it return None after roughly the budget, never blocking.
        let barrier = Arc::new(Barrier::new(2));
        let (m3, b3) = (Arc::clone(&m), Arc::clone(&barrier));
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || {
            let _g = m3.lock().unwrap();
            b3.wait();
            let _ = done_rx.recv_timeout(Duration::from_secs(10));
        });
        barrier.wait();
        let start = Instant::now();
        assert!(lock_within(&m, Duration::from_millis(15)).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
        done_tx.send(()).unwrap();
        t.join().unwrap();

        // Poisoned locks are still usable.
        let m4 = Arc::clone(&m);
        let _ = std::thread::spawn(move || {
            let _g = m4.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert!(lock_within(&m, Duration::from_millis(1)).is_some());
    }
}

#[cfg(test)]
mod host_desktop_tests {
    use super::{host_desktop_covers, host_desktop_in_front};

    #[test]
    fn an_app_window_never_shows_the_host_desktop() {
        let window = |id, owner: &str, layer, w, h| crate::agent_client::GuestWindowInfo {
            id,
            owner: owner.into(),
            title: String::new(),
            x: 0,
            y: 0,
            w,
            h,
            layer,
        };
        // As listed by macOS 26.7.5 while ChatGPT voice runs.
        let panel = window(133, "ChatGPT", 3, 1138, 2069);
        let app = window(131, "ChatGPT", 0, 1280, 820);
        let opening = window(240, "Screen Sharing", 0, 1614, 960);
        let full = window(240, "Screen Sharing", 0, 1920, 1080);
        assert!(!host_desktop_covers(&[panel.clone(), app.clone(), opening.clone()], Some(131)));
        assert!(host_desktop_covers(&[panel.clone(), opening, app], Some(131)));
        assert!(host_desktop_covers(&[panel.clone(), full], None));
        assert!(host_desktop_covers(&[panel], Some(131)), "between Spaces");
    }

    #[test]
    fn only_a_full_screen_host_desktop_parks_windows() {
        let window = |owner: &str, layer, y, h| crate::agent_client::GuestWindowInfo {
            id: 1,
            owner: owner.into(),
            title: String::new(),
            x: 0,
            y,
            w: 1920,
            h,
            layer,
        };
        let host = window("Screen Sharing", 0, 0, 1080);
        // Skydive's floating bar stays above it.
        assert!(host_desktop_in_front(&[window("Skydive", 3, 40, 80), host.clone()], None));
        let welcome = [window("Skydive", 0, 210, 600), host.clone()];
        assert!(host_desktop_in_front(&welcome, Some("Skydive")));
        assert!(!host_desktop_in_front(&welcome, None));
        assert!(!host_desktop_in_front(&[window("ChatGPT", 0, 30, 820), host], Some("Skydive")));
        assert!(!host_desktop_in_front(&[window("Screen Sharing", 0, 30, 1050)], None));
        assert!(!host_desktop_in_front(&[], None));
    }
}
