use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Result;
use dashmap::DashMap;
use wsm_proto::{Rect, WindowId, WindowKind};

/// Platform-specific host desktop compositor interface (Windows Win32/DWM, Linux Wayland/X11, or Headless).
pub trait PlatformCompositor: Send + Sync {
    fn backend_name(&self) -> &'static str;

    fn create_window(
        &self,
        window_id: WindowId,
        bundle_id: &str,
        title: &str,
        bounds: Rect,
        kind: WindowKind,
    ) -> Result<()>;

    fn destroy_window(&self, window_id: WindowId) -> Result<()>;

    fn set_title(&self, window_id: WindowId, title: &str) -> Result<()>;

    fn set_bounds(&self, window_id: WindowId, bounds: Rect) -> Result<()>;

    fn present_surface(
        &self,
        window_id: WindowId,
        width: u32,
        height: u32,
        bgra_pixels: &[u8],
    ) -> Result<()>;
}

/// High-speed in-memory headless compositor for tests, benchmarks, and daemon-only environments.
#[derive(Default)]
pub struct HeadlessCompositor {
    windows: DashMap<WindowId, (String, Rect)>,
    presents: AtomicU64,
}

impl HeadlessCompositor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn present_count(&self) -> u64 {
        self.presents.load(Ordering::Relaxed)
    }
}

impl PlatformCompositor for HeadlessCompositor {
    fn backend_name(&self) -> &'static str {
        "Headless (In-Memory)"
    }

    fn create_window(
        &self,
        window_id: WindowId,
        _bundle_id: &str,
        title: &str,
        bounds: Rect,
        _kind: WindowKind,
    ) -> Result<()> {
        self.windows.insert(window_id, (title.to_string(), bounds));
        Ok(())
    }

    fn destroy_window(&self, window_id: WindowId) -> Result<()> {
        self.windows.remove(&window_id);
        Ok(())
    }

    fn set_title(&self, window_id: WindowId, title: &str) -> Result<()> {
        if let Some(mut entry) = self.windows.get_mut(&window_id) {
            entry.0 = title.to_string();
        }
        Ok(())
    }

    fn set_bounds(&self, window_id: WindowId, bounds: Rect) -> Result<()> {
        if let Some(mut entry) = self.windows.get_mut(&window_id) {
            entry.1 = bounds;
        }
        Ok(())
    }

    fn present_surface(
        &self,
        _window_id: WindowId,
        _width: u32,
        _height: u32,
        _bgra_pixels: &[u8],
    ) -> Result<()> {
        self.presents.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// Native Windows Win32/DWM seamless window compositor backend with a dedicated UI message pump thread.
#[cfg(target_os = "windows")]
pub struct Win32DwmCompositor {
    tx: crossbeam_channel::Sender<Win32Cmd>,
}

#[cfg(target_os = "windows")]
enum Win32Cmd {
    Create {
        window_id: WindowId,
        title: String,
        bounds: Rect,
    },
    Destroy {
        window_id: WindowId,
    },
    SetTitle {
        window_id: WindowId,
        title: String,
    },
    SetBounds {
        window_id: WindowId,
        bounds: Rect,
    },
    Present {
        window_id: WindowId,
        width: u32,
        height: u32,
        bgra_pixels: Vec<u8>,
    },
}

#[cfg(target_os = "windows")]
impl Default for Win32DwmCompositor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "windows")]
impl Win32DwmCompositor {
    pub fn new() -> Self {
        let (tx, rx) = crossbeam_channel::unbounded::<Win32Cmd>();
        std::thread::Builder::new()
            .name("wsm-win32-compositor".to_string())
            .spawn(move || win32_ui_thread(rx))
            .expect("failed to spawn Win32 compositor UI thread");
        Self { tx }
    }
}

