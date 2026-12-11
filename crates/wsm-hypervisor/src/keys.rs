//! Keyboard and pointer input for QEMU over QMP `input-send-event`.
//!
//! `wsm install-os` types commands into macOS Recovery's Terminal through QEMU's USB keyboard.
//! That keyboard is polled every 10 ms and queues at most 16 events, so text typed in one burst
//! loses and repeats keys. Each character is therefore sent as explicit key-down and key-up
//! events with a pause after each, held modifiers are released before typing starts, and the
//! pace can be slowed down when a line still arrives garbled.
//!
//! The pacing approach (explicit down/up, modifier release, just above the 10 ms poll) follows
//! WSM's `QmpUnixClient::type_ascii_text` (https://github.com/mxhm11cr/WSM, Copyright 2026
//! mxhm11cr and WSM contributors, Apache-2.0); this is an independent implementation.

use std::time::Duration;

use serde_json::{Value, json};

/// Map a printable ASCII character (or newline / tab) on a US keyboard layout to
/// `(needs_shift, qcode)`.
pub fn char_to_qcode(ch: char) -> Option<(bool, &'static str)> {
    Some(match ch {
        'a'..='z' => (false, LETTERS[(ch as u8 - b'a') as usize]),
        'A'..='Z' => (true, LETTERS[(ch as u8 - b'A') as usize]),
        '0'..='9' => (false, DIGITS[(ch as u8 - b'0') as usize]),
        ' ' => (false, "spc"),
        '\n' => (false, "ret"),
        '\t' => (false, "tab"),
        '-' => (false, "minus"),
        '_' => (true, "minus"),
        '=' => (false, "equal"),
        '+' => (true, "equal"),
        '[' => (false, "bracket_left"),
        '{' => (true, "bracket_left"),
        ']' => (false, "bracket_right"),
        '}' => (true, "bracket_right"),
        '\\' => (false, "backslash"),
        '|' => (true, "backslash"),
        ';' => (false, "semicolon"),
        ':' => (true, "semicolon"),
        '\'' => (false, "apostrophe"),
        '"' => (true, "apostrophe"),
        '`' => (false, "grave_accent"),
        '~' => (true, "grave_accent"),
        ',' => (false, "comma"),
        '<' => (true, "comma"),
        '.' => (false, "dot"),
        '>' => (true, "dot"),
        '/' => (false, "slash"),
        '?' => (true, "slash"),
        '!' => (true, "1"),
        '@' => (true, "2"),
        '#' => (true, "3"),
        '$' => (true, "4"),
        '%' => (true, "5"),
        '^' => (true, "6"),
        '&' => (true, "7"),
        '*' => (true, "8"),
        '(' => (true, "9"),
        ')' => (true, "0"),
        _ => return None,
    })
}

const LETTERS: [&str; 26] = [
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r", "s",
    "t", "u", "v", "w", "x", "y", "z",
];
const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// Modifier keys released before typing, in case one was left held down.
pub const MODIFIERS: [&str; 8] = [
    "shift", "shift_r", "ctrl", "ctrl_r", "alt", "alt_r", "meta_l", "meta_r",
];

/// Whether every character of `text` can be typed.
pub fn is_typable(text: &str) -> bool {
    text.chars().all(|c| char_to_qcode(c).is_some())
}

/// Keystroke timing. The defaults sit just above the USB keyboard's 10 ms poll interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypingPace {
    /// How long a key is held down.
    pub hold: Duration,
    /// Pause after a key is released.
    pub gap: Duration,
}

impl Default for TypingPace {
    fn default() -> Self {
        Self {
            hold: Duration::from_millis(14),
            gap: Duration::from_millis(14),
        }
    }
}

impl TypingPace {
    /// `factor` times slower (used after a line arrived garbled).
    pub fn slower(self, factor: u32) -> Self {
        Self {
            hold: self.hold * factor.max(1),
            gap: self.gap * factor.max(1),
        }
    }
}

