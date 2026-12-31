//! A shortcut has no console: show that macOS is starting, and why an app did not open.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DeleteObject, FW_NORMAL, OUT_DEFAULT_PRECIS,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetSystemMetrics, LWA_ALPHA, MB_ICONERROR, MB_ICONINFORMATION, MB_SETFOREGROUND, MSG,
    MessageBoxW, PM_REMOVE, PeekMessageW, SM_CXSCREEN, SM_CYSCREEN, SendMessageW, SetLayeredWindowAttributes,
    TranslateMessage, WINDOW_STYLE, WM_SETFONT, WS_BORDER, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

static FROM_SHORTCUT: AtomicBool = AtomicBool::new(false);
static OPENED: AtomicBool = AtomicBool::new(false);

/// `app` was opened from a shortcut. A start that takes a moment gets a small window that says so.
pub fn begin(app: &str) {
    FROM_SHORTCUT.store(true, Ordering::SeqCst);
    let text = HSTRING::from(tr!("Opening {} from macOS. This can take a few minutes if macOS is switched off.", app));
    std::thread::spawn(move || {
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(1500) {
            if OPENED.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        unsafe { show(&text) };
    });
}

/// The app's window is there.
pub fn opened() {
    OPENED.store(true, Ordering::SeqCst);
}

/// Tell a shortcut's user something, while the viewer goes on behind the message.
pub fn notice(message: &str) {
    opened();
    if FROM_SHORTCUT.load(Ordering::SeqCst) {
        let text = HSTRING::from(message);
        std::thread::spawn(move || unsafe {
            MessageBoxW(None, &text, w!("Orchard"), MB_ICONINFORMATION | MB_SETFOREGROUND);
        });
    }
}

/// Show an error that would otherwise go to a console nobody sees.
pub fn failed(error: &anyhow::Error) {
    opened();
    if FROM_SHORTCUT.load(Ordering::SeqCst) {
        let text = HSTRING::from(format!("{error:#}"));
        unsafe { MessageBoxW(None, &text, w!("Orchard"), MB_ICONERROR | MB_SETFOREGROUND) };
    }
}

unsafe fn show(text: &HSTRING) {
    // SS_CENTER | SS_CENTERIMAGE
    const CENTERED: WINDOW_STYLE = WINDOW_STYLE(0x0001 | 0x0200);
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let scale = |v: i32| v * GetDpiForSystem() as i32 / 96;
        let (w, h) = (scale(620), scale(64));
        let (x, y) = ((GetSystemMetrics(SM_CXSCREEN) - w) / 2, (GetSystemMetrics(SM_CYSCREEN) - h) / 2);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            w!("STATIC"),
            text,
            WS_POPUP | WS_BORDER | WS_VISIBLE | CENTERED,
            x, y, w, h, None, None, None, None,
        ) else {
            return;
        };
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 245, LWA_ALPHA);
        let font = CreateFontW(
            -scale(15), 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY, 0, w!("Segoe UI"),
        );
        SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), None);
        while !OPENED.load(Ordering::SeqCst) {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = DestroyWindow(hwnd);
        let _ = DeleteObject(font.into());
    }
}
