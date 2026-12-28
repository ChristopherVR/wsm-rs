//! winit key events -> X11 keysyms (what RFB KeyEvent carries), plus the Cmd/Ctrl remap.

use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
use wsm_core::KeyboardRemapMode;

use crate::input_steps::Scroll;

pub const XK_BACKSPACE: u32 = 0xFF08;
pub const XK_TAB: u32 = 0xFF09;
pub const XK_RETURN: u32 = 0xFF0D;
pub const XK_ESCAPE: u32 = 0xFF1B;
pub const XK_SHIFT_L: u32 = 0xFFE1;
pub const XK_SHIFT_R: u32 = 0xFFE2;
pub const XK_CONTROL_L: u32 = 0xFFE3;
pub const XK_CONTROL_R: u32 = 0xFFE4;
pub const XK_ALT_L: u32 = 0xFFE9;
pub const XK_ALT_R: u32 = 0xFFEA;
/// QEMU maps Super to the macOS Command key.
pub const XK_SUPER_L: u32 = 0xFFEB;
pub const XK_SUPER_R: u32 = 0xFFEC;

/// Keysym for a character: Latin-1 maps directly, everything else uses the Unicode range.
pub fn char_to_keysym(c: char) -> u32 {
    let cp = c as u32;
    match cp {
        0x20..=0x7E | 0xA0..=0xFF => cp,
        0x08 => XK_BACKSPACE,
        0x09 => XK_TAB,
        0x0A | 0x0D => XK_RETURN,
        0x1B => XK_ESCAPE,
        0x7F => 0xFFFF,
        _ => 0x0100_0000 | cp,
    }
}

/// Keysyms decided by the physical key alone (sided modifiers and the keypad).
pub fn physical_keysym(code: KeyCode) -> Option<u32> {
    Some(match code {
        KeyCode::ShiftLeft => XK_SHIFT_L,
        KeyCode::ShiftRight => XK_SHIFT_R,
        KeyCode::ControlLeft => XK_CONTROL_L,
        KeyCode::ControlRight => XK_CONTROL_R,
        KeyCode::AltLeft => XK_ALT_L,
        KeyCode::AltRight => XK_ALT_R,
        KeyCode::SuperLeft | KeyCode::Meta => XK_SUPER_L,
        KeyCode::SuperRight => XK_SUPER_R,
        KeyCode::CapsLock => 0xFFE5,
        KeyCode::NumpadEnter => 0xFF8D,
        KeyCode::NumpadAdd => 0xFFAB,
        KeyCode::NumpadSubtract => 0xFFAD,
        KeyCode::NumpadMultiply => 0xFFAA,
        KeyCode::NumpadDivide => 0xFFAF,
        _ => return None,
    })
}

/// Keysym for a named (non-character) logical key.
pub fn named_keysym(k: &NamedKey) -> Option<u32> {
    use NamedKey as N;
    Some(match k {
        N::Backspace => XK_BACKSPACE,
        N::Tab => XK_TAB,
        N::Enter => XK_RETURN,
        N::Escape => XK_ESCAPE,
        N::Space => 0x20,
        N::Delete => 0xFFFF,
        N::Insert => 0xFF63,
        N::Home => 0xFF50,
        N::ArrowLeft => 0xFF51,
        N::ArrowUp => 0xFF52,
        N::ArrowRight => 0xFF53,
        N::ArrowDown => 0xFF54,
        N::PageUp => 0xFF55,
        N::PageDown => 0xFF56,
        N::End => 0xFF57,
        N::PrintScreen => 0xFF61,
        N::Pause => 0xFF13,
        N::ScrollLock => 0xFF14,
        N::NumLock => 0xFF7F,
        N::ContextMenu => 0xFF67,
        N::CapsLock => 0xFFE5,
        N::Shift => XK_SHIFT_L,
        N::Control => XK_CONTROL_L,
        N::Alt => XK_ALT_L,
        N::Super | N::Meta => XK_SUPER_L,
        N::F1 => 0xFFBE,
        N::F2 => 0xFFBF,
        N::F3 => 0xFFC0,
        N::F4 => 0xFFC1,
        N::F5 => 0xFFC2,
        N::F6 => 0xFFC3,
        N::F7 => 0xFFC4,
        N::F8 => 0xFFC5,
        N::F9 => 0xFFC6,
        N::F10 => 0xFFC7,
        N::F11 => 0xFFC8,
        N::F12 => 0xFFC9,
        N::F13 => 0xFFCA,
        N::F14 => 0xFFCB,
        N::F15 => 0xFFCC,
        N::F16 => 0xFFCD,
        N::F17 => 0xFFCE,
        N::F18 => 0xFFCF,
        N::F19 => 0xFFD0,
        N::F20 => 0xFFD1,
        N::AudioVolumeMute => 0x1008FF12,
        N::AudioVolumeDown => 0x1008FF11,
        N::AudioVolumeUp => 0x1008FF13,
        _ => return None,
    })
}