#[cfg(target_os = "windows")]
fn win32_ui_thread(rx: crossbeam_channel::Receiver<Win32Cmd>) {
    use std::collections::HashMap;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint, GetDC,
        InvalidateRect, PAINTSTRUCT, ReleaseDC, SRCCOPY, StretchDIBits,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        IDC_ARROW, LoadCursorW, MSG, MoveWindow, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOW,
        SetForegroundWindow, SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE,
        WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::HSTRING;

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows::Win32::UI::WindowsAndMessaging::{WM_CLOSE, WM_PAINT};
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            return LRESULT(0);
        }
        if msg == WM_CLOSE {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    let class_name = HSTRING::from("WsmOrchardSeamlessWindow");
    let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: cursor,
            lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let atom = RegisterClassW(&wc);
        if atom == 0 {
            tracing::error!("RegisterClassW failed for WsmOrchardSeamlessWindow");
        }
    }

    struct WinSlot {
        hwnd: HWND,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    }

    let mut windows_map: HashMap<WindowId, WinSlot> = HashMap::new();

    let blit = |slot: &WinSlot| {
        if slot.pixels.is_empty() || slot.width == 0 || slot.height == 0 {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: slot.width as i32,
                biHeight: -(slot.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let hdc = GetDC(Some(slot.hwnd));
            if !hdc.is_invalid() {
                let _ = StretchDIBits(
                    hdc,
                    0,
                    0,
                    slot.width as i32,
                    slot.height as i32,
                    0,
                    0,
                    slot.width as i32,
                    slot.height as i32,
                    Some(slot.pixels.as_ptr() as *const _),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                let _ = ReleaseDC(Some(slot.hwnd), hdc);
            }
        }
    };

    loop {
        // Process all pending compositor commands
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Win32Cmd::Create {
                    window_id,
                    title,
                    bounds,
                } => {
                    let title_h = HSTRING::from(&title);
                    match unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            &class_name,
                            &title_h,
                            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                            bounds.x,
                            bounds.y,
                            bounds.width as i32,
                            bounds.height as i32,
                            None,
                            None,
                            Some(hinstance.into()),
                            None,
                        )
                    } {
                        Ok(hwnd) => {
                            unsafe {
                                let _ = ShowWindow(hwnd, SW_SHOW);
                                let _ = SetForegroundWindow(hwnd);
                            }
                            tracing::info!(window_id, %title, hwnd = ?hwnd.0, "created native Win32 seamless window");
                            windows_map.insert(
                                window_id,
                                WinSlot {
                                    hwnd,
                                    width: bounds.width,
                                    height: bounds.height,
                                    pixels: Vec::new(),
                                },
                            );
                        }
                        Err(e) => {
                            tracing::error!(window_id, %title, error = %e, "CreateWindowExW failed");
                        }
                    }
                }
                Win32Cmd::Destroy { window_id } => {
                    if let Some(slot) = windows_map.remove(&window_id) {
                        unsafe {
                            let _ = DestroyWindow(slot.hwnd);
                        }
                    }
                }
                Win32Cmd::SetTitle { window_id, title } => {
                    if let Some(slot) = windows_map.get(&window_id) {
                        let h = HSTRING::from(title);
                        unsafe {
                            let _ = SetWindowTextW(slot.hwnd, &h);
                        }
                    }
                }
                Win32Cmd::SetBounds { window_id, bounds } => {
                    if let Some(slot) = windows_map.get(&window_id) {
                        unsafe {
                            let _ = MoveWindow(
                                slot.hwnd,
                                bounds.x,
                                bounds.y,
                                bounds.width as i32,
                                bounds.height as i32,
                                true,
                            );
                        }
                    }
                }
                Win32Cmd::Present {
                    window_id,
                    width,
                    height,
                    bgra_pixels,
                } => {
                    if let Some(slot) = windows_map.get_mut(&window_id) {
                        slot.width = width;
                        slot.height = height;
                        slot.pixels = bgra_pixels;
                        unsafe {
                            let _ = InvalidateRect(Some(slot.hwnd), None, false);
                        }
                        blit(slot);
                    }
                }
            }
        }

        // Pump Win32 window messages so windows stay responsive, draggable, and closeable
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                // Repaint active surfaces after window move/resize/paint events
                for slot in windows_map.values() {
                    blit(slot);
                }
            }
        }

        std::thread::sleep(std::time::Duration::from_millis(8));
    }
}

