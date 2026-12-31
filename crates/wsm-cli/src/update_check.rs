//! The "a newer Orchard is out" notice of `wsm status`. At most once a day it asks GitHub for
//! the latest release with a plain GET; the answer, or the failure, is cached in the data folder.
//! Nothing is downloaded or installed.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use wsm_core::WsmConfig;

const LATEST_RELEASE: &str = "https://api.github.com/repos/ChristopherVR/wsm-rs/releases/latest";
const RELEASE_PAGE: &str = "https://github.com/ChristopherVR/wsm-rs/releases/latest";
const DAY_SECS: u64 = 24 * 60 * 60;
/// Longest the request may take, and so the longest `wsm status` takes because of it.
const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    checked_at: u64,
    latest: Option<String>,
}

/// Created before `wsm status` does its work, so the request runs meanwhile. The notice is
/// printed when this is dropped, after the status on every way out.
pub(crate) struct ReleaseNotice(Option<(PathBuf, Instant, mpsc::Receiver<Option<String>>)>);

impl ReleaseNotice {
    pub(crate) fn start(config: &WsmConfig, json: bool) -> Self {
        if !wanted(
            config.updates.check,
            json,
            std::io::stdout().is_terminal(),
            |name| std::env::var_os(name).is_some_and(|v| !v.is_empty()),
        ) {
            return Self(None);
        }
        // Shared by all instances, so that they ask once a day together.
        let path = wsm_core::config::default_data_dir().join("cache").join("latest-release.json");
        let (tx, rx) = mpsc::channel();
        let cache = path.clone();
        // A thread of its own: a name lookup that hangs must not keep `wsm` from exiting.
        std::thread::spawn(move || {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let _ = tx.send(latest_release(&cache, now, fetch));
        });
        Self(Some((path, Instant::now(), rx)))
    }
}

impl Drop for ReleaseNotice {
    fn drop(&mut self) {
        let Some((path, started, rx)) = self.0.take() else { return };
        let latest = rx
            .recv_timeout(TIMEOUT.saturating_sub(started.elapsed()))
            .unwrap_or_else(|_| read(&path).and_then(|c| c.latest));
        let current = env!("CARGO_PKG_VERSION");
        let Some(latest) = latest.filter(|l| newer(l, current)) else { return };
        println!("{}", tr!("Orchard {} is available (this is {}).", latest, current));
        let command = std::env::current_exe().ok().and_then(|exe| {
            update_command(&exe, crate::selfinstall::default_install_dir().ok().as_deref())
        });
        match command {
            Some(command) => println!(
                "{}", tr!("  To update, run `wsm shutdown`, then `{}`, then `wsm update`.", command)),
            None => println!("{}", tr!("  Download it from {}", RELEASE_PAGE)),
        }
    }
}

/// Not for machine-readable output (`--json`, pipes and files), CI, or when turned off.
fn wanted(enabled: bool, json: bool, terminal: bool, env_set: impl Fn(&str) -> bool) -> bool {
    enabled && !json && terminal && !env_set("CI") && !env_set("WSM_NO_UPDATE_CHECK")
}

fn read(path: &Path) -> Option<Cache> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write(path: &Path, cache: &Cache) -> bool {
    serde_json::to_vec(cache)
        .is_ok_and(|json| wsm_core::config::write_file_atomically(path, &json).is_ok())
}

/// The latest release known, asking `fetch` when the cache is a day old.
fn latest_release(path: &Path, now: u64, fetch: impl FnOnce() -> Option<String>) -> Option<String> {
    let cache = read(path).unwrap_or_default();
    // A time in the future means that the clock was set back.
    if cache.checked_at <= now && now - cache.checked_at < DAY_SECS {
        return cache.latest;
    }
    // Stamped before asking, so a request that fails or is cut off counts for today too. Without
    // a cache nothing is asked, or every run would ask.
    let mut next = Cache { checked_at: now, latest: cache.latest };
    if write(path, &next)
        && let Some(latest) = fetch()
    {
        next.latest = Some(latest);
        write(path, &next);
    }
    next.latest
}