/// Keypad digits / decimal point when NumLock produced a character.
fn keypad_keysym(code: KeyCode) -> Option<u32> {
    Some(match code {
        KeyCode::Numpad0 => 0xFFB0,
        KeyCode::Numpad1 => 0xFFB1,
        KeyCode::Numpad2 => 0xFFB2,
        KeyCode::Numpad3 => 0xFFB3,
        KeyCode::Numpad4 => 0xFFB4,
        KeyCode::Numpad5 => 0xFFB5,
        KeyCode::Numpad6 => 0xFFB6,
        KeyCode::Numpad7 => 0xFFB7,
        KeyCode::Numpad8 => 0xFFB8,
        KeyCode::Numpad9 => 0xFFB9,
        KeyCode::NumpadDecimal => 0xFFAE,
        _ => return None,
    })
}

/// Resolve a key to the keysym sent to the guest.
///
/// `logical` is winit's layout-aware key; `unmodified` is the same key without modifiers
/// (`key_without_modifiers`). When Ctrl, Alt or Super is held the unmodified key is used so
/// shortcuts reach macOS as the base key (Cmd+C, never Cmd+ETX).
///
/// AltGr is not sent: macOS would take the right Alt key for Option and change the character that
/// AltGr already made.
pub fn resolve_keysym(
    physical: PhysicalKey,
    logical: &Key,
    unmodified: &Key,
    chord_modifier_held: bool,
) -> Option<u32> {
    if *logical == Key::Named(NamedKey::AltGraph) {
        return None;
    }
    if let PhysicalKey::Code(code) = physical {
        if let Some(ks) = physical_keysym(code) {
            return Some(ks);
        }
        if let Key::Character(_) = logical
            && let Some(ks) = keypad_keysym(code) {
                return Some(ks);
            }
    }
    let pick = |k: &Key| -> Option<u32> {
        match k {
            Key::Named(n) => named_keysym(n),
            Key::Character(s) => {
                let mut it = s.chars();
                let c = it.next()?;
                it.next().is_none().then(|| char_to_keysym(c))
            }
            Key::Dead(Some(c)) => Some(char_to_keysym(*c)),
            _ => None,
        }
    };
    if chord_modifier_held
        && let Some(ks) = pick(unmodified) {
            return Some(ks);
        }
    pick(logical).or_else(|| pick(unmodified))
}

/// Whether the ergonomic Ctrl <-> Cmd swap applies to the macOS app with `bundle_id`.
pub fn swap_active(mode: KeyboardRemapMode, exempt: &[String], bundle_id: Option<&str>) -> bool {
    mode == KeyboardRemapMode::SwapCmdCtrl
        && !bundle_id
            .map(|b| exempt.iter().any(|e| e.eq_ignore_ascii_case(b)))
            .unwrap_or(false)
}

/// Apply the Ctrl <-> Cmd swap to a modifier keysym.
pub fn remap_keysym(ks: u32, swap: bool) -> u32 {
    if !swap {
        return ks;
    }
    match ks {
        XK_CONTROL_L => XK_SUPER_L,
        XK_CONTROL_R => XK_SUPER_R,
        XK_SUPER_L => XK_CONTROL_L,
        XK_SUPER_R => XK_CONTROL_R,
        other => other,
    }
}

/// Accumulates fractional wheel deltas into whole wheel notches.
#[derive(Debug, Default, Clone, Copy)]
pub struct WheelAccumulator {
    x: f64,
    y: f64,
}

