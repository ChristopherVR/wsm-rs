use wsm_core::{CompositorConfig, KeyboardRemapMode};
use wsm_proto::{InputMessage, ModifierFlags, WindowId};

/// Translate a Windows Virtual-Key code (`VK_*`) to a macOS Carbon virtual keycode (`kVK_*`).
pub fn windows_vk_to_macos_vk(vk: u16) -> Option<u16> {
    let mac = match vk {
        0x41 => 0x00, // A
        0x53 => 0x01, // S
        0x44 => 0x02, // D
        0x46 => 0x03, // F
        0x48 => 0x04, // H
        0x47 => 0x05, // G
        0x5A => 0x06, // Z
        0x58 => 0x07, // X
        0x43 => 0x08, // C
        0x56 => 0x09, // V
        0x42 => 0x0B, // B
        0x51 => 0x0C, // Q
        0x57 => 0x0D, // W
        0x45 => 0x0E, // E
        0x52 => 0x0F, // R
        0x59 => 0x10, // Y
        0x54 => 0x11, // T
        0x31 => 0x12, // 1
        0x32 => 0x13, // 2
        0x33 => 0x14, // 3
        0x34 => 0x15, // 4
        0x36 => 0x16, // 6
        0x35 => 0x17, // 5
        0xBB => 0x18, // =
        0x39 => 0x19, // 9
        0x37 => 0x1A, // 7
        0xBD => 0x1B, // -
        0x38 => 0x1C, // 8
        0x30 => 0x1D, // 0
        0xDD => 0x1E, // ]
        0x4F => 0x1F, // O
        0x55 => 0x20, // U
        0xDB => 0x21, // [
        0x49 => 0x22, // I
        0x50 => 0x23, // P
        0x0D => 0x24, // Return
        0x4C => 0x25, // L
        0x4A => 0x26, // J
        0xDE => 0x27, // '
        0x4B => 0x28, // K
        0xBA => 0x29, // ;
        0xDC => 0x2A, // \
        0xBC => 0x2B, // ,
        0xBF => 0x2C, // /
        0x4E => 0x2D, // N
        0x4D => 0x2E, // M
        0xBE => 0x2F, // .
        0x09 => 0x30, // Tab
        0x20 => 0x31, // Space
        0xC0 => 0x32, // `
        0x08 => 0x33, // Backspace / Delete
        0x1B => 0x35, // Escape
        0x5B => 0x37, // Left Win -> Command
        0x10 | 0xA0 => 0x38, // Left Shift
        0x14 => 0x39, // Caps Lock
        0x12 | 0xA4 => 0x3A, // Left Alt -> Option
        0x11 | 0xA2 => 0x3B, // Left Ctrl
        0xA1 => 0x3C, // Right Shift
        0xA5 => 0x3D, // Right Alt -> Right Option
        0xA3 => 0x3E, // Right Ctrl
        0x25 => 0x7B, // Left Arrow
        0x27 => 0x7C, // Right Arrow
        0x28 => 0x7D, // Down Arrow
        0x26 => 0x7E, // Up Arrow
        0x2E => 0x75, // Forward Delete
        0x24 => 0x73, // Home
        0x23 => 0x77, // End
        0x21 => 0x74, // Page Up
        0x22 => 0x79, // Page Down
        0x70 => 0x7A, // F1
        0x71 => 0x78, // F2
        0x72 => 0x63, // F3
        0x73 => 0x76, // F4
        0x74 => 0x60, // F5
        0x75 => 0x61, // F6
        0x76 => 0x62, // F7
        0x77 => 0x64, // F8
        0x78 => 0x65, // F9
        0x79 => 0x6D, // F10
        0x7A => 0x67, // F11
        0x7B => 0x6F, // F12
        _ => return None,
    };
    Some(mac)
}