/// One QMP `input-send-event` key event.
pub fn key_event(qcode: &str, down: bool) -> Value {
    json!({ "type": "key", "data": { "down": down, "key": { "type": "qcode", "data": qcode } } })
}

/// `input-send-event` arguments for a set of key events.
pub fn events_args(events: Vec<Value>) -> Value {
    json!({ "events": events })
}

/// Down events for `keys` in order, and up events in reverse order (a chord such as
/// Shift+Cmd+T).
pub fn chord_events(keys: &[&str]) -> (Vec<Value>, Vec<Value>) {
    let down = keys.iter().map(|k| key_event(k, true)).collect();
    let up = keys.iter().rev().map(|k| key_event(k, false)).collect();
    (down, up)
}

/// Absolute pointer position for the USB tablet: `fx`, `fy` are fractions of the screen.
pub fn pointer_abs_events(fx: f64, fy: f64) -> Vec<Value> {
    let scale = |f: f64| (f.clamp(0.0, 1.0) * 32767.0).round() as i64;
    vec![
        json!({ "type": "abs", "data": { "axis": "x", "value": scale(fx) } }),
        json!({ "type": "abs", "data": { "axis": "y", "value": scale(fy) } }),
    ]
}

/// Left button press or release.
pub fn button_event(down: bool) -> Value {
    json!({ "type": "btn", "data": { "down": down, "button": "left" } })
}

/// One keystroke: the key-down events, then the key-up events.
pub type Keystroke = (Vec<Value>, Vec<Value>);

/// The `(down, up)` event batches that type `text`, one pair per character. Fails on the first
/// character that has no key on a US layout.
pub fn text_keystrokes(text: &str) -> Result<Vec<Keystroke>, char> {
    text.chars()
        .map(|c| {
            let (shift, qcode) = char_to_qcode(c).ok_or(c)?;
            Ok(if shift {
                chord_events(&["shift", qcode])
            } else {
                chord_events(&[qcode])
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_printable_ascii_character() {
        for b in 0x20u8..0x7f {
            let c = b as char;
            assert!(char_to_qcode(c).is_some(), "{c:?} has no key");
        }
        assert_eq!(char_to_qcode('a'), Some((false, "a")));
        assert_eq!(char_to_qcode('Z'), Some((true, "z")));
        assert_eq!(char_to_qcode('7'), Some((false, "7")));
        assert_eq!(char_to_qcode('&'), Some((true, "7")));
        assert_eq!(char_to_qcode('"'), Some((true, "apostrophe")));
        assert_eq!(char_to_qcode('\n'), Some((false, "ret")));
        assert_eq!(char_to_qcode('é'), None);
        assert!(is_typable("diskutil list | grep -q 'x' && echo \"$V\"\n"));
        assert!(!is_typable("caf\u{e9}"));
    }

    #[test]
    fn shifted_characters_press_shift_first_and_release_it_last() {
        let strokes = text_keystrokes("A").unwrap();
        assert_eq!(strokes.len(), 1);
        let (down, up) = &strokes[0];
        assert_eq!(down[0]["data"]["key"]["data"], "shift");
        assert_eq!(down[0]["data"]["down"], true);
        assert_eq!(down[1]["data"]["key"]["data"], "a");
        assert_eq!(up[0]["data"]["key"]["data"], "a");
        assert_eq!(up[1]["data"]["key"]["data"], "shift");
        assert_eq!(up[1]["data"]["down"], false);
        assert_eq!(text_keystrokes("ok\u{e9}"), Err('\u{e9}'));
    }

    #[test]
    fn pointer_positions_scale_to_the_tablet_range() {
        let e = pointer_abs_events(0.5, 1.5);
        assert_eq!(e[0]["data"]["value"], 16384);
        assert_eq!(e[1]["data"]["value"], 32767);
        assert_eq!(button_event(true)["data"]["button"], "left");
    }

    #[test]
    fn slower_pace_multiplies_both_delays() {
        let p = TypingPace::default().slower(3);
        assert_eq!(p.hold, Duration::from_millis(42));
        assert_eq!(p.gap, Duration::from_millis(42));
    }
}