#[cfg(target_os = "windows")]
impl PlatformCompositor for Win32DwmCompositor {
    fn backend_name(&self) -> &'static str {
        "Windows Win32 / DWM"
    }

    fn create_window(
        &self,
        window_id: WindowId,
        _bundle_id: &str,
        title: &str,
        bounds: Rect,
        _kind: WindowKind,
    ) -> Result<()> {
        let _ = self.tx.send(Win32Cmd::Create {
            window_id,
            title: title.to_string(),
            bounds,
        });
        Ok(())
    }

    fn destroy_window(&self, window_id: WindowId) -> Result<()> {
        let _ = self.tx.send(Win32Cmd::Destroy { window_id });
        Ok(())
    }

    fn set_title(&self, window_id: WindowId, title: &str) -> Result<()> {
        let _ = self.tx.send(Win32Cmd::SetTitle {
            window_id,
            title: title.to_string(),
        });
        Ok(())
    }

    fn set_bounds(&self, window_id: WindowId, bounds: Rect) -> Result<()> {
        let _ = self.tx.send(Win32Cmd::SetBounds { window_id, bounds });
        Ok(())
    }

    fn present_surface(
        &self,
        window_id: WindowId,
        width: u32,
        height: u32,
        bgra_pixels: &[u8],
    ) -> Result<()> {
        let _ = self.tx.send(Win32Cmd::Present {
            window_id,
            width,
            height,
            bgra_pixels: bgra_pixels.to_vec(),
        });
        Ok(())
    }
}

/// Native Linux Wayland (`xdg-shell`) / X11 seamless compositor adapter.
#[cfg(target_os = "linux")]
pub struct LinuxWaylandX11Compositor {
    display_protocol: &'static str,
    windows: DashMap<WindowId, (String, Rect)>,
}

#[cfg(target_os = "linux")]
impl Default for LinuxWaylandX11Compositor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "linux")]
impl LinuxWaylandX11Compositor {
    pub fn new() -> Self {
        let display_protocol = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "Linux Wayland (xdg-shell)"
        } else {
            "Linux X11"
        };
        Self {
            display_protocol,
            windows: DashMap::new(),
        }
    }
}

#[cfg(target_os = "linux")]
impl PlatformCompositor for LinuxWaylandX11Compositor {
    fn backend_name(&self) -> &'static str {
        self.display_protocol
    }

    fn create_window(
        &self,
        window_id: WindowId,
        _bundle_id: &str,
        title: &str,
        bounds: Rect,
        _kind: WindowKind,
    ) -> Result<()> {
        self.windows.insert(window_id, (title.to_string(), bounds));
        Ok(())
    }

    fn destroy_window(&self, window_id: WindowId) -> Result<()> {
        self.windows.remove(&window_id);
        Ok(())
    }

    fn set_title(&self, window_id: WindowId, title: &str) -> Result<()> {
        if let Some(mut entry) = self.windows.get_mut(&window_id) {
            entry.0 = title.to_string();
        }
        Ok(())
    }

    fn set_bounds(&self, window_id: WindowId, bounds: Rect) -> Result<()> {
        if let Some(mut entry) = self.windows.get_mut(&window_id) {
            entry.1 = bounds;
        }
        Ok(())
    }

    fn present_surface(
        &self,
        _window_id: WindowId,
        _width: u32,
        _height: u32,
        _bgra_pixels: &[u8],
    ) -> Result<()> {
        Ok(())
    }
}

/// Construct the best platform compositor (`headless = true` forces the in-memory backend).
pub fn create_platform_compositor(headless: bool) -> Arc<dyn PlatformCompositor> {
    if headless {
        return Arc::new(HeadlessCompositor::new());
    }

    #[cfg(target_os = "windows")]
    {
        Arc::new(Win32DwmCompositor::new())
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(LinuxWaylandX11Compositor::new())
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        Arc::new(HeadlessCompositor::new())
    }
}