/// Translate a Linux evdev keycode (`KEY_*`) to a macOS Carbon virtual keycode (`kVK_*`).
pub fn linux_evdev_to_macos_vk(evdev: u16) -> Option<u16> {
    let mac = match evdev {
        1 => 0x35,  // KEY_ESC
        2 => 0x12,  // KEY_1
        3 => 0x13,  // KEY_2
        4 => 0x14,  // KEY_3
        5 => 0x15,  // KEY_4
        6 => 0x17,  // KEY_5
        7 => 0x16,  // KEY_6
        8 => 0x1A,  // KEY_7
        9 => 0x1C,  // KEY_8
        10 => 0x19, // KEY_9
        11 => 0x1D, // KEY_0
        14 => 0x33, // KEY_BACKSPACE
        15 => 0x30, // KEY_TAB
        16 => 0x0C, // KEY_Q
        17 => 0x0D, // KEY_W
        18 => 0x0E, // KEY_E
        19 => 0x0F, // KEY_R
        20 => 0x11, // KEY_T
        21 => 0x10, // KEY_Y
        22 => 0x20, // KEY_U
        23 => 0x22, // KEY_I
        24 => 0x1F, // KEY_O
        25 => 0x23, // KEY_P
        28 => 0x24, // KEY_ENTER
        29 => 0x3B, // KEY_LEFTCTRL
        30 => 0x00, // KEY_A
        31 => 0x01, // KEY_S
        32 => 0x02, // KEY_D
        33 => 0x03, // KEY_F
        34 => 0x05, // KEY_G
        35 => 0x04, // KEY_H
        36 => 0x26, // KEY_J
        37 => 0x28, // KEY_K
        38 => 0x25, // KEY_L
        42 => 0x38, // KEY_LEFTSHIFT
        44 => 0x06, // KEY_Z
        45 => 0x07, // KEY_X
        46 => 0x08, // KEY_C
        47 => 0x09, // KEY_V
        48 => 0x0B, // KEY_B
        49 => 0x2D, // KEY_N
        50 => 0x2E, // KEY_M
        56 => 0x3A, // KEY_LEFTALT -> Option
        57 => 0x31, // KEY_SPACE
        103 => 0x7E, // KEY_UP
        105 => 0x7B, // KEY_LEFT
        106 => 0x7C, // KEY_RIGHT
        108 => 0x7D, // KEY_DOWN
        125 => 0x37, // KEY_LEFTMETA -> Command
        _ => return None,
    };
    Some(mac)
}

/// Apply ergonomic Windows/Linux `Ctrl <-> Cmd` remapping unless the target macOS app
/// is in the exempt list (e.g. Terminal.app, iTerm2).
pub fn remap_modifiers_for_bundle(
    mut mods: ModifierFlags,
    bundle_id: &str,
    config: &CompositorConfig,
) -> ModifierFlags {
    if config.keyboard_remap == KeyboardRemapMode::SwapCmdCtrl
        && !config.remap_exempt_bundles.iter().any(|b| b == bundle_id)
    {
        std::mem::swap(&mut mods.control, &mut mods.meta_command);
    }
    mods
}

pub struct InputRouter {
    config: CompositorConfig,
}

impl InputRouter {
    pub fn new(config: CompositorConfig) -> Self {
        Self { config }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_key_event(
        &self,
        window_id: WindowId,
        bundle_id: &str,
        macos_keycode: u16,
        text: Option<String>,
        pressed: bool,
        repeat: bool,
        modifiers: ModifierFlags,
        timestamp_ns: u64,
    ) -> InputMessage {
        let remapped = remap_modifiers_for_bundle(modifiers, bundle_id, &self.config);
        InputMessage::Key {
            window_id,
            macos_keycode,
            text,
            pressed,
            repeat,
            modifiers: remapped,
            timestamp_ns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_ctrl_and_cmd_in_safari_but_not_terminal() {
        let cfg = wsm_core::WsmConfig::default().compositor;
        let ctrl_c = ModifierFlags {
            control: true,
            ..Default::default()
        };

        let safari = remap_modifiers_for_bundle(ctrl_c, "com.apple.Safari", &cfg);
        assert!(safari.meta_command);
        assert!(!safari.control);

        let term = remap_modifiers_for_bundle(ctrl_c, "com.apple.Terminal", &cfg);
        assert!(term.control);
        assert!(!term.meta_command);
    }

    #[test]
    fn maps_windows_and_linux_keys_consistently() {
        assert_eq!(windows_vk_to_macos_vk(0x43), Some(0x08)); // C
        assert_eq!(linux_evdev_to_macos_vk(46), Some(0x08)); // KEY_C
        assert_eq!(windows_vk_to_macos_vk(0x0D), Some(0x24)); // Return
        assert_eq!(linux_evdev_to_macos_vk(28), Some(0x24)); // KEY_ENTER
    }
}
