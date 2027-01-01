//! `[compositor] keyboard_remap = "native"` on Windows: the Windows key is Command, Ctrl stays
//! Control and Alt is Option (the idea of WSM 0.3.0's Mac keyboard).
//!
//! Windows keeps shortcuts such as Win+C and Alt+Tab to itself. While a macOS window is in front,
//! a keyboard hook takes the Windows key away before Windows sees it, so the letter after it is an
//! ordinary key for the window. Right Ctrl, pressed and released alone, gives these keys back to
//! Windows, and pressed again takes them.

const TAB: u32 = 0x09;
const ESCAPE: u32 = 0x1B;
const LEFT_WIN: u32 = 0x5B;
const RIGHT_WIN: u32 = 0x5C;
const RIGHT_CTRL: u32 = 0xA3;
const LEFT_ALT: u32 = 0xA4;

/// What is held, as the hook sees it.
#[derive(Default)]
pub struct Grab {
    /// Key downs that were kept from Windows. Their key ups are kept from it too.
    kept: Vec<u32>,
    left_alt: bool,
    right_ctrl: bool,
    /// Right Ctrl was pressed by itself and not held: a held one may belong to a mouse click.
    ctrl_tap: bool,
    /// The user gave the shortcuts back to Windows.
    released: bool,
}

/// What the macOS window gets instead of Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kept {
    pub vk: u32,
    pub repeat: bool,
}

impl Grab {
    /// A key changed. `Some`: keep it from Windows and give it to the macOS window.
    pub fn key(&mut self, vk: u32, down: bool, mac_window_in_front: bool) -> Option<Kept> {
        if vk == LEFT_ALT {
            self.left_alt = down;
        }
        if vk == RIGHT_CTRL {
            if !down && self.ctrl_tap && mac_window_in_front {
                self.released = !self.released;
            }
            // A held key repeats its key down.
            self.ctrl_tap = down && !self.right_ctrl && mac_window_in_front && self.kept.is_empty();
            self.right_ctrl = down;
            return None;
        }
        self.ctrl_tap = false;

        let held = self.kept.iter().position(|k| *k == vk);
        if !down {
            // Also when another window came to the front meanwhile: Windows never saw it go down.
            return held.map(|i| Kept { vk: self.kept.swap_remove(i), repeat: false });
        }
        if !mac_window_in_front || self.released {
            return None;
        }
        let win = self.kept.iter().any(|k| matches!(*k, LEFT_WIN | RIGHT_WIN));
        let keep = match vk {
            LEFT_WIN | RIGHT_WIN => true,
            TAB | ESCAPE => win || self.left_alt,
            _ => false,
        };
        if !keep {
            return None;
        }
        if held.is_none() {
            self.kept.push(vk);
        }
        Some(Kept { vk, repeat: held.is_some() })
    }
}

#[cfg(windows)]
mod hook {
    use std::cell::RefCell;

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetForegroundWindow, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, PostMessageW,
        PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
        WM_SYSKEYDOWN,
    };

    use super::Grab;

    thread_local! {
        static STATE: RefCell<(isize, Grab)> = RefCell::new((0, Grab::default()));
    }

    unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            // SAFETY: Windows passes a KBDLLHOOKSTRUCT with HC_ACTION.
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let (hwnd, kept) = STATE.with_borrow_mut(|(hwnd, grab)| {
                let front = unsafe { GetForegroundWindow() }.0 as isize == *hwnd;
                (*hwnd, grab.key(info.vkCode, down, front))
            });
            if let Some(kept) = kept {
                // The same bits a real key message has: 30 was down before, 31 goes up.
                let bits = match (down, kept.repeat) {
                    (true, false) => 1,
                    (true, true) => 1 | (1 << 30),
                    (false, _) => 1 | (1 << 30) | (1 << 31),
                };
                let message = if down { WM_KEYDOWN } else { WM_KEYUP };
                // Both Windows keys are the one Command key.
                let vk = if kept.vk == super::RIGHT_WIN { super::LEFT_WIN } else { kept.vk };
                let _ = unsafe {
                    PostMessageW(Some(HWND(hwnd as *mut _)), message, WPARAM(vk as usize), LPARAM(bits))
                };
                return LRESULT(1);
            }
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    /// Ends the hook when dropped.
    pub struct MacKeys(u32);

    impl Drop for MacKeys {
        fn drop(&mut self) {
            let _ = unsafe { PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Take the Mac shortcuts from Windows while `hwnd` is in front. The hook has a thread of its
    /// own: Windows waits for it at every key, in every program.
    pub fn take(hwnd: HWND) -> Option<MacKeys> {
        let hwnd = hwnd.0 as isize;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("wsm-mac-keys".into())
            .spawn(move || unsafe {
                STATE.with_borrow_mut(|s| s.0 = hwnd);
                let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), None, 0) {
                    Ok(hook) => hook,
                    Err(e) => {
                        eprintln!("[Orchard] Mac shortcuts stay with Windows: {e}");
                        return;
                    }
                };
                let _ = tx.send(GetCurrentThreadId());
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
                let _ = UnhookWindowsHookEx(hook);
            })
            .ok()?;
        rx.recv().ok().map(MacKeys)
    }
}
#[cfg(windows)]
pub use hook::take;

