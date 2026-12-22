//! macOS settings the host keeps in step with itself: the guest profile (scroll direction,
//! no screensaver or display sleep, no Setup Assistant screens after updates) and the host's
//! time zone.
//!
//! Both run through `orchard-agent`'s `exec` command as `zsh` scripts, so they work with every
//! protocol 2 agent. Values reach the scripts only through the exec environment, never by
//! interpolation into the script text.
//!
//! The scroll-direction step, the screensaver keys, the Setup Assistant `DidSee*` key list and
//! the time zone sequence are adapted from WSM (https://github.com/mxhm11cr/WSM), Copyright 2026
//! mxhm11cr and WSM contributors, Apache-2.0 (`wsm-trim.sh`, `wsm-offline-setup.sh`, PR #25 and
//! PR #229); modified for Orchard.

use std::time::Duration;

use anyhow::{Result, bail};

use crate::agent::AgentClient;

/// Longest time zone name accepted (IANA names are far shorter).
const MAX_ZONE_LEN: usize = 64;

/// Whether `zone` is a safe IANA time zone name: ASCII letters, digits, `/`, `_`, `+` and `-`,
/// not starting with `/` or `-`, no empty or `.`/`..` path segments, at most 64 bytes.
/// The guest script checks the same rule again and also that macOS knows the zone.
pub fn is_valid_zone_name(zone: &str) -> bool {
    if zone.is_empty() || zone.len() > MAX_ZONE_LEN {
        return false;
    }
    if zone.starts_with('/') || zone.starts_with('-') || zone.ends_with('/') {
        return false;
    }
    if !zone
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'+' | b'-'))
    {
        return false;
    }
    zone.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// Turn what the host reports into the IANA name macOS should use, or `None` if it is not a
/// usable zone name. Linux hosts can report the `posix/` or `right/` variants of a zone
/// (`/etc/localtime -> .../zoneinfo/posix/Europe/Berlin`); macOS wants the plain name.
pub fn normalize_zone_name(raw: &str) -> Option<String> {
    let mut z = raw.trim();
    for prefix in ["posix/", "right/"] {
        if let Some(rest) = z.strip_prefix(prefix) {
            z = rest;
        }
    }
    // Names that only exist as files on the host, not as zones.
    if matches!(z, "localtime" | "posixrules" | "Factory") {
        return None;
    }
    is_valid_zone_name(z).then(|| z.to_string())
}

/// The host's IANA time zone name. On Windows `iana-time-zone` asks WinRT
/// (`Windows.Globalization.Calendar`), which maps the Windows zone (and the user's region) to
/// its IANA name; on Linux it follows `/etc/localtime` or `$TZ`.
pub fn host_time_zone() -> Option<String> {
    iana_time_zone::get_timezone()
        .ok()
        .and_then(|z| normalize_zone_name(&z))
}

/// Result of [`apply_time_zone`] as reported by the guest script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimeZoneOutcome {
    /// macOS now uses the zone.
    Set,
    /// macOS already used the zone.
    Unchanged,
    /// The zone was applied before and the user changed it in macOS since: left alone.
    KeptUserChoice,
    /// `sudo` needs a password; run `wsm trim --password` (or allow passwordless sudo).
    NeedsAdmin,
    /// macOS does not know this zone name.
    UnknownZone,
}

/// Interpret the guest time zone script's output (its last line).
pub fn parse_time_zone_outcome(stdout: &str) -> Option<TimeZoneOutcome> {
    let last = stdout.lines().rev().find(|l| !l.trim().is_empty())?.trim();
    let word = last.split_whitespace().next()?;
    Some(match word {
        "SET" => TimeZoneOutcome::Set,
        "UNCHANGED" => TimeZoneOutcome::Unchanged,
        "KEPT" => TimeZoneOutcome::KeptUserChoice,
        "NEEDS_ADMIN" => TimeZoneOutcome::NeedsAdmin,
        "UNKNOWN" => TimeZoneOutcome::UnknownZone,
        _ => return None,
    })
}

/// `sudo` helper shared by the guest scripts: with `$ORCHARD_SUDO_PW` (from
/// `wsm trim --password`) the password goes to `sudo -S` on stdin, otherwise `sudo -n` only
/// works when sudo needs no password.
const SUDO_HELPER: &str = r#"S() { if [[ -n "${ORCHARD_SUDO_PW:-}" ]]; then printf '%s\n' "$ORCHARD_SUDO_PW" | sudo -S -p '' "$@"; else sudo -n "$@"; fi; }"#;

