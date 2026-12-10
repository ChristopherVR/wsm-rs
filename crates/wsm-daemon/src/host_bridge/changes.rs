//! Host-side change notifications for the WebDAV share.
//!
//! macOS's WebDAV client caches file attributes and contents for about 60 seconds and does not
//! honor HTTP cache headers for them, so a file edited in a Windows or Linux editor would look
//! unchanged inside macOS for up to a minute. The bridge therefore remembers the host folders
//! macOS has recently read through the share (the "interest" set) and counts changes in them.
//! wsmd subscribes to that counter and asks orchard-agent to drop the WebDAV caches when it moves.
//!
//! How folders are watched differs per host, because of what an OS watch handle pins:
//! - Windows: a `ReadDirectoryChangesW` handle open on a folder makes NTFS refuse to rename or
//!   move any of its ancestors (Explorer, git, a WebDAV MOVE all fail with "access denied").
//!   So no handle is ever opened on an ordinary folder: each *volume root* (`C:\`, `\\server\share\`)
//!   that holds an interesting folder gets one recursive watch, and events are filtered against
//!   the interest set. A volume root can never be renamed, so nothing is blocked. The only thing
//!   that handle pins is the volume itself (a USB stick cannot be ejected while watched), which
//!   is why interest expires after [`IDLE`] and the root watch is dropped with it.
//! - Linux (inotify): watches never block renames, and a recursive watch on `/` would add one
//!   inotify watch per directory on the system, so each interesting folder gets its own
//!   non-recursive watch, capped at [`MAX_INTEREST`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use tokio::sync::watch;

/// Folders of interest kept at most; the least recently used are dropped first.
const MAX_INTEREST: usize = 512;
/// A folder macOS has not touched for this long stops being of interest.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// How often the bridge calls [`HostChanges::prune`] (expires idle interest without traffic).
pub(crate) const PRUNE_INTERVAL: Duration = Duration::from_secs(30);

/// One folder macOS has recently read.
struct Interest {
    /// Canonical path as an event-matching key (lowercased on Windows).
    key: String,
    /// What is watched on its behalf: its volume root (Windows) or itself (Linux).
    target: PathBuf,
    last_used: Instant,
}

#[derive(Default)]
struct State {
    /// Keyed by the path as the bridge built it (cheap lookup on every request).
    by_path: HashMap<PathBuf, Interest>,
    /// Canonical keys of `by_path` with their reference counts (read by the event callback).
    keys: HashMap<String, usize>,
    /// Watch targets with the number of interests using them.
    targets: HashMap<PathBuf, usize>,
}

impl State {
    /// True if a change at `p` affects a folder of interest (`p` is one, or lies directly in one).
    fn is_interesting(&self, p: &Path) -> bool {
        self.keys.contains_key(&key_of(p))
            || p.parent().is_some_and(|d| self.keys.contains_key(&key_of(d)))
    }

    fn remove(&mut self, path: &Path) -> Option<PathBuf> {
        let old = self.by_path.remove(path)?;
        if let Some(n) = self.keys.get_mut(&old.key) {
            *n -= 1;
            if *n == 0 {
                self.keys.remove(&old.key);
            }
        }
        let n = self.targets.get_mut(&old.target)?;
        *n -= 1;
        if *n == 0 {
            self.targets.remove(&old.target);
            return Some(old.target);
        }
        None
    }

    /// Drop idle interest (and, if `room_for_one`, the oldest until one more fits). Returns
    /// targets that no interest uses anymore (to unwatch).
    fn expire(&mut self, now: Instant, room_for_one: bool) -> Vec<PathBuf> {
        let mut stale: Vec<(Instant, PathBuf)> = self
            .by_path
            .iter()
            .map(|(p, i)| (i.last_used, p.clone()))
            .collect();
        stale.sort_unstable_by_key(|(t, _)| *t);
        let cap = if room_for_one { MAX_INTEREST - 1 } else { MAX_INTEREST };
        let excess = self.by_path.len().saturating_sub(cap);
        let mut unwatch = Vec::new();
        for (i, (t, p)) in stale.into_iter().enumerate() {
            if i >= excess && now.duration_since(t) < IDLE {
                break;
            }
            unwatch.extend(self.remove(&p));
        }
        unwatch
    }
}