impl WheelAccumulator {
    /// Add a delta in "lines" using winit's convention (positive = content moves right/down,
    /// i.e. scrolling up or left) and return the notches to send.
    pub fn push(&mut self, dx: f64, dy: f64) -> Vec<Scroll> {
        self.x += dx;
        self.y += dy;
        let mut out = Vec::new();
        while self.y >= 1.0 {
            self.y -= 1.0;
            out.push(Scroll::Up);
        }
        while self.y <= -1.0 {
            self.y += 1.0;
            out.push(Scroll::Down);
        }
        while self.x >= 1.0 {
            self.x -= 1.0;
            out.push(Scroll::Left);
        }
        while self.x <= -1.0 {
            self.x += 1.0;
            out.push(Scroll::Right);
        }
        // Cap a single burst so a huge touchpad fling never floods the guest.
        out.truncate(24);
        out
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::SmolStr;

    fn ch(s: &str) -> Key {
        Key::Character(SmolStr::new(s))
    }

    #[test]
    fn characters_and_unicode() {
        assert_eq!(char_to_keysym('a'), 0x61);
        assert_eq!(char_to_keysym('\u{e9}'), 0xE9);
        assert_eq!(char_to_keysym('\u{20ac}'), 0x0100_20AC);
        let p = PhysicalKey::Code(KeyCode::KeyA);
        assert_eq!(resolve_keysym(p, &ch("A"), &ch("a"), false), Some(0x41));
        // With Ctrl held the unmodified key wins
        assert_eq!(resolve_keysym(p, &ch("\u{1}"), &ch("a"), true), Some(0x61));
    }

    #[test]
    fn sided_modifiers_and_named_keys() {
        let n = Key::Named(NamedKey::Control);
        assert_eq!(resolve_keysym(PhysicalKey::Code(KeyCode::ControlRight), &n, &n, true), Some(XK_CONTROL_R));
        let f5 = Key::Named(NamedKey::F5);
        assert_eq!(resolve_keysym(PhysicalKey::Code(KeyCode::F5), &f5, &f5, false), Some(0xFFC2));
        // The right Alt key is Option, unless the layout makes it AltGr.
        let right_alt = PhysicalKey::Code(KeyCode::AltRight);
        let (alt, altgr) = (Key::Named(NamedKey::Alt), Key::Named(NamedKey::AltGraph));
        assert_eq!(resolve_keysym(right_alt, &alt, &alt, true), Some(XK_ALT_R));
        assert_eq!(resolve_keysym(right_alt, &altgr, &altgr, false), None);
        let kp = PhysicalKey::Code(KeyCode::Numpad7);
        assert_eq!(resolve_keysym(kp, &ch("7"), &ch("7"), false), Some(0xFFB7));
    }

    #[test]
    fn remap_rules_follow_config_and_exempt_bundles() {
        let exempt = vec!["com.apple.Terminal".to_string()];
        assert!(swap_active(KeyboardRemapMode::SwapCmdCtrl, &exempt, Some("com.apple.Safari")));
        assert!(swap_active(KeyboardRemapMode::SwapCmdCtrl, &exempt, None));
        assert!(!swap_active(KeyboardRemapMode::SwapCmdCtrl, &exempt, Some("com.apple.terminal")));
        assert!(!swap_active(KeyboardRemapMode::Native, &exempt, Some("com.apple.Safari")));
        assert_eq!(remap_keysym(XK_CONTROL_L, true), XK_SUPER_L);
        assert_eq!(remap_keysym(XK_SUPER_R, true), XK_CONTROL_R);
        assert_eq!(remap_keysym(XK_CONTROL_L, false), XK_CONTROL_L);
        assert_eq!(remap_keysym(0x61, true), 0x61);
    }

    #[test]
    fn wheel_accumulates_fractions() {
        let mut w = WheelAccumulator::default();
        assert!(w.push(0.0, 0.4).is_empty());
        assert_eq!(w.push(0.0, 0.7), vec![Scroll::Up]);
        assert_eq!(w.push(-2.0, -1.1), vec![Scroll::Down, Scroll::Right, Scroll::Right]);
        assert_eq!(w.push(0.0, -1000.0).len(), 24);
    }
}
