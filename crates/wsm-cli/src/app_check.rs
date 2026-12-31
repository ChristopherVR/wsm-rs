//! An app was opened and no window came: say why instead of just showing the desktop.
//!
//! The check runs through the agent's `exec`, so an older orchard-agent can run it too.

#![cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]

use std::time::Duration;

use crate::agent_client::AgentClient;

const SCRIPT: &str = include_str!("app_check.sh");

#[derive(Debug, PartialEq)]
enum NoWindow {
    MenuBar,
    Loading,
    Crashed(String),
    AppleSilicon,
    NeedsMacos(String, String),
    Damaged,
    Unknown,
}

fn parse(output: &str) -> NoWindow {
    // The last one: a login shell's start files may print first.
    let line = output.lines().rev().find_map(|l| l.trim().strip_prefix("CHECK ")).unwrap_or_default();
    let (reason, detail) = line.split_once(' ').unwrap_or((line, ""));
    let detail = detail.trim();
    match reason {
        "running" if detail == "menu-bar" => NoWindow::MenuBar,
        "running" => NoWindow::Loading,
        "crashed" => NoWindow::Crashed(detail.to_string()),
        "arm64" => NoWindow::AppleSilicon,
        "needs-macos" => match detail.split_once(' ') {
            Some((need, have)) => NoWindow::NeedsMacos(need.to_string(), have.to_string()),
            None => NoWindow::Unknown,
        },
        "damaged" => NoWindow::Damaged,
        _ => NoWindow::Unknown,
    }
}

impl NoWindow {
    /// No window will come, so there is nothing to show.
    fn is_final(&self) -> bool {
        !matches!(self, Self::MenuBar | Self::Loading | Self::Unknown)
    }

    fn message(&self, app: &str) -> String {
        match self {
            Self::MenuBar => tr!("{} is running but has no window: it lives in the macOS menu bar. Showing the whole macOS desktop so you can use it there.", app),
            Self::Loading => tr!("{} is running but has not opened a window yet. It may still be loading. Showing the whole macOS desktop.", app),
            Self::Crashed(why) => tr!("{} crashed while opening ({}).", app, why),
            Self::AppleSilicon => tr!("{} only has code for Apple silicon (arm64), which this macOS cannot run on an Intel or AMD processor.", app),
            Self::NeedsMacos(need, have) => tr!("{} needs macOS {} or later, and this is macOS {}.", app, need, have),
            Self::Damaged => tr!("{} is damaged or its code signature is not valid. Install it again.", app),
            Self::Unknown => tr!("{} opened no window and Orchard could not find out why. Showing the whole macOS desktop.", app).to_string(),
        }
    }
}

/// Say why `app` has no window. An error when none will come; otherwise the caller goes on
/// to show the desktop.
pub(crate) fn no_window(agent: &AgentClient, app: &str) -> anyhow::Result<()> {
    let args = ["-c", SCRIPT, "app-check", app].map(String::from);
    let reason = agent
        .exec_argv("/bin/zsh", &args, Duration::from_secs(30))
        .map_or(NoWindow::Unknown, |r| parse(&r.stdout));
    let message = reason.message(app);
    if reason.is_final() {
        anyhow::bail!(message);
    }
    eprintln!("{message}");
    #[cfg(windows)]
    crate::launch_notice::notice(&message);
    // A launcher has no console either.
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("notify-send").args(["Orchard", &message]).spawn();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_reason_from_the_check() {
        assert_eq!(parse("CHECK running menu-bar\n"), NoWindow::MenuBar);
        assert_eq!(parse("noise\nCHECK running window"), NoWindow::Loading);
        assert_eq!(parse("CHECK crashed EXC_CRASH Abort trap: 6 "), NoWindow::Crashed("EXC_CRASH Abort trap: 6".into()));
        assert_eq!(parse("CHECK arm64"), NoWindow::AppleSilicon);
        assert_eq!(parse("CHECK needs-macos 27.0 26.2"), NoWindow::NeedsMacos("27.0".into(), "26.2".into()));
        assert_eq!(parse("CHECK damaged"), NoWindow::Damaged);
        assert_eq!(parse(""), NoWindow::Unknown);
    }

    #[test]
    fn only_a_window_that_cannot_come_stops_the_viewer() {
        for reason in [NoWindow::MenuBar, NoWindow::Loading, NoWindow::Unknown] {
            assert!(!reason.is_final(), "{reason:?}");
        }
        assert!(NoWindow::AppleSilicon.is_final() && NoWindow::Damaged.is_final());
        assert!(NoWindow::NeedsMacos("27.0".into(), "26.2".into()).message("X").contains("27.0"));
    }

    #[test]
    fn the_script_keeps_unix_line_endings() {
        assert!(!SCRIPT.contains('\r'));
    }
}