fn key_of(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = s.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// What to watch for interest in canonical folder `dir`, and how.
fn watch_target(dir: &Path) -> (PathBuf, RecursiveMode) {
    if cfg!(windows) {
        // Prefix + root directory: `\\?\C:\` or `\\?\UNC\server\share\`.
        let root: PathBuf = dir
            .components()
            .take_while(|c| {
                matches!(
                    c,
                    std::path::Component::Prefix(_) | std::path::Component::RootDir
                )
            })
            .collect();
        (root, RecursiveMode::Recursive)
    } else {
        (dir.to_path_buf(), RecursiveMode::NonRecursive)
    }
}

pub(crate) struct HostChanges {
    watcher: Mutex<Option<RecommendedWatcher>>,
    state: Arc<Mutex<State>>,
    generation: watch::Sender<u64>,
}

impl HostChanges {
    pub(crate) fn new() -> Self {
        let (generation, _) = watch::channel(0u64);
        let tx = generation.clone();
        let state = Arc::new(Mutex::new(State::default()));
        let filter = state.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(ev) = res else { return };
            if !matches!(
                ev.kind,
                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
            ) {
                return;
            }
            // A change matters if it happened in (or to) a folder macOS has been reading.
            let mut hit = {
                let st = filter.lock();
                if st.keys.is_empty() {
                    return;
                }
                ev.paths.iter().any(|p| st.is_interesting(p))
            };
            if !hit && cfg!(windows) {
                // ReadDirectoryChangesW reports paths as the writer spelled them, which may use
                // 8.3 short names (`C:\Users\CHRIST~1\...`). Expand the folder to its long name.
                let long: Vec<PathBuf> = ev
                    .paths
                    .iter()
                    .filter(|p| p.to_string_lossy().contains('~'))
                    .filter_map(|p| {
                        let dir = std::fs::canonicalize(p.parent()?).ok()?;
                        Some(p.file_name().map_or_else(|| dir.clone(), |n| dir.join(n)))
                    })
                    .collect();
                if !long.is_empty() {
                    let st = filter.lock();
                    hit = long.iter().any(|p| st.is_interesting(p));
                }
            }
            if hit {
                tx.send_modify(|g| *g = g.wrapping_add(1));
            }
        });
        if let Err(e) = &watcher {
            tracing::warn!(error = %e, "host change watcher unavailable; macOS may see host edits up to a minute late");
        }
        Self {
            watcher: Mutex::new(watcher.ok()),
            state,
            generation,
        }
    }

    /// Changes counter: bumps whenever a watched host folder changes.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    /// Note interest in `dir` (a folder macOS just listed or read a file from). Blocking
    /// (canonicalizes `dir` the first time it is seen).
    pub(crate) fn watch_dir(&self, dir: &Path) {
        let now = Instant::now();
        if let Some(i) = self.state.lock().by_path.get_mut(dir) {
            i.last_used = now;
            return;
        }
        if self.watcher.lock().is_none() {
            return;
        }
        let Ok(canon) = std::fs::canonicalize(dir) else {
            return;
        };
        let (target, mode) = watch_target(&canon);
        if target.as_os_str().is_empty() {
            return;
        }
        // Lock order: watcher, then state. The watcher lock is held from deciding what to
        // (un)watch until it is done, so a concurrent prune cannot unwatch a target that was just
        // reused. The state lock is never held across watcher calls: notify delivers events
        // (which take the state lock) on the thread those calls wait for.
        let mut guard = self.watcher.lock();
        let (unwatch, need_watch) = {
            let mut st = self.state.lock();
            if st.by_path.contains_key(dir) {
                return;
            }
            let mut unwatch = st.expire(now, true);
            // A target expired just now and needed again is still watched: keep it.
            let still_watched = unwatch.iter().position(|t| *t == target).map(|i| unwatch.swap_remove(i));
            let need_watch = still_watched.is_none() && !st.targets.contains_key(&target);
            *st.keys.entry(key_of(&canon)).or_default() += 1;
            *st.targets.entry(target.clone()).or_default() += 1;
            st.by_path.insert(
                dir.to_path_buf(),
                Interest {
                    key: key_of(&canon),
                    target: target.clone(),
                    last_used: now,
                },
            );
            (unwatch, need_watch)
        };
        let Some(watcher) = guard.as_mut() else {
            return;
        };
        for old in &unwatch {
            let _ = watcher.unwatch(old);
        }
        if need_watch && let Err(e) = watcher.watch(&target, mode) {
            tracing::debug!(error = %e, "cannot watch {}", target.display());
            drop(guard);
            self.state.lock().remove(dir);
        }
    }

    /// Expire idle interest and release watches nobody needs anymore.
    pub(crate) fn prune(&self) {
        let mut guard = self.watcher.lock();
        let unwatch = self.state.lock().expire(Instant::now(), false);
        if let Some(w) = guard.as_mut() {
            for t in &unwatch {
                let _ = w.unwatch(t);
            }
        }
    }

    #[cfg(test)]
    fn watch_targets(&self) -> Vec<PathBuf> {
        self.state.lock().targets.keys().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wsm-host-changes-{tag}-{}",
            wsm_integration::random_token_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn edits_in_a_watched_folder_bump_the_counter() {
        let dir = temp_dir("edit");
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        let changes = HostChanges::new();
        let mut rx = changes.subscribe();
        changes.watch_dir(&dir);
        changes.watch_dir(&dir); // idempotent
        std::fs::write(dir.join("a.txt"), "two").unwrap();
        let got = tokio::time::timeout(Duration::from_secs(10), rx.changed()).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(got.is_ok(), "no change notification within 10s");
        assert!(*rx.borrow() >= 1);
    }

    #[tokio::test]
    async fn edits_elsewhere_do_not_bump_the_counter() {
        let dir = temp_dir("quiet");
        let (watched, other) = (dir.join("watched"), dir.join("other"));
        std::fs::create_dir_all(&watched).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let changes = HostChanges::new();
        let mut rx = changes.subscribe();
        changes.watch_dir(&watched);
        std::fs::write(other.join("x.txt"), "x").unwrap();
        let quiet = tokio::time::timeout(Duration::from_millis(700), rx.changed()).await;
        std::fs::write(watched.join("y.txt"), "y").unwrap();
        let got = tokio::time::timeout(Duration::from_secs(10), rx.changed()).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(quiet.is_err(), "an edit outside the interest set bumped the counter");
        assert!(got.is_ok(), "no change notification within 10s");
    }

    /// The bug this design fixes: on Windows a per-folder watch handle made NTFS refuse to
    /// rename the folder's ancestors.
    #[test]
    fn watched_folders_ancestors_can_be_renamed() {
        let dir = temp_dir("rename");
        let deep = dir.join("a").join("b").join("c");
        std::fs::create_dir_all(&deep).unwrap();
        let changes = HostChanges::new();
        changes.watch_dir(&deep);
        changes.watch_dir(&dir.join("a"));
        let renamed = std::fs::rename(dir.join("a"), dir.join("a2"));
        let removed = std::fs::remove_dir_all(dir.join("a2"));
        let _ = std::fs::remove_dir_all(&dir);
        renamed.expect("renaming an ancestor of a watched folder");
        removed.expect("deleting a watched folder tree");
        if cfg!(windows) {
            // Only volume roots are ever watched.
            for t in changes.watch_targets() {
                assert!(t.parent().is_none(), "{} is not a volume root", t.display());
            }
        }
    }

    #[test]
    fn interest_is_bounded_and_expires() {
        let mut st = State::default();
        let t0 = Instant::now();
        for i in 0..MAX_INTEREST + 10 {
            let p = PathBuf::from(format!("/d{i}"));
            st.expire(t0, true);
            *st.keys.entry(key_of(&p)).or_default() += 1;
            *st.targets.entry(p.clone()).or_default() += 1;
            st.by_path.insert(
                p.clone(),
                Interest {
                    key: key_of(&p),
                    target: p,
                    last_used: t0 + Duration::from_millis(i as u64),
                },
            );
        }
        assert_eq!(st.by_path.len(), MAX_INTEREST);
        assert!(!st.by_path.contains_key(Path::new("/d0")));
        let gone = st.expire(t0 + IDLE + Duration::from_secs(60), false);
        assert_eq!(gone.len(), MAX_INTEREST);
        assert!(st.by_path.is_empty() && st.keys.is_empty() && st.targets.is_empty());
    }
}