/// Set the macOS time zone to `$ORCHARD_TZ` once per host zone. The applied zone is kept in
/// `~/Library/Application Support/Orchard/timezone`, so a zone the user picks in macOS stays
/// until the host's zone changes (`$ORCHARD_TZ_FORCE=1` applies it anyway).
/// `systemsetup` refuses some valid names (`Etc/UTC`, `Asia/Saigon`), hence the symlink
/// fallback with the notification macOS sends when the zone changes.
const TIME_ZONE_SCRIPT_BODY: &str = r#"
z="$ORCHARD_TZ"
m="$HOME/Library/Application Support/Orchard/timezone"
if [[ -z "$z" || ${#z} -gt 64 || "$z" == *..* || ! "$z" =~ '^[A-Za-z0-9][A-Za-z0-9/_+-]*$' ]]; then
  echo "INVALID"; exit 2
fi
[[ -f "/usr/share/zoneinfo/$z" ]] || { echo "UNKNOWN $z"; exit 0; }
save() { mkdir -p "${m:h}" && print -r -- "$z" >"$m"; }
cur=$(readlink /etc/localtime 2>/dev/null)
if [[ "$cur" == */zoneinfo/"$z" ]]; then save; echo "UNCHANGED $z"; exit 0; fi
if [[ "${ORCHARD_TZ_FORCE:-0}" != 1 && -f "$m" && "$(<"$m")" == "$z" ]]; then echo "KEPT $z"; exit 0; fi
S true >/dev/null 2>&1 || { echo "NEEDS_ADMIN $z"; exit 0; }
S defaults write /Library/Preferences/com.apple.timezone.auto Active -bool false >/dev/null 2>&1
S systemsetup -settimezone "$z" >/dev/null 2>&1
case "$(readlink /etc/localtime 2>/dev/null)" in
  */zoneinfo/"$z") ;;
  *) S ln -sfh "/var/db/timezone/zoneinfo/$z" /etc/localtime >/dev/null 2>&1 && notifyutil -p com.apple.system.timezone >/dev/null 2>&1 ;;
esac
case "$(readlink /etc/localtime 2>/dev/null)" in
  */zoneinfo/"$z") save; echo "SET $z" ;;
  *) echo "FAILED $z"; exit 1 ;;
esac
"#;

/// Every `DidSee*` key Setup Assistant checks on macOS 14 to 26 (taken from the Setup
/// Assistant binaries by WSM), so the per-user screens it shows after an update or on a first
/// login are already marked as seen.
pub const SETUP_ASSISTANT_DID_SEE_KEYS: &str = "DidSeeAccessibility DidSeeActivationLock DidSeeAgeRange \
DidSeeAnalytics DidSeeAppStore DidSeeAppearance DidSeeAppearanceSetup DidSeeApplePaySetup \
DidSeeAppleIDSetup DidSeeAutoUpdatePrompt DidSeeAvatarSetup DidSeeCloudSetup DidSeeCrashReporter \
DidSeeDiagnostics DidSeeDiskEncryption DidSeeFileVault DidSeeIntelligence DidSeeLockdownMode \
DidSeePrivacy DidSeeSafety DidSeeScreenTime DidSeeSiriSetup DidSeeSyncSetup DidSeeSyncSetup2 \
DidSeeTermsOfAddress DidSeeTouchIDSetup DidSeeTrueTone DidSeeWallpaper \
DidSeeiCloudLoginForStorageServices";