fn fetch() -> Option<String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    let body: serde_json::Value = runtime.block_on(async {
        reqwest::Client::builder()
            .user_agent(concat!("orchard-wsm/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            .build()
            .ok()?
            .get(LATEST_RELEASE)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()
    })?;
    release_version(body.get("tag_name")?.as_str()?)
}

/// `v1.2.3` as `1.2.3`.
fn release_version(tag: &str) -> Option<String> {
    let ([major, minor, patch], _) = parse(tag)?;
    Some(format!("{major}.{minor}.{patch}"))
}

/// The numbers of a version, and whether it is a release rather than a prerelease.
fn parse(version: &str) -> Option<([u64; 3], bool)> {
    let version = version.strip_prefix('v').unwrap_or(version);
    let version = version.split('+').next()?;
    let (numbers, release) = match version.split_once('-') {
        Some((numbers, _)) => (numbers, false),
        None => (version, true),
    };
    let mut parts = numbers.split('.').map(|p| p.parse().ok());
    let parsed = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some((parsed, release))
}

fn newer(latest: &str, current: &str) -> bool {
    matches!((parse(latest), parse(current)), (Some(l), Some(c)) if l > c)
}

/// The command that updates the `wsm` at `exe`, by where it is installed. winget and Chocolatey
/// are left to the release page: neither community repository offers Orchard yet.
fn update_command(exe: &Path, script_dir: Option<&Path>) -> Option<&'static str> {
    let dir = exe.parent()?;
    let names: Vec<_> = dir.iter().map(|c| c.to_string_lossy().to_lowercase()).collect();
    let has = |a: &str, b: &str| names.windows(2).any(|w| w[0] == a && w[1] == b);
    if has("apps", "orchard") {
        Some("scoop update orchard")
    } else if has("cellar", "orchard") {
        Some("brew upgrade orchard")
    } else if script_dir.is_some_and(|s| crate::selfinstall::same_dir(dir, s)) {
        Some(if cfg!(windows) {
            "irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex"
        } else {
            "curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash"
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(newer("v1.0.0", "0.9.9"));
        assert!(newer("0.2.0", "0.2.0-rc.1"));
        assert!(!newer("0.1.9", "0.1.9"));
        assert!(!newer("0.1.9", "0.1.10"));
        assert!(!newer("nightly", "0.1.0"));
        assert!(!newer("1.0", "0.1.0"));
        assert_eq!(release_version("v0.1.31").as_deref(), Some("0.1.31"));
        assert_eq!(release_version("latest"), None);
    }

    #[test]
    fn asks_once_a_day_also_after_a_failure() {
        let dir = std::env::temp_dir().join(format!("wsm-update-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("cache").join("latest-release.json");
        let asked = std::cell::Cell::new(0);
        let ask = |now, answer: Option<&str>| {
            latest_release(&path, now, || {
                asked.set(asked.get() + 1);
                answer.map(str::to_string)
            })
        };
        let start = 1_000_000;
        assert_eq!(ask(start, None), None);
        assert_eq!(ask(start + DAY_SECS - 1, Some("9.0.0")), None);
        assert_eq!(asked.get(), 1);
        assert_eq!(ask(start + DAY_SECS, Some("9.0.0")).as_deref(), Some("9.0.0"));
        assert_eq!(ask(start + DAY_SECS + 1, None).as_deref(), Some("9.0.0"));
        assert_eq!(asked.get(), 2);
        // A failure keeps the earlier answer, and a clock set back asks again.
        assert_eq!(ask(start + 2 * DAY_SECS, None).as_deref(), Some("9.0.0"));
        assert_eq!(ask(start, None).as_deref(), Some("9.0.0"));
        assert_eq!(asked.get(), 4);
        // Where the cache cannot be written, nothing is asked.
        let blocked = path.join("below-a-file.json");
        assert_eq!(latest_release(&blocked, start, || panic!("asked")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn can_be_turned_off_and_stays_out_of_scripts() {
        let none = |_: &str| false;
        assert!(wanted(true, false, true, none));
        assert!(!wanted(false, false, true, none));
        assert!(!wanted(true, true, true, none));
        assert!(!wanted(true, false, false, none));
        assert!(!wanted(true, false, true, |n| n == "CI"));
        assert!(!wanted(true, false, true, |n| n == "WSM_NO_UPDATE_CHECK"));
    }

    #[test]
    fn names_the_command_of_the_way_it_was_installed() {
        let at = |parts: &[&str]| parts.iter().collect::<PathBuf>().join("wsm");
        let script = PathBuf::from_iter(["home", "me", ".local", "bin"]);
        let command = |parts: &[&str]| update_command(&at(parts), Some(&script));
        assert_eq!(command(&["me", "scoop", "apps", "orchard", "current"]), Some("scoop update orchard"));
        assert_eq!(command(&["linuxbrew", "Cellar", "orchard", "0.1.31", "bin"]), Some("brew upgrade orchard"));
        assert!(command(&["home", "me", ".local", "bin"]).is_some_and(|c| c.contains("/scripts/install.")));
        assert_eq!(command(&["ProgramData", "chocolatey", "lib", "orchard", "tools"]), None);
        assert_eq!(command(&["src", "target", "release"]), None);
    }
}
