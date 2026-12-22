//! Paste into macOS password prompts by typing.
//!
//! The lock screen and administrator prompts can ignore Cmd+V, so a short single-line paste is
//! typed as key presses while one of them owns the keyboard. Other apps, including password
//! fields in browsers, get a normal Cmd+V.

use std::io;
use std::time::Duration;

use crate::agent_client::AgentClient;

/// Longer text is not a password, and typing it would take seconds.
const MAX_TYPED_CHARS: usize = 128;

/// Prints the program that has secure keyboard input on, or nothing.
const SECURE_INPUT_OWNER: &str = r#"p=$(/usr/sbin/ioreg -n Root -d1 -w0 | /usr/bin/sed -n 's/.*"kCGSSessionSecureInputPID"=\([0-9]*\).*/\1/p' | /usr/bin/head -n 1)
[ -z "$p" ] || /bin/ps -p "$p" -o comm="#;

const SHIFT_L: u32 = 0xFFE1;
const CONTROL_L: u32 = 0xFFE3;
const CONTROL_R: u32 = 0xFFE4;
const SUPER_L: u32 = 0xFFEB;
const SUPER_R: u32 = 0xFFEC;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Key { down: bool, keysym: u32 },
    DelayMs(u64),
}

/// Key presses that type `text`, or `None` when it must be pasted instead. A trailing line
/// break is dropped, so a paste never submits the prompt.
fn steps(text: &str) -> Option<Vec<Step>> {
    let text = text.trim_end_matches(['\r', '\n']);
    if text.is_empty() || text.chars().count() > MAX_TYPED_CHARS {
        return None;
    }
    let key = |down, keysym| Step::Key { down, keysym };
    // The shortcut's own modifiers are still held.
    let mut out: Vec<Step> =
        [CONTROL_L, CONTROL_R, SUPER_L, SUPER_R, SHIFT_L].map(|k| key(false, k)).to_vec();
    for c in text.chars() {
        let (shift, _) = crate::char_to_qmp_keys(c)?;
        if shift {
            out.extend([key(true, SHIFT_L), Step::DelayMs(8)]);
        }
        out.extend([key(true, c as u32), Step::DelayMs(8), key(false, c as u32)]);
        if shift {
            out.extend([Step::DelayMs(8), key(false, SHIFT_L)]);
        }
        out.push(Step::DelayMs(8));
    }
    Some(out)
}

fn is_password_prompt(program: &str) -> bool {
    let program = program.trim();
    program.ends_with("/loginwindow.app/Contents/MacOS/loginwindow")
        || program.contains("/SecurityAgent.bundle/")
        || program.contains("/LocalAuthentication.framework/")
}

/// The key presses to send instead of Cmd+V, or `None` for a normal paste.
pub(crate) fn typed_for_prompt(agent: &AgentClient, text: &str) -> Option<Vec<Step>> {
    let steps = steps(text)?;
    let request = serde_json::json!({
        "cmd": "exec", "command": "/bin/sh", "args": ["-c", SECURE_INPUT_OWNER],
        "shell": false, "timeout_secs": 1
    });
    let prompt = match agent.request_with_timeout(request, Duration::from_millis(1500)) {
        Ok(reply) => reply["stdout"].as_str().is_some_and(is_password_prompt),
        // The agent starts at sign-in: without one, macOS is at its login screen.
        Err(e) => e.downcast_ref::<io::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::UnexpectedEof
            )
        }),
    };
    prompt.then_some(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Option<String> {
        let mut shift = false;
        let mut out = String::new();
        for step in steps(text)? {
            match step {
                Step::Key { down, keysym: SHIFT_L } => shift = down,
                Step::Key { down: true, keysym } => {
                    let c = char::from_u32(keysym).unwrap();
                    assert_eq!(crate::char_to_qmp_keys(c).unwrap().0, shift, "{c}");
                    out.push(c);
                }
                _ => {}
            }
        }
        assert!(!shift);
        Some(out)
    }

    #[test]
    fn types_a_password_without_submitting_it() {
        assert_eq!(typed("aB3!_x Z\r\n").as_deref(), Some("aB3!_x Z"));
    }

    #[test]
    fn releases_the_shortcut_first() {
        let steps = steps("a").unwrap();
        for k in [CONTROL_L, CONTROL_R, SUPER_L, SUPER_R] {
            assert!(steps[..5].contains(&Step::Key { down: false, keysym: k }));
        }
    }

    #[test]
    fn other_text_is_pasted() {
        for text in ["", "\n", "two\nlines", "tab\there", "caf\u{e9}", &"x".repeat(MAX_TYPED_CHARS + 1)] {
            assert_eq!(steps(text), None, "{text:?}");
        }
    }

    #[test]
    fn only_system_prompts_are_typed_into() {
        for p in [
            "/System/Library/CoreServices/loginwindow.app/Contents/MacOS/loginwindow\n",
            "/System/Library/Frameworks/Security.framework/Versions/A/MachServices/SecurityAgent.bundle/Contents/MacOS/SecurityAgent",
            "/System/Library/Frameworks/LocalAuthentication.framework/Support/coreautha.bundle/Contents/MacOS/coreautha",
        ] {
            assert!(is_password_prompt(p), "{p}");
        }
        for p in ["", "/Applications/Safari.app/Contents/MacOS/Safari", "/System/Applications/Utilities/Terminal.app/Contents/MacOS/Terminal"] {
            assert!(!is_password_prompt(p), "{p}");
        }
    }

    /// Types a password into the focused macOS login or lock screen and presses Return. Set
    /// `ORCHARD_TEST_AGENT`, `ORCHARD_TEST_VNC` and `ORCHARD_TEST_PASSWORD_FILE`.
    #[test]
    #[ignore = "needs a running macOS at its login or lock screen"]
    fn live_prompt_gets_the_password() {
        let var = |name| std::env::var(name).unwrap();
        let agent = AgentClient::new(var("ORCHARD_TEST_AGENT"));
        let password = std::fs::read_to_string(var("ORCHARD_TEST_PASSWORD_FILE")).unwrap();
        let steps = typed_for_prompt(&agent, &password);
        assert!(steps.is_some(), "macOS is not at a password prompt");
        let session = crate::rfb::connect(&var("ORCHARD_TEST_VNC"), &crate::rfb::RfbOptions::loopback()).unwrap();
        let key = |down, keysym| session.writer.key_event(down, keysym).unwrap();
        // As in the viewers, the shortcut is still held when typing starts.
        key(true, CONTROL_L);
        for step in steps.unwrap() {
            match step {
                Step::Key { down, keysym } => key(down, keysym),
                Step::DelayMs(ms) => std::thread::sleep(Duration::from_millis(ms)),
            }
        }
        key(true, 0xFF0D);
        std::thread::sleep(Duration::from_millis(20));
        key(false, 0xFF0D);
        std::thread::sleep(Duration::from_millis(300));
    }
}
