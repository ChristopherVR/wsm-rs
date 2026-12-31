//! When the background clipboard sync may read what was just copied on Windows.
//!
//! Only one program can have the Windows clipboard open. Reading it right after each copy can
//! make a paste in another Windows program do nothing (WSM #338, whose fix this follows). So a
//! copy is left alone for a moment, unless a macOS window is in front: then the next paste is
//! likely to go there. Ctrl+V in a macOS window does not wait for this.
//!
//! Adapted from WSM `services.cpp` (Apache-2.0, Copyright 2026 mxhm11cr and WSM contributors),
//! rewritten in Rust.

use std::time::{Duration, Instant};

/// How long the clipboard must have stayed the same before it is read.
const QUIET: Duration = Duration::from_secs(1);

/// The clipboard as the background sync finds it.
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
pub enum HostClip {
    /// Another program has it open: look again later.
    Busy,
    /// No text, or its owner asked clipboard monitors to leave it alone (password managers).
    Nothing,
    Text(String),
}

/// The newest change that is not synced yet, and when it was first seen.
#[derive(Default)]
pub struct CopyWait(Option<(u32, Instant)>);

impl CopyWait {
    /// Whether to read the clipboard now. `seq` is its sequence number, `synced` the one that was
    /// handled last. Stays true until the caller has handled `seq`.
    pub fn ready(&mut self, seq: u32, synced: u32, now: Instant, mac_window_in_front: bool) -> bool {
        if seq == synced {
            self.0 = None;
            return false;
        }
        let since = match self.0 {
            Some((seen, since)) if seen == seq => since,
            _ => {
                self.0 = Some((seq, now));
                now
            }
        };
        mac_window_in_front || now.duration_since(since) >= QUIET
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TICK: Duration = Duration::from_millis(350);

    #[test]
    fn a_copy_is_left_alone_for_a_second() {
        let (mut wait, t) = (CopyWait::default(), Instant::now());
        assert!(!wait.ready(5, 5, t, false));
        assert!(!wait.ready(6, 5, t, false));
        assert!(!wait.ready(6, 5, t + TICK * 2, false));
        assert!(wait.ready(6, 5, t + TICK * 3, false));
        // Another program had it open: still due at the next look.
        assert!(wait.ready(6, 5, t + TICK * 4, false));
        assert!(!wait.ready(6, 6, t + TICK * 5, false));
    }

    #[test]
    fn each_new_copy_starts_the_wait_again() {
        let (mut wait, t) = (CopyWait::default(), Instant::now());
        assert!(!wait.ready(6, 5, t, false));
        assert!(!wait.ready(7, 5, t + TICK * 2, false));
        assert!(!wait.ready(7, 5, t + TICK * 4, false));
        assert!(wait.ready(7, 5, t + TICK * 5, false));
    }

    #[test]
    fn a_macos_window_in_front_gets_it_at_once() {
        let (mut wait, t) = (CopyWait::default(), Instant::now());
        assert!(wait.ready(6, 5, t, true));
        assert!(!wait.ready(7, 6, t, false));
        assert!(wait.ready(7, 6, t + TICK, true));
        assert!(!wait.ready(7, 7, t + TICK, true), "nothing new to read");
    }
}