#[cfg(test)]
mod tests {
    use super::*;

    const C: u32 = 0x43;
    const LEFT_CTRL: u32 = 0xA2;

    fn first(vk: u32) -> Option<Kept> {
        Some(Kept { vk, repeat: false })
    }

    #[test]
    fn the_windows_key_goes_to_macos_and_the_letter_stays_a_plain_key() {
        let mut g = Grab::default();
        assert_eq!(g.key(LEFT_WIN, true, true), first(LEFT_WIN));
        assert_eq!(g.key(LEFT_WIN, true, true), Some(Kept { vk: LEFT_WIN, repeat: true }));
        assert_eq!(g.key(C, true, true), None);
        assert_eq!(g.key(C, false, true), None);
        assert_eq!(g.key(LEFT_WIN, false, true), first(LEFT_WIN));
        assert_eq!(g.key(LEFT_WIN, false, true), None);
    }

    #[test]
    fn tab_and_escape_go_to_macos_only_with_command_or_option() {
        let mut g = Grab::default();
        assert_eq!(g.key(TAB, true, true), None);
        g.key(LEFT_ALT, true, true);
        assert_eq!(g.key(TAB, true, true), first(TAB));
        g.key(LEFT_ALT, false, true);
        // Released after Alt: Windows never saw it go down.
        assert_eq!(g.key(TAB, false, true), first(TAB));
        g.key(RIGHT_WIN, true, true);
        assert_eq!(g.key(ESCAPE, true, true), first(ESCAPE));
    }

    #[test]
    fn other_windows_keep_all_their_keys() {
        let mut g = Grab::default();
        g.key(LEFT_ALT, true, false);
        for vk in [LEFT_WIN, TAB, ESCAPE, C] {
            assert_eq!(g.key(vk, true, false), None);
            assert_eq!(g.key(vk, false, false), None);
        }
        // The window in front changed while Command was held: no key stays down in macOS.
        assert_eq!(g.key(LEFT_WIN, true, true), first(LEFT_WIN));
        assert_eq!(g.key(LEFT_WIN, false, false), first(LEFT_WIN));
    }

    #[test]
    fn right_ctrl_alone_gives_the_shortcuts_back_and_takes_them_again() {
        let mut g = Grab::default();
        let tap = |g: &mut Grab| {
            for down in [true, false] {
                assert_eq!(g.key(RIGHT_CTRL, down, true), None);
            }
        };
        tap(&mut g);
        assert_eq!(g.key(LEFT_WIN, true, true), None);
        assert_eq!(g.key(LEFT_WIN, false, true), None);
        tap(&mut g);
        assert_eq!(g.key(LEFT_WIN, true, true), first(LEFT_WIN));
        g.key(LEFT_WIN, false, true);
        // Held for a while, as for Ctrl+click.
        for down in [true, true, false] {
            assert_eq!(g.key(RIGHT_CTRL, down, true), None);
        }
        // As part of a shortcut.
        g.key(RIGHT_CTRL, true, true);
        g.key(C, true, true);
        g.key(C, false, true);
        g.key(RIGHT_CTRL, false, true);
        assert_eq!(g.key(LEFT_WIN, true, true), first(LEFT_WIN));
        g.key(LEFT_WIN, false, true);
        assert_eq!(g.key(LEFT_CTRL, true, true), None);
    }
}
