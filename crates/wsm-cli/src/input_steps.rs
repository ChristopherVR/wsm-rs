//! Input that takes more than one event, as steps both viewers send to macOS in order.
//!
//! QEMU's USB keyboard and USB tablet are separate devices that macOS reads separately, so what
//! one sends reaches macOS before the other only with a pause in between.

use std::time::{Duration, Instant};

pub(crate) const SHIFT_L: u32 = 0xFFE1;
const ESCAPE: u32 = 0xFF1B;

/// QEMU passes on one key event every 10 ms and queues the rest. Pointer events do not wait.
const KEY_MS: u64 = 10;

/// Repeats of [`typed_char`] that come faster than this would pile up in QEMU.
pub(crate) const TYPED_REPEAT: Duration = Duration::from_millis(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Key { down: bool, keysym: u32 },
    /// Buttons (and a wheel notch) at the pointer's current place.
    Pointer { mask: u8 },
    DelayMs(u64),
}

const fn key(down: bool, keysym: u32) -> Step {
    Step::Key { down, keysym }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scroll {
    Up,
    Down,
    Left,
    Right,
}

/// Sends wheel notches one by one.
///
/// QEMU adds a notch to the last report while macOS has not read that one, and macOS hardly
/// scrolls for a report with several notches (measured by WSM, https://github.com/mxhm11cr/WSM).
#[derive(Debug, Default)]
pub(crate) struct Wheel {
    /// When the last step of the previous call is sent.
    busy_until: Option<Instant>,
}

impl Wheel {
    const NOTCH_MS: u64 = 4;
    /// Longer than the keyboard's 8 ms polling interval.
    const SHIFT_MS: u64 = 12;
    const MAX_NOTCHES: u32 = 20;
    /// Scrolling faster than macOS can follow is dropped, so it ends soon after the user stops.
    const MAX_BEHIND: Duration = Duration::from_millis(80);

    /// Steps for `notches` in one direction. `held` is the mask of the held mouse buttons.
    ///
    /// The tablet has no sideways wheel and QEMU drops the RFB buttons for it. macOS scrolls
    /// sideways while Shift is held.
    pub(crate) fn steps(&mut self, now: Instant, to: Scroll, notches: u32, held: u8, shift_held: bool) -> Vec<Step> {
        let start = self.busy_until.map_or(now, |t| t.max(now));
        if notches == 0 || start - now > Self::MAX_BEHIND {
            return Vec::new();
        }
        let pause = Step::DelayMs(Self::NOTCH_MS);
        let mut out = Vec::new();
        if self.busy_until.is_some_and(|t| now < t + Duration::from_millis(Self::NOTCH_MS)) {
            out.push(pause);
        }
        let add_shift = matches!(to, Scroll::Left | Scroll::Right) && !shift_held;
        if add_shift {
            out.extend([key(true, SHIFT_L), Step::DelayMs(Self::SHIFT_MS)]);
        }
        let notch = match to {
            Scroll::Up | Scroll::Left => 0x08,
            Scroll::Down | Scroll::Right => 0x10,
        };
        for i in 0..notches.min(Self::MAX_NOTCHES) {
            if i > 0 {
                out.push(pause);
            }
            out.extend([Step::Pointer { mask: held | notch }, Step::Pointer { mask: held }]);
        }
        if add_shift {
            // The last pause keeps Shift off a click or a notch that follows, and lets QEMU pass on
            // the next run's Shift at once.
            let pause = Step::DelayMs(Self::SHIFT_MS);
            out.extend([pause, key(false, SHIFT_L), pause]);
        }
        let total: u64 = out.iter().map(|s| if let Step::DelayMs(ms) = s { *ms } else { 0 }).sum();
        self.busy_until = Some(start + Duration::from_millis(total));
        out
    }
}

/// Cancels a drag in macOS before its files continue as a drag on the host. Release the button
/// after these steps: macOS drops the files where the pointer is if it sees the release first.
pub(crate) fn cancel_drag(held_keys: &[u32]) -> Vec<Step> {
    let mut out: Vec<Step> = held_keys.iter().map(|&k| key(false, k)).collect();
    // 100 ms from when QEMU passes on the release of Escape, behind the keys before it.
    let queued = KEY_MS * (held_keys.len() as u64 + 1);
    out.extend([key(true, ESCAPE), key(false, ESCAPE), Step::DelayMs(100 + queued)]);
    out
}

/// Types `c` when Shift is not as `c` needs it on the US layout, then puts Shift back. `None`:
/// the plain key press is right.
///
/// QEMU turns a character into its key on the US layout and leaves Shift to the viewer. On other
/// layouts the user holds Shift for other characters: `/` is Shift+7 on a German keyboard. QEMU
/// corrects letters itself, through Caps Lock.
pub(crate) fn typed_char(c: char, held_shifts: &[u32]) -> Option<Vec<Step>> {
    let (needs_shift, _) = crate::char_to_qmp_keys(c)?;
    if c.is_ascii_alphabetic() || c.is_ascii_whitespace() || needs_shift != held_shifts.is_empty() {
        return None;
    }
    let shifts = if needs_shift { &[SHIFT_L] } else { held_shifts };
    let set_shift = |down| shifts.iter().map(move |&k| key(down, k));
    let press = [key(true, c as u32), key(false, c as u32)];
    Some(set_shift(needs_shift).chain(press).chain(set_shift(!needs_shift)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT_R: u32 = 0xFFE2;

    fn pauses(steps: &[Step]) -> Vec<u64> {
        steps.iter().filter_map(|s| if let Step::DelayMs(ms) = s { Some(*ms) } else { None }).collect()
    }

    fn masks(steps: &[Step]) -> Vec<u8> {
        steps.iter().filter_map(|s| if let Step::Pointer { mask } = s { Some(*mask) } else { None }).collect()
    }

    #[test]
    fn notches_leave_one_by_one() {
        let now = Instant::now();
        for n in [1, 3, 20] {
            let steps = Wheel::default().steps(now, Scroll::Down, n, 0, false);
            assert_eq!(masks(&steps), [0x10, 0].repeat(n as usize));
            assert_eq!(pauses(&steps), vec![4; n as usize - 1]);
            assert_eq!(steps.last(), Some(&Step::Pointer { mask: 0 }));
        }
        assert!(Wheel::default().steps(now, Scroll::Up, 0, 0, false).is_empty());
        assert_eq!(masks(&Wheel::default().steps(now, Scroll::Up, 500, 0, false)).len(), 40);
    }

    #[test]
    fn notches_of_two_calls_do_not_merge() {
        let mut wheel = Wheel::default();
        let now = Instant::now();
        let ms = Duration::from_millis;
        assert!(pauses(&wheel.steps(now, Scroll::Up, 1, 0, false)).is_empty());
        assert_eq!(pauses(&wheel.steps(now + ms(1), Scroll::Up, 1, 0, false)), [4]);
        assert!(pauses(&wheel.steps(now + ms(50), Scroll::Up, 1, 0, false)).is_empty());
    }

    #[test]
    fn scrolling_ends_soon_after_the_user_stops() {
        for to in [Scroll::Down, Scroll::Right] {
            let mut wheel = Wheel::default();
            let start = Instant::now();
            let mut sent = 0;
            for i in 0..1000 {
                let now = start + Duration::from_millis(i);
                sent += pauses(&wheel.steps(now, to, 20, 0, false)).iter().sum::<u64>();
            }
            assert!((900..1250).contains(&sent), "{to:?}: {sent}");
        }
    }

    #[test]
    fn sideways_scrolling_holds_shift() {
        let now = Instant::now();
        for (to, notch) in [(Scroll::Left, 0x08), (Scroll::Right, 0x10)] {
            // The left button is held: it stays in every mask.
            let steps = Wheel::default().steps(now, to, 2, 1, false);
            assert_eq!(steps[..2], [key(true, SHIFT_L), Step::DelayMs(12)]);
            assert_eq!(steps[steps.len() - 3..], [Step::DelayMs(12), key(false, SHIFT_L), Step::DelayMs(12)]);
            assert_eq!(masks(&steps), [1 | notch, 1, 1 | notch, 1]);
            // The user's own Shift is enough.
            let steps = Wheel::default().steps(now, to, 2, 0, true);
            assert!(!steps.iter().any(|s| matches!(s, Step::Key { .. })));
            assert_eq!(masks(&steps), [notch, 0, notch, 0]);
        }
    }

    #[test]
    fn a_drag_is_cancelled_well_before_the_release() {
        let escape = |ms| [key(true, ESCAPE), key(false, ESCAPE), Step::DelayMs(ms)];
        assert_eq!(cancel_drag(&[]), escape(110));
        let steps = cancel_drag(&[SHIFT_L, 0xFFE9]);
        assert_eq!(steps[..2], [key(false, SHIFT_L), key(false, 0xFFE9)]);
        assert_eq!(steps[2..], escape(130));
    }

    /// What macOS types with the US layout, for keys sent as QEMU does.
    fn typed(c: char, held: &[u32]) -> String {
        let steps = typed_char(c, held).unwrap_or(vec![key(true, c as u32), key(false, c as u32)]);
        let mut shifts = held.to_vec();
        let mut out = String::new();
        for step in steps {
            match step {
                Step::Key { down, keysym: k @ (SHIFT_L | SHIFT_R) } => {
                    shifts.retain(|&s| s != k);
                    if down {
                        shifts.push(k);
                    }
                }
                Step::Key { down: true, keysym } => {
                    let (_, qcode) = crate::char_to_qmp_keys(char::from_u32(keysym).unwrap()).unwrap();
                    let shifted = !shifts.is_empty();
                    out.extend((' '..='~').filter(|&c| crate::char_to_qmp_keys(c) == Some((shifted, qcode))));
                }
                _ => {}
            }
        }
        assert_eq!(shifts, held, "{c}: Shift is left as the user holds it");
        out
    }

    #[test]
    fn punctuation_of_other_layouts_is_typed() {
        // German: Shift+7, Shift+0, #, AltGr+Q. French and Turkish digits and signs. The number
        // pad's + and * on any layout.
        for (c, shift) in [
            ('/', true), ('=', true), ('#', false), ('@', false), ('1', true), ('9', true), ('.', true),
            ('!', false), ('(', false), ('\'', true), ('+', false), ('*', false), ('<', false), ('|', false),
        ] {
            let held: &[&[u32]] = if shift { &[&[SHIFT_L], &[SHIFT_R], &[SHIFT_L, SHIFT_R]] } else { &[&[]] };
            for held in held {
                assert!(typed_char(c, held).is_some(), "{c}");
                assert_eq!(typed(c, held), c.to_string());
            }
        }
    }

    #[test]
    fn a_us_layout_sends_plain_key_presses() {
        for c in ' '..='~' {
            let (shift, _) = crate::char_to_qmp_keys(c).unwrap();
            assert_eq!(typed_char(c, if shift { &[SHIFT_L] } else { &[] }), None, "{c}");
        }
        // Shift+Space, letters with Caps Lock and characters without a US key are left alone.
        for c in [' ', 'a', '\u{e4}', '\u{20ac}'] {
            assert_eq!(typed_char(c, &[SHIFT_L]), None);
        }
        assert_eq!(typed_char('A', &[]), None);
    }
}
