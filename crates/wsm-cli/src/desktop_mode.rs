//! `wsm view --desktop`: show the whole macOS desktop (Dock and desktop icons included) in one
//! window, then put the seamless-mode settings back.
//!
//! Seamless mode keeps the Dock hidden (`com.apple.dock autohide` with a one-day delay) and the
//! desktop icons off (`com.apple.finder CreateDesktop`); `wsm trim` sets both. Desktop mode
//! saves the current values in `~/Library/Application Support/Orchard/desktop-mode.saved`,
//! shows both, and restores the saved values when the window closes. If a desktop session ends
//! without restoring (crash, VM stopped), the next `wsm view` restores them.

use std::time::Duration;

use crate::agent_client::AgentClient;

const SAVED: &str = "$HOME/Library/Application Support/Orchard/desktop-mode.saved";

/// Save the Dock and desktop-icon settings (once: a saved file from an unfinished session keeps
/// the original values), then show the Dock and the desktop icons.
pub fn show_script() -> String {
    format!(
        r#"F="{SAVED}"
mkdir -p "$(dirname "$F")"
if [ ! -f "$F" ]; then
  {{
    printf 'dock_autohide=%s\n' "$(defaults read com.apple.dock autohide 2>/dev/null || echo unset)"
    printf 'dock_delay=%s\n' "$(defaults read com.apple.dock autohide-delay 2>/dev/null || echo unset)"
    printf 'create_desktop=%s\n' "$(defaults read com.apple.finder CreateDesktop 2>/dev/null || echo unset)"
  }} > "$F"
fi
defaults write com.apple.dock autohide -bool false
defaults write com.apple.dock autohide-delay -float 0
defaults write com.apple.finder CreateDesktop -bool true
killall Dock Finder 2>/dev/null || true
"#
    )
}

/// Put back the values [`show_script`] saved (a value that was not set is deleted again).
pub fn restore_script() -> String {
    format!(
        r#"F="{SAVED}"
[ -f "$F" ] || exit 0
v() {{ sed -n "s/^$1=//p" "$F" | head -n 1; }}
b() {{ case "$1" in 1|true|TRUE|YES|yes) echo true ;; *) echo false ;; esac; }}
put() {{
  if [ "$4" = unset ] || [ -z "$4" ]; then defaults delete "$1" "$2" 2>/dev/null
  elif [ "$3" = -bool ]; then defaults write "$1" "$2" -bool "$(b "$4")"
  else defaults write "$1" "$2" "$3" "$4"; fi
}}
put com.apple.dock autohide -bool "$(v dock_autohide)"
put com.apple.dock autohide-delay -float "$(v dock_delay)"
put com.apple.finder CreateDesktop -bool "$(v create_desktop)"
rm -f "$F"
killall Dock Finder 2>/dev/null || true
"#
    )
}

/// Show the Dock and desktop icons. Returns whether macOS accepted the change.
pub fn show(agent: &AgentClient) -> bool {
    agent
        .exec_shell(&show_script(), Duration::from_secs(20))
        .is_ok_and(|r| r.exit_code == 0)
}

/// Restore the seamless-mode settings saved by [`show`] (does nothing if none are saved).
pub fn restore(agent: &AgentClient) {
    let _ = agent.exec_shell(&restore_script(), Duration::from_secs(20));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_saves_once_and_turns_dock_and_icons_on() {
        let s = show_script();
        assert!(s.contains("if [ ! -f \"$F\" ]"), "keeps the first saved values: {s}");
        assert!(s.contains("defaults write com.apple.dock autohide -bool false"));
        assert!(s.contains("defaults write com.apple.finder CreateDesktop -bool true"));
        assert!(s.contains("killall Dock Finder"));
    }

    #[test]
    fn restore_writes_back_or_deletes_each_key() {
        let s = restore_script();
        for key in ["autohide -bool", "autohide-delay -float", "CreateDesktop -bool"] {
            assert!(s.contains(key), "{key}: {s}");
        }
        assert!(s.contains("defaults delete"));
        assert!(s.contains("rm -f \"$F\""));
        assert!(s.starts_with("F=\"$HOME/Library/Application Support/Orchard/desktop-mode.saved\""));
    }
}