/// The guest profile. `$ORCHARD_NATURAL_SCROLL` is `1` for macOS natural scrolling, `0` to
/// scroll like Windows and Linux. Prints one `PROFILE ...` summary line.
fn profile_script_body() -> String {
    format!(
        r#"
sup="$HOME/Library/Application Support/Orchard"
mkdir -p "$sup"
admin=0
S true >/dev/null 2>&1 && admin=1

# Scroll direction. Applied when the configured value changes, so a choice made later in
# System Settings stays. activateSettings applies it now instead of at the next login.
want=traditional; v=false
if [[ "${{ORCHARD_NATURAL_SCROLL:-0}}" == 1 ]]; then want=natural; v=true; fi
mk="$sup/scroll-direction"
if [[ ! -f "$mk" || "$(<"$mk")" != "$want" ]]; then
  defaults write -g com.apple.swipescrolldirection -bool $v
  act=/System/Library/PrivateFrameworks/SystemAdministration.framework/Resources/activateSettings
  [[ -x "$act" ]] && "$act" -u >/dev/null 2>&1
  print -r -- "$want" >"$mk"
fi

# No screensaver, no password after it, no display sleep: with no real input reaching macOS
# these blank or lock every seamless window after a while.
defaults -currentHost write com.apple.screensaver idleTime -int 0
defaults write com.apple.screensaver idleTime -int 0
defaults -currentHost write com.apple.screensaver askForPassword -int 0
defaults write com.apple.screensaver askForPassword -int 0
if (( admin )); then
  ds=$(pmset -g 2>/dev/null | awk '$1 == "displaysleep" {{ print $2; exit }}')
  [[ "$ds" == 0 ]] || S pmset -a displaysleep 0 >/dev/null 2>&1
  # Hibernation off: OpenCore's patch makes kern.hv_vmm_present read the hibernation count,
  # which must stay 0 for Apple Account sign-in (see opencore::hide_vmm_patches).
  hm=$(pmset -g 2>/dev/null | awk '$1 == "hibernatemode" {{ print $2; exit }}')
  [[ "$hm" == 0 ]] || S pmset -a hibernatemode 0 >/dev/null 2>&1
  S defaults write /Library/Preferences/com.apple.loginwindow DisableScreenLock -bool true >/dev/null 2>&1
fi

# Do not reopen the last session's apps at login: macOS holds back orchard-agent until they have
# all responded, or for 60 s. Orchard opens the app you ask for. macOS 26 reads only this global
# setting (not com.apple.loginwindow TALLogoutSavesState). A value already set in macOS stays.
defaults read -g ApplePersistence >/dev/null 2>&1 || defaults write -g ApplePersistence -bool false

# Setup Assistant: mark its screens as seen, once per macOS build, so the screens it shows
# after an update do not appear over app windows.
SA_V=$(sw_vers -productVersion 2>/dev/null)
SA_B=$(sw_vers -buildVersion 2>/dev/null)
sa="$sup/setup-assistant-build"
if [[ -n "$SA_V" && -n "$SA_B" && ( ! -f "$sa" || "$(<"$sa")" != "$SA_B" ) ]]; then
  for k in {SETUP_ASSISTANT_DID_SEE_KEYS}; do
    defaults write com.apple.SetupAssistant $k -bool true
  done
  for k in LastSeenCloudProductVersion LastSeenSyncProductVersion LastSeenDiagnosticsProductVersion \
           LastSeenSiriProductVersion DidSeeNewFeaturesProductVersion; do
    defaults write com.apple.SetupAssistant $k -string "$SA_V"
  done
  defaults write com.apple.SetupAssistant LastSeenBuddyBuildVersion -string "$SA_B"
  defaults write com.apple.SetupAssistant GestureMovieSeen none
  defaults write com.apple.SetupAssistant MiniBuddyLaunchReason -int 0
  defaults write com.apple.SetupAssistant MiniBuddyLaunchedPostMigration -bool true
  defaults write com.apple.SetupAssistant MiniBuddyShouldLaunchToResumeSetup -bool false
  defaults write com.apple.SetupAssistant SkipFirstLoginOptimization -bool true
  defaults delete com.apple.loginwindow MiniBuddyLaunch >/dev/null 2>&1
  if (( admin )); then
    g=/Library/Preferences/com.apple.SetupAssistant
    S defaults write $g DidSeeCloudSetup -bool true >/dev/null 2>&1
    S defaults write $g MiniBuddyLaunchReason -int 0 >/dev/null 2>&1
    S defaults write $g MiniBuddyShouldLaunchToResumeSetup -bool false >/dev/null 2>&1
    S defaults write $g LastPreLoginTasksPerformedVersion -string "$SA_V" >/dev/null 2>&1
    S defaults write $g LastPreLoginTasksPerformedBuild -string "$SA_B" >/dev/null 2>&1
    S chmod 644 $g.plist >/dev/null 2>&1
  fi
  print -r -- "$SA_B" >"$sa"
fi

echo "PROFILE scroll=$want admin=$admin"
"#
    )
}

/// The full guest profile script (`zsh`).
pub fn guest_profile_script() -> String {
    format!("{SUDO_HELPER}\n{}", profile_script_body())
}

/// The full guest time zone script (`zsh`).
pub fn guest_time_zone_script() -> String {
    format!("{SUDO_HELPER}\n{TIME_ZONE_SCRIPT_BODY}")
}

/// Apply the guest profile through the agent. Returns the script's summary line.
pub fn apply_guest_profile(
    agent: &AgentClient,
    natural_scrolling: bool,
    sudo_password: Option<&str>,
) -> Result<String> {
    let mut env: Vec<(&str, &str)> =
        vec![("ORCHARD_NATURAL_SCROLL", if natural_scrolling { "1" } else { "0" })];
    if let Some(pw) = sudo_password {
        env.push(("ORCHARD_SUDO_PW", pw));
    }
    let r = agent.exec_shell_env(&guest_profile_script(), &env, Duration::from_secs(120))?;
    if r.timed_out {
        bail!("applying macOS settings timed out");
    }
    if r.exit_code != 0 {
        bail!("applying macOS settings failed (exit {}): {}", r.exit_code, r.stderr.trim());
    }
    Ok(r.stdout.lines().last().unwrap_or("").trim().to_string())
}

