//! macOS's automatic login: turning it on and off (`wsm autologin`), and putting back what
//! macOS lost of it.
//!
//! macOS keeps it in two places: `autoLoginUser` in the login window's preferences, and the
//! password in `/etc/kcpassword`. The scripts run through orchard-agent. Secrets travel in the
//! exec environment (`$ORCHARD_PW`, `$ORCHARD_KC_B64`), never in a command line other macOS
//! users could see with `ps`.
//!
//! Restoring follows WSM 0.3.0 (`restore_auto_login` in `runtime_password.cpp`, Apache-2.0,
//! Copyright 2026 mxhm11cr and WSM contributors), modified for Orchard: what the user turned
//! off stays off, and macOS is not restarted.

use std::time::Duration;

use anyhow::{Result, bail};

use crate::agent::{AgentClient, encode_base64};
use crate::provision::account::AccountFile;
use crate::provision::payload::encode_kcpassword;

/// `S`: sudo with the account's password, which passwordless sudo does not read.
const SUDO: &str = r#"S() { printf '%s\n' "$ORCHARD_PW" | sudo -S -p '' "$@"; }"#;

/// Turn automatic login on with the password file `$kc`. The preferences stay readable for
/// everyone (macOS's own mode): loginwindow cannot use the automatic login in a file only root
/// can read, and with a `umask` for the password file `defaults` may create one (after WSM PR
/// #344).
const TURN_ON: &str = r#"set -e
S mv "$kc" /etc/kcpassword; S chmod 600 /etc/kcpassword; S chown root:wheel /etc/kcpassword
S defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser -string "$ORCHARD_USER"
S defaults write /Library/Preferences/com.apple.loginwindow DisableScreenLock -bool true
S chmod 644 /Library/Preferences/com.apple.loginwindow.plist"#;

/// `accepted`: whether macOS accepts `$ORCHARD_PW` for the signed-in user. `sudo -v` asks for
/// the password although Orchard's sudo rule needs none, because the administrators' rule does
/// (sudoers `verifypw`, default `all`). If it does not ask, nothing is known, which counts as no.
const ACCEPTED: &str = r#"accepted() {
  sudo -k
  sudo -n -v >/dev/null 2>&1 && return 1
  printf '%s\n' "$ORCHARD_PW" | sudo -S -p '' -v >/dev/null 2>&1 && { sudo -k; return 0; }
  return 1
}"#;

/// Both places gone is how macOS itself turns automatic login off, so that stays. What counts
/// as lost, always for the signed-in user `$ORCHARD_USER`:
/// - `autoLoginUser` still names the user, but the password file is missing or has another
///   password than `$ORCHARD_PW` (which macOS must accept first), or only root can read the
///   preferences.
/// - `autoLoginUser` is gone, but so is `DisableScreenLock`, which Orchard keeps in the same
///   file, and the password file is still Orchard's: the whole file was replaced. Turning
///   automatic login off removes only the one key.
const RESTORE: &str = r#"
prefs=/Library/Preferences/com.apple.loginwindow
[ "$(id -un)" = "$ORCHARD_USER" ] || { echo OTHER; exit 0; }
# With FileVault on, macOS does not allow automatic login.
[ "$(fdesetup status 2>/dev/null | head -n 1)" = 'FileVault is Off.' ] || { echo OTHER; exit 0; }
S true 2>/dev/null || { echo REFUSED; exit 0; }
on=$(S defaults read "$prefs" autoLoginUser 2>/dev/null)
[ -z "$on" ] || [ "$on" = "$ORCHARD_USER" ] || { echo OTHER; exit 0; }
umask 077
kc=$(mktemp /tmp/orchard.kc.XXXXXX) || exit 1
trap 'rm -f "$kc"' EXIT
printf '%s' "$ORCHARD_KC_B64" | base64 -D > "$kc" || exit 1
same=0
S cmp -s "$kc" /etc/kcpassword 2>/dev/null && same=1
if [ -z "$on" ]; then
  [ "$same" = 1 ] || { echo OFF; exit 0; }
  S defaults read "$prefs" DisableScreenLock >/dev/null 2>&1 && { echo OFF; exit 0; }