/// Give macOS the time zone `zone` (an IANA name) through the agent.
pub fn apply_time_zone(
    agent: &AgentClient,
    zone: &str,
    sudo_password: Option<&str>,
    force: bool,
) -> Result<TimeZoneOutcome> {
    if !is_valid_zone_name(zone) {
        bail!("not a valid time zone name: {zone:?}");
    }
    let mut env: Vec<(&str, &str)> = vec![("ORCHARD_TZ", zone)];
    if force {
        env.push(("ORCHARD_TZ_FORCE", "1"));
    }
    if let Some(pw) = sudo_password {
        env.push(("ORCHARD_SUDO_PW", pw));
    }
    let r = agent.exec_shell_env(&guest_time_zone_script(), &env, Duration::from_secs(60))?;
    if r.timed_out {
        bail!("setting the macOS time zone timed out");
    }
    match parse_time_zone_outcome(&r.stdout) {
        Some(o) if r.exit_code == 0 => Ok(o),
        _ => bail!(
            "could not set the macOS time zone to {zone} (exit {}): {}{}",
            r.exit_code,
            r.stdout.trim(),
            r.stderr.trim()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_iana_names() {
        for z in [
            "Europe/Berlin",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+12",
            "Etc/GMT-14",
            "UTC",
            "America/Port-au-Prince",
            "Africa/Johannesburg",
        ] {
            assert!(is_valid_zone_name(z), "{z}");
        }
    }

    #[test]
    fn rejects_unsafe_names() {
        for z in [
            "",
            "../../etc",
            "Europe/../../etc/passwd",
            "$(reboot)",
            "a b",
            "/etc/localtime",
            "-rf",
            "Europe/",
            "Europe//Berlin",
            "Europe/./Berlin",
            "Europe/Berlin;id",
            "Europe/Berlin\n",
            "Zone`id`",
            &"A".repeat(65),
        ] {
            assert!(!is_valid_zone_name(z), "{z:?}");
        }
    }

    #[test]
    fn normalizes_host_zone_names() {
        assert_eq!(normalize_zone_name(" Europe/Berlin\n").as_deref(), Some("Europe/Berlin"));
        assert_eq!(normalize_zone_name("posix/Asia/Tokyo").as_deref(), Some("Asia/Tokyo"));
        assert_eq!(normalize_zone_name("right/UTC").as_deref(), Some("UTC"));
        assert_eq!(normalize_zone_name("localtime"), None);
        assert_eq!(normalize_zone_name("posixrules"), None);
        assert_eq!(normalize_zone_name("$(reboot)"), None);
    }

    #[test]
    fn host_zone_is_valid_when_known() {
        // Whatever the machine running the tests reports must pass the same check.
        if let Some(z) = host_time_zone() {
            assert!(is_valid_zone_name(&z), "{z}");
        }
    }

    #[test]
    fn parses_script_outcomes() {
        assert_eq!(parse_time_zone_outcome("SET Europe/Berlin\n"), Some(TimeZoneOutcome::Set));
        assert_eq!(
            parse_time_zone_outcome("noise\nUNCHANGED UTC\n\n"),
            Some(TimeZoneOutcome::Unchanged)
        );
        assert_eq!(parse_time_zone_outcome("KEPT UTC"), Some(TimeZoneOutcome::KeptUserChoice));
        assert_eq!(parse_time_zone_outcome("NEEDS_ADMIN UTC"), Some(TimeZoneOutcome::NeedsAdmin));
        assert_eq!(parse_time_zone_outcome("UNKNOWN Mars/Base"), Some(TimeZoneOutcome::UnknownZone));
        assert_eq!(parse_time_zone_outcome("FAILED UTC"), None);
        assert_eq!(parse_time_zone_outcome(""), None);
    }

    #[test]
    fn scripts_take_values_from_the_environment_only() {
        let tz = guest_time_zone_script();
        assert!(tz.contains(r#"z="$ORCHARD_TZ""#));
        assert!(tz.contains("sudo -n"));
        let profile = guest_profile_script();
        assert!(profile.contains("com.apple.swipescrolldirection"));
        assert!(profile.contains("DidSeeiCloudLoginForStorageServices"));
        assert!(profile.contains("idleTime -int 0"));
        // format! escaping left no doubled braces behind.
        assert!(!profile.contains("{{") && !profile.contains("}}"));
        assert!(profile.contains("${ORCHARD_NATURAL_SCROLL:-0}"));
    }
}