elif [ "$same" = 1 ]; then
  [ -r "$prefs.plist" ] && { echo READY; exit 0; }
else
  accepted || { echo REFUSED; exit 0; }
fi
"#;

/// What `wsm autologin` runs in macOS.
pub fn script(disable: bool) -> String {
    if disable {
        format!(
            "{SUDO}; \
             S defaults delete /Library/Preferences/com.apple.loginwindow autoLoginUser 2>/dev/null || true; \
             S rm -f /etc/kcpassword && echo 'Automatic login disabled.'"
        )
    } else {
        format!(
            "set -e; umask 077; {SUDO}\n\
             kc=$(mktemp /tmp/orchard.kc.XXXXXX); printf '%s' \"$ORCHARD_KC_B64\" | base64 -D > \"$kc\"\n\
             {TURN_ON}\n\
             echo \"Automatic login enabled for $ORCHARD_USER.\""
        )
    }
}

fn restore_script() -> String {
    format!("{SUDO}\n{ACCEPTED}\n{RESTORE}{TURN_ON}\necho RESTORED")
}

/// What [`restore`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoLogin {
    /// Nothing is missing.
    Ready,
    /// A missing or outdated part was written again.
    Restored,
    /// Automatic login is off, and that looks like somebody's choice.
    Off,
    /// Another user is signed in or signs in automatically, or FileVault is on.
    NotOurs,
    /// macOS did not accept the saved password, so nothing was written.
    PasswordRefused,
}

fn outcome(stdout: &str) -> Option<AutoLogin> {
    Some(match stdout.lines().last()?.trim() {
        "READY" => AutoLogin::Ready,
        "RESTORED" => AutoLogin::Restored,
        "OFF" => AutoLogin::Off,
        "OTHER" => AutoLogin::NotOurs,
        "REFUSED" => AutoLogin::PasswordRefused,
        _ => return None,
    })
}

/// Put back what is missing of `account`'s automatic login. It counts from macOS's next start.
pub fn restore(agent: &AgentClient, account: &AccountFile) -> Result<AutoLogin> {
    let kc = encode_base64(&encode_kcpassword(&account.password));
    let env = [
        ("ORCHARD_USER", account.user.as_str()),
        ("ORCHARD_PW", account.password.as_str()),
        ("ORCHARD_KC_B64", kc.as_str()),
    ];
    let r = agent.exec_shell_env(&restore_script(), &env, Duration::from_secs(45))?;
    match outcome(&r.stdout) {
        Some(found) if r.exit_code == 0 && !r.timed_out => Ok(found),
        _ => bail!("checking macOS's automatic login failed (exit {}): {}", r.exit_code, r.stderr.trim()),
    }
}

/// Whether macOS accepts the password of `account`, whose user must be the signed-in one.
pub fn password_accepted(agent: &AgentClient, account: &AccountFile) -> Result<bool> {
    let env = [("ORCHARD_USER", account.user.as_str()), ("ORCHARD_PW", account.password.as_str())];
    let r = agent.exec_shell_env(&password_script(), &env, Duration::from_secs(30))?;
    Ok(r.exit_code == 0 && !r.timed_out && r.stdout.trim() == "ACCEPTED")
}

fn password_script() -> String {
    format!("{ACCEPTED}\n[ \"$(id -un)\" = \"$ORCHARD_USER\" ] && accepted && echo ACCEPTED")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autologin_leaves_the_login_preferences_readable() {
        let on = script(false);
        let readable = on.find("chmod 644 /Library/Preferences/com.apple.loginwindow.plist").unwrap();
        assert!(on.rfind("defaults write").unwrap() < readable, "defaults may replace the file");
        assert!(on.contains("chmod 600 /etc/kcpassword"));
        assert!(!script(true).contains("chmod"));
    }

    #[test]
    fn restoring_never_restarts_macos_and_checks_before_it_writes() {
        let s = restore_script();
        for word in ["shutdown", "reboot", "killall", "launchctl", "authonly"] {
            assert!(!s.contains(word), "{word}");
        }
        assert!(s.find("FileVault is Off.").unwrap() < s.find("S mv").unwrap());
        assert!(s.find("accepted ||").unwrap() < s.find("S mv").unwrap());
    }

    #[test]
    fn reads_the_last_line() {
        assert_eq!(outcome("noise\nRESTORED\n"), Some(AutoLogin::Restored));
        assert_eq!(outcome("OFF"), Some(AutoLogin::Off));
        assert_eq!(outcome("noise"), None);
        assert_eq!(outcome(""), None);
    }

    /// A folder that stands in for macOS's disk, with shell functions for its tools. Preferences
    /// are one file per key.
    #[cfg(unix)]
    struct Mac {
        dir: std::path::PathBuf,
        /// macOS's password, and whether sudo asks for it at all.
        password: &'static str,
        sudo_asks: bool,
        filevault: &'static str,
        user: &'static str,
    }

    #[cfg(unix)]
    const TOOLS: &str = r#"
id() { echo "$MAC_USER"; }
fdesetup() { echo "$MAC_FILEVAULT"; }
base64() { command base64 -d; }
chown() { :; }
sudo() {
  case "$1" in
    -k) return 0 ;;
    -n) [ "$MAC_SUDO_ASKS" = 0 ]; return ;;
  esac
  shift 3
  if [ "$1" = -v ]; then read -r typed; [ "$typed" = "$MAC_PW" ]; return; fi
  "$@"
}
defaults() {
  case "$1" in
    read) cat "$2.d/$3" 2>/dev/null ;;
    write) mkdir -p "$2.d"; echo "$5" > "$2.d/$3"; touch "$2.plist" ;;
    delete) rm "$2.d/$3" ;;
  esac
}
"#;

    #[cfg(unix)]
    impl Mac {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("wsm-autologin-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["etc", "Library/Preferences", "tmp"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            let mac = Self { dir, password: "right", sudo_asks: true, filevault: "FileVault is Off.", user: "orchard" };
            assert!(mac.run(&script(false), "right").contains("enabled for orchard"));
            mac
        }

        fn run(&self, script: &str, saved: &str) -> String {
            let root = self.dir.display().to_string();
            let script = script
                .replace("/Library/", &format!("{root}/Library/"))
                .replace("/etc/", &format!("{root}/etc/"))
                .replace("/tmp/orchard", &format!("{root}/tmp/orchard"));
            let out = std::process::Command::new("bash")
                .args(["-c", &format!("{TOOLS}\n{script}")])
                .env("ORCHARD_USER", "orchard")
                .env("ORCHARD_PW", saved)
                .env("ORCHARD_KC_B64", encode_base64(&encode_kcpassword(saved)))
                .env("MAC_PW", self.password)
                .env("MAC_USER", self.user)
                .env("MAC_FILEVAULT", self.filevault)
                .env("MAC_SUDO_ASKS", if self.sudo_asks { "1" } else { "0" })
                .output()
                .unwrap();
            assert_eq!(std::fs::read_dir(self.dir.join("tmp")).unwrap().count(), 0, "a password file was left");
            String::from_utf8(out.stdout).unwrap()
        }

        fn restore(&self, saved: &str) -> Option<AutoLogin> {
            outcome(&self.run(&restore_script(), saved))
        }

        fn key(&self, name: &str) -> std::path::PathBuf {
            self.dir.join("Library/Preferences/com.apple.loginwindow.d").join(name)
        }

        fn kc(&self) -> std::path::PathBuf {
            self.dir.join("etc/kcpassword")
        }

        fn is_on(&self, password: &str) -> bool {
            std::fs::read_to_string(self.key("autoLoginUser")).is_ok_and(|u| u == "orchard\n")
                && std::fs::read(self.kc()).is_ok_and(|k| k == encode_kcpassword(password))
        }
    }

    #[cfg(unix)]
    impl Drop for Mac {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_lost_part_is_written_again() {
        let mac = Mac::new("lost");
        assert!(mac.is_on("right"));
        assert_eq!(mac.restore("right"), Some(AutoLogin::Ready));

        std::fs::remove_file(mac.kc()).unwrap();
        assert_eq!(mac.restore("right"), Some(AutoLogin::Restored));
        assert!(mac.is_on("right"));

        // The preferences file was replaced: Orchard's other key is gone with it.
        std::fs::remove_file(mac.key("autoLoginUser")).unwrap();
        std::fs::remove_file(mac.key("DisableScreenLock")).unwrap();
        assert_eq!(mac.restore("right"), Some(AutoLogin::Restored));
        assert!(mac.is_on("right") && mac.key("DisableScreenLock").exists());
        assert_eq!(mac.restore("right"), Some(AutoLogin::Ready));
    }

    #[cfg(unix)]
    #[test]
    fn what_the_user_turned_off_stays_off() {
        let mac = Mac::new("off");
        // Only the key, as `defaults delete` leaves it.
        std::fs::remove_file(mac.key("autoLoginUser")).unwrap();
        assert_eq!(mac.restore("right"), Some(AutoLogin::Off));
        assert!(!mac.key("autoLoginUser").exists());

        mac.run(&script(false), "right");
        assert!(mac.run(&script(true), "right").contains("disabled"));
        assert!(!mac.kc().exists());
        assert_eq!(mac.restore("right"), Some(AutoLogin::Off));
        // Even when the preferences are replaced later.
        std::fs::remove_file(mac.key("DisableScreenLock")).unwrap();
        assert_eq!(mac.restore("right"), Some(AutoLogin::Off));
        assert!(!mac.kc().exists() && !mac.key("autoLoginUser").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_changed_password_is_written_only_when_macos_accepts_it() {
        let mut mac = Mac::new("changed");
        mac.password = "new";
        // `wsm autologin --password new` worked, and the saved password is still the old one.
        mac.run(&script(false), "new");
        assert_eq!(mac.restore("right"), Some(AutoLogin::PasswordRefused));
        assert!(mac.is_on("new"));
        // The new one was saved, and macOS has the old one.
        mac.run(&script(false), "right");
        assert_eq!(mac.restore("new"), Some(AutoLogin::Restored));
        assert!(mac.is_on("new"));
        // sudo that never asks proves nothing.
        mac.sudo_asks = false;
        assert_eq!(mac.restore("right"), Some(AutoLogin::PasswordRefused));
        assert!(mac.is_on("new"));
    }

    #[cfg(unix)]
    #[test]
    fn filevault_and_other_users_are_left_alone() {
        let mut mac = Mac::new("other");
        std::fs::remove_file(mac.kc()).unwrap();
        for status in ["FileVault is On.", "FileVault is Off, but will be enabled after the next restart.", ""] {
            mac.filevault = status;
            assert_eq!(mac.restore("right"), Some(AutoLogin::NotOurs), "{status}");
        }
        mac.filevault = "FileVault is Off.";
        mac.user = "someone";
        assert_eq!(mac.restore("right"), Some(AutoLogin::NotOurs));
        mac.user = "orchard";
        std::fs::write(mac.key("autoLoginUser"), "someone\n").unwrap();
        assert_eq!(mac.restore("right"), Some(AutoLogin::NotOurs));
        assert!(!mac.kc().exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_password_counts_only_when_sudo_asked_for_it() {
        let mut mac = Mac::new("accepted");
        let check = |mac: &Mac, pw| mac.run(&password_script(), pw).trim() == "ACCEPTED";
        assert!(check(&mac, "right") && !check(&mac, "wrong"));
        mac.sudo_asks = false;
        assert!(!check(&mac, "right"));
        mac.sudo_asks = true;
        mac.user = "someone";
        assert!(!check(&mac, "right"));
    }
}
