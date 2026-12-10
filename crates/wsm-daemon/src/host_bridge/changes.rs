//! Host-side change notifications for the WebDAV share.
//!
//! macOS's WebDAV client caches file attributes and contents for about 60 seconds and does not
//! honor HTTP cache headers for them, so a file edited in a Windows or Linux editor would look
//! unchanged inside macOS for up to a minute. The bridge therefore remembers the host folders
//! macOS has recently read through the share (the "interest" set) and counts changes in them.
//! wsmd subscribes to that counter and asks orchard-agent to drop the WebDAV caches when it moves.
//!
//! Requests only post the accessed path to a dedicated `wsm-host-changes` thread (never blocking
//! the Tokio runtime); that thread stats and canonicalizes it, adds and removes OS watches, and
//! expires idle interest. The notify callback reads an immutable snapshot of the interest set.
//!
//! How folders are watched differs per host, because of what an OS watch handle pins:
//! - Windows: a `ReadDirectoryChangesW` handle open on a folder makes NTFS refuse to rename or
//!   move any of its ancestors (Explorer, git, a WebDAV MOVE all fail with "access denied").
//!   So no handle is ever opened on an ordinary folder: each local *volume root* (`C:\`) that
//!   holds an interesting folder gets one recursive watch, and events are filtered against the
//!   interest set. A volume root can never be renamed, so nothing is blocked. The only thing
//!   that handle pins is the volume itself (a USB stick cannot be ejected while watched), which
//!   is why interest expires after [`IDLE`] and the root watch is dropped with it.
//!   Network volumes (UNC paths and mapped drives, which canonicalize to UNC) are not watched:
//!   a recursive watch over SMB is expensive for the file server and unreliable, so macOS
//!   relies on its cache expiry there.
//! - Linux (inotify): watches never block renames, and a recursive watch on `/` would add one
//!   inotify watch per directory on the system, so each interesting folder gets its own
//!   non-recursive watch, capped at [`MAX_INTEREST`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::RwLock;
use tokio::sync::watch;

/// Folders of interest kept at most; the least recently used are dropped first.
const MAX_INTEREST: usize = 512;
/// A folder macOS has not touched for this long stops being of interest.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// How often idle interest is expired (and, on Windows, root watches are re-armed).
const PRUNE_INTERVAL: Duration = Duration::from_secs(30);
/// 8.3 short-name expansions cached by the event callback (cleared when full).
const SHORT_NAME_CACHE: usize = 256;

/// One folder macOS has recently read.
struct Interest {
    /// Canonical path as an event-matching key (see [`key_of`]).
    key: String,
    /// What is watched on its behalf: its volume root (Windows) or itself (Linux).
    target: PathBuf,
    last_used: Instant,
}

/// Immutable snapshot of the interest set, read by the notify callback without locking the
/// worker's state.
#[derive(Default)]
struct Filter {
    /// Keys of folders of interest.
    keys: HashSet<String>,
    /// Every proper ancestor of every key (decides whether an 8.3 name is worth expanding).
    ancestors: HashSet<String>,
}

impl Filter {
    fn build<'a>(keys: impl Iterator<Item = &'a String>) -> Self {
        let mut f = Filter::default();
        for k in keys {
            let mut cur = k.as_str();
            while let Some(parent) = parent_key(cur) {
                if !f.ancestors.insert(parent.to_string()) {
                    break;
                }
                cur = parent;
            }
            f.keys.insert(k.clone());
        }
        f
    }

    /// True if a change at key `k` affects a folder of interest (`k` is one, or lies directly in
    /// one).
    fn hit(&self, k: &str) -> bool {
        self.keys.contains(k) || parent_key(k).is_some_and(|p| self.keys.contains(p))
    }
}

/// Matching key of a path: separators trimmed, lowercased on Windows (case-insensitive NTFS).
fn key_of(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = s.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

const SEP: char = if cfg!(windows) { '\\' } else { '/' };

/// Parent of a key (`None` at the top).
fn parent_key(k: &str) -> Option<&str> {
    k.rsplit_once(SEP).map(|(p, _)| p)
}

/// Rewrite 8.3 short components (`CHRIST~1`) of event key `k` to their long names. Only does
/// work when the folder above the short component leads to a folder of interest, and caches
/// each expansion, so unrelated drive traffic costs nothing but a string scan. Windows only.
fn expand_short_names(
    filter: &Filter,
    k: &str,
    cache: &mut HashMap<String, String>,
) -> Option<String> {
    let mut cur = k.to_string();
    for _ in 0..4 {
        // The first component containing `~` (components are separated by SEP).
        let mut start = 0;
        let mut found = None;
        for (i, comp) in cur.split(SEP).enumerate() {
            if i > 0 && comp.contains('~') {
                found = Some((start, start + comp.len()));
                break;
            }
            start += comp.len() + 1;
        }
        let Some((s, e)) = found else {
            return Some(cur);
        };
        let above = cur[..s].trim_end_matches(SEP);
        if !filter.ancestors.contains(above) && !filter.keys.contains(above) {
            return None;
        }
        let short = &cur[..e];
        let long = match cache.get(short) {
            Some(l) => l.clone(),
            None => {
                let l = key_of(&std::fs::canonicalize(short).ok()?);
                if cache.len() >= SHORT_NAME_CACHE {
                    cache.clear();
                }
                cache.insert(short.to_string(), l.clone());
                l
            }
        };
        cur = format!("{long}{}", &cur[e..]);
    }
    None
}

/// What to watch for interest in canonical folder `dir`, and how. `None`: do not watch.
fn watch_target(dir: &Path) -> Option<(PathBuf, RecursiveMode)> {
    if cfg!(windows) {
        use std::path::{Component, Prefix};
        let mut comps = dir.components();
        let Some(Component::Prefix(prefix)) = comps.next() else {
            return None;
        };
        // Local volumes only (see the module docs for network volumes).
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
            return None;
        }
        let root: PathBuf = [Component::Prefix(prefix), Component::RootDir].iter().collect();
        Some((root, RecursiveMode::Recursive))
    } else {
        Some((dir.to_path_buf(), RecursiveMode::NonRecursive))
    }
}

/// The watch operations the worker needs (a trait so tests can inject failures).
trait WatchOps: Send {
    fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()>;
    fn unwatch(&mut self, path: &Path) -> notify::Result<()>;
}

impl WatchOps for RecommendedWatcher {
    fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        Watcher::watch(self, path, mode)
    }
    fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
        Watcher::unwatch(self, path)
    }
}

enum Cmd {
    /// macOS accessed `path` inside the bridge root at `root`.
    Access { path: PathBuf, root: PathBuf },
    /// Reply with the current watch targets once every earlier command is processed.
    #[cfg(test)]
    Sync(mpsc::Sender<Vec<PathBuf>>),
}

/// State owned by the worker thread.
struct Worker {
    ops: Box<dyn WatchOps>,
    /// Keyed by the folder path as the bridge built it.
    by_path: HashMap<PathBuf, Interest>,
    /// Watch targets with the number of interests using them.
    targets: HashMap<PathBuf, usize>,
    filter: Arc<RwLock<Arc<Filter>>>,
    generation: watch::Sender<u64>,
}

impl Worker {
    fn new(
        ops: Box<dyn WatchOps>,
        filter: Arc<RwLock<Arc<Filter>>>,
        generation: watch::Sender<u64>,
    ) -> Self {
        Self {
            ops,
            by_path: HashMap::new(),
            targets: HashMap::new(),
            filter,
            generation,
        }
    }

    fn publish(&self) {
        let f = Filter::build(self.by_path.values().map(|i| &i.key));
        *self.filter.write() = Arc::new(f);
    }

    /// Forget `dir`; returns its target if no interest uses it anymore.
    fn remove(&mut self, dir: &Path) -> Option<PathBuf> {
        let old = self.by_path.remove(dir)?;
        let n = self.targets.get_mut(&old.target)?;
        *n -= 1;
        if *n == 0 {
            self.targets.remove(&old.target);
            return Some(old.target);
        }
        None
    }

    /// Drop idle interest (and, if `room_for_one`, the oldest until one more fits). Returns
    /// targets that no interest uses anymore.
    fn expire(&mut self, now: Instant, room_for_one: bool) -> Vec<PathBuf> {
        let cap = if room_for_one {
            MAX_INTEREST - 1
        } else {
            MAX_INTEREST
        };
        let excess = self.by_path.len().saturating_sub(cap);
        let mut stale: Vec<(Instant, PathBuf)> = self
            .by_path
            .iter()
            .filter(|(_, i)| now.duration_since(i.last_used) >= IDLE)
            .map(|(p, i)| (i.last_used, p.clone()))
            .collect();
        if stale.len() < excess {
            stale = self
                .by_path
                .iter()
                .map(|(p, i)| (i.last_used, p.clone()))
                .collect();
            stale.sort_unstable_by_key(|(t, _)| *t);
            stale.truncate(excess);
        }
        stale
            .into_iter()
            .filter_map(|(_, p)| self.remove(&p))
            .collect()
    }

    fn access(&mut self, path: &Path, root: &Path, now: Instant) {
        if let Some(i) = self.by_path.get_mut(path) {
            i.last_used = now;
            return;
        }
        let dir = if path.is_dir() {
            path
        } else {
            match path.parent() {
                Some(parent) if parent.starts_with(root) => parent,
                _ => return,
            }
        };
        if let Some(i) = self.by_path.get_mut(dir) {
            i.last_used = now;
            return;
        }
        let Ok(canon) = std::fs::canonicalize(dir) else {
            return;
        };
        let Some((target, mode)) = watch_target(&canon) else {
            return;
        };
        let mut unwatch = self.expire(now, true);
        // A target expired just now and needed again is still watched: keep it.
        let still_watched = unwatch
            .iter()
            .position(|t| *t == target)
            .map(|i| unwatch.swap_remove(i));
        let need_watch = still_watched.is_none() && !self.targets.contains_key(&target);
        for old in &unwatch {
            let _ = self.ops.unwatch(old);
        }
        if need_watch && let Err(e) = self.ops.watch(&target, mode) {
            tracing::debug!(error = %e, "cannot watch {}", target.display());
            self.publish();
            return;
        }
        *self.targets.entry(target.clone()).or_default() += 1;
        self.by_path.insert(
            dir.to_path_buf(),
            Interest {
                key: key_of(&canon),
                target,
                last_used: now,
            },
        );
        self.publish();
    }

    fn prune(&mut self, now: Instant) {
        let unwatch = self.expire(now, false);
        for t in &unwatch {
            let _ = self.ops.unwatch(t);
        }
        if !unwatch.is_empty() {
            self.publish();
        }
        if cfg!(windows) {
            // notify drops a Windows watch for good when its buffer overflows (or on any other
            // ReadDirectoryChangesW error). Re-arm the few volume-root watches; one that was gone
            // may have missed changes, so treat it as an overflow.
            let mut lost = false;
            let targets: Vec<PathBuf> = self.targets.keys().cloned().collect();
            for t in targets {
                if self.ops.unwatch(&t).is_err() {
                    lost = true;
                }
                if self.ops.watch(&t, RecursiveMode::Recursive).is_err() {
                    let dirs: Vec<PathBuf> = self
                        .by_path
                        .iter()
                        .filter(|(_, i)| i.target == t)
                        .map(|(p, _)| p.clone())
                        .collect();
                    for d in dirs {
                        self.remove(&d);
                    }
                    self.publish();
                }
            }
            if lost {
                self.generation.send_modify(|g| *g = g.wrapping_add(1));
            }
        }
    }

    fn run(mut self, rx: mpsc::Receiver<Cmd>) {
        let mut last_prune = Instant::now();
        loop {
            match rx.recv_timeout(PRUNE_INTERVAL) {
                Ok(Cmd::Access { path, root }) => self.access(&path, &root, Instant::now()),
                #[cfg(test)]
                Ok(Cmd::Sync(reply)) => {
                    let _ = reply.send(self.targets.keys().cloned().collect());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if last_prune.elapsed() >= PRUNE_INTERVAL {
                self.prune(Instant::now());
                last_prune = Instant::now();
            }
        }
    }
}

pub(crate) struct HostChanges {
    /// `None` when no OS watcher is available.
    tx: Option<mpsc::Sender<Cmd>>,
    generation: watch::Sender<u64>,
}

impl HostChanges {
    pub(crate) fn new() -> Self {
        let (generation, _) = watch::channel(0u64);
        let filter: Arc<RwLock<Arc<Filter>>> = Arc::default();
        let watcher = notify::recommended_watcher(event_handler(filter.clone(), generation.clone()));
        let watcher = match watcher {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!(error = %e, "host change watcher unavailable; macOS may see host edits up to a minute late");
                return Self {
                    tx: None,
                    generation,
                };
            }
        };
        let worker = Worker::new(Box::new(watcher), filter, generation.clone());
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("wsm-host-changes".into())
            .spawn(move || worker.run(rx));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "host change thread unavailable");
            return Self {
                tx: None,
                generation,
            };
        }
        Self {
            tx: Some(tx),
            generation,
        }
    }

    /// Changes counter: bumps whenever a watched host folder changes.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    /// Note that macOS accessed `path` (a folder, or a file whose folder counts) inside the
    /// bridge root at `root`. Never blocks: the work happens on the change thread.
    pub(crate) fn note_access(&self, path: &Path, root: &Path) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Access {
                path: path.to_path_buf(),
                root: root.to_path_buf(),
            });
        }
    }

    /// Wait until every earlier [`HostChanges::note_access`] is processed; returns the watch
    /// targets.
    #[cfg(test)]
    fn sync(&self) -> Vec<PathBuf> {
        let (reply, rx) = mpsc::channel();
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Sync(reply));
        }
        rx.recv_timeout(Duration::from_secs(10)).unwrap_or_default()
    }
}

/// notify callback: bump `generation` for changes in folders of interest. Runs on notify's
/// thread for every change on a watched volume, so it only reads the current [`Filter`]
/// snapshot (one uncontended read lock) and does no I/O except a cached 8.3 name expansion for
/// paths that lead to a folder of interest.
fn event_handler(
    filter: Arc<RwLock<Arc<Filter>>>,
    generation: watch::Sender<u64>,
) -> impl FnMut(notify::Result<notify::Event>) + Send + 'static {
    let mut short_names: HashMap<String, String> = HashMap::new();
    move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        let bump = || generation.send_modify(|g| *g = g.wrapping_add(1));
        if ev.need_rescan() {
            // Events were dropped (queue overflow): anything may have changed.
            bump();
            return;
        }
        if !matches!(
            ev.kind,
            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
        ) {
            return;
        }
        let f = filter.read().clone();
        if f.keys.is_empty() {
            return;
        }
        let hit = ev.paths.iter().any(|p| {
            let k = key_of(p);
            f.hit(&k)
                || (cfg!(windows)
                    && k.contains('~')
                    && expand_short_names(&f, &k, &mut short_names).is_some_and(|l| f.hit(&l)))
        });
        if hit {
            bump();
        }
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
        changes.note_access(&dir, &dir);
        changes.note_access(&dir, &dir); // idempotent
        changes.sync();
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
        std::fs::write(watched.join("f.txt"), "f").unwrap();
        let changes = HostChanges::new();
        let mut rx = changes.subscribe();
        // A file access registers its folder.
        changes.note_access(&watched.join("f.txt"), &dir);
        changes.sync();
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
        changes.note_access(&deep, &dir);
        changes.note_access(&dir.join("a"), &dir);
        let targets = changes.sync();
        let renamed = std::fs::rename(dir.join("a"), dir.join("a2"));
        let removed = std::fs::remove_dir_all(dir.join("a2"));
        let _ = std::fs::remove_dir_all(&dir);
        renamed.expect("renaming an ancestor of a watched folder");
        removed.expect("deleting a watched folder tree");
        assert!(!targets.is_empty());
        if cfg!(windows) {
            // Only volume roots are ever watched.
            for t in targets {
                assert!(t.parent().is_none(), "{} is not a volume root", t.display());
            }
        }
    }

    /// Fake watcher: fails the first `fail` watch calls, records watched paths.
    struct Fake {
        fail: usize,
        watched: Arc<parking_lot::Mutex<Vec<PathBuf>>>,
    }

    impl WatchOps for Fake {
        fn watch(&mut self, path: &Path, _: RecursiveMode) -> notify::Result<()> {
            if self.fail > 0 {
                self.fail -= 1;
                return Err(notify::Error::generic("fake failure"));
            }
            self.watched.lock().push(path.to_path_buf());
            Ok(())
        }
        fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
            let mut w = self.watched.lock();
            let before = w.len();
            w.retain(|p| p != path);
            if w.len() == before {
                return Err(notify::Error::watch_not_found());
            }
            Ok(())
        }
    }

    fn fake_worker(fail: usize) -> (Worker, Arc<parking_lot::Mutex<Vec<PathBuf>>>) {
        let watched = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let (generation, _) = watch::channel(0u64);
        let ops = Fake {
            fail,
            watched: watched.clone(),
        };
        (
            Worker::new(Box::new(ops), Arc::default(), generation),
            watched,
        )
    }

    /// A failed watch leaves no interest behind, so the next access retries the watch instead
    /// of attaching to a target that is not watched.
    #[test]
    fn failed_watch_is_not_recorded() {
        let dir = temp_dir("fail");
        let (sub1, sub2) = (dir.join("one"), dir.join("two"));
        std::fs::create_dir_all(&sub1).unwrap();
        std::fs::create_dir_all(&sub2).unwrap();
        let (mut w, watched) = fake_worker(1);
        let now = Instant::now();
        w.access(&sub1, &dir, now);
        assert!(w.by_path.is_empty() && w.targets.is_empty());
        assert!(w.filter.read().keys.is_empty());
        w.access(&sub2, &dir, now);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(w.by_path.len(), 1);
        assert_eq!(
            watched.lock().len(),
            1,
            "the second access must watch its target"
        );
        assert!(w.by_path.contains_key(&sub2));
        assert_eq!(w.filter.read().keys.len(), 1);
    }

    #[test]
    fn interest_is_bounded_and_expires() {
        let dir = temp_dir("bound");
        let (mut w, watched) = fake_worker(0);
        let t0 = Instant::now();
        let n = if cfg!(windows) { 40 } else { MAX_INTEREST + 10 };
        for i in 0..n {
            let d = dir.join(format!("d{i}"));
            std::fs::create_dir_all(&d).unwrap();
            w.access(&d, &dir, t0 + Duration::from_millis(i as u64));
        }
        if cfg!(windows) {
            // All share one volume-root watch.
            assert_eq!(watched.lock().len(), 1);
        } else {
            assert_eq!(w.by_path.len(), MAX_INTEREST);
            assert!(!w.by_path.contains_key(&dir.join("d0")));
            assert_eq!(watched.lock().len(), MAX_INTEREST);
        }
        w.prune(t0 + IDLE + Duration::from_secs(60));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(w.by_path.is_empty() && w.targets.is_empty());
        assert!(watched.lock().is_empty());
        assert!(w.filter.read().keys.is_empty());
    }

    #[test]
    fn filter_matches_folder_and_direct_children() {
        let k = |s: &str| s.replace('/', &SEP.to_string());
        let f = Filter::build([k("/a/b")].iter());
        assert!(f.hit(&k("/a/b")));
        assert!(f.hit(&k("/a/b/file")));
        assert!(!f.hit(&k("/a/b/c/file")));
        assert!(!f.hit(&k("/a/bc")));
        assert!(f.ancestors.contains(&k("/a")) && f.ancestors.contains(""));
    }

    #[test]
    fn short_names_expand_only_toward_interest() {
        let dir = temp_dir("short");
        let canon = std::fs::canonicalize(&dir).unwrap();
        let f = Filter::build([key_of(&canon.join("inner"))].iter());
        let mut cache = HashMap::new();
        // Nothing to expand.
        let plain = key_of(&canon.join("inner").join("x"));
        assert_eq!(expand_short_names(&f, &plain, &mut cache), Some(plain.clone()));
        // A `~` component under a folder that leads nowhere near the interest: no I/O.
        let unrelated = format!("{}{SEP}zz{SEP}ab~1{SEP}x", key_of(&canon));
        assert_eq!(expand_short_names(&f, &unrelated, &mut cache), None);
        assert!(cache.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn network_volumes_are_not_watched() {
        assert!(watch_target(Path::new(r"\\?\UNC\server\share\dir")).is_none());
        assert!(watch_target(Path::new(r"\\server\share\dir")).is_none());
        let (root, _) = watch_target(Path::new(r"\\?\C:\Users\x")).unwrap();
        assert_eq!(root, PathBuf::from(r"\\?\C:\"));
    }

    #[tokio::test]
    async fn rescan_events_bump_the_counter() {
        let (generation, mut rx) = watch::channel(0u64);
        let mut handler = event_handler(Arc::default(), generation);
        handler(Ok(notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)));
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();
        // An ordinary event with no interest does not.
        handler(Ok(notify::Event::new(EventKind::Create(notify::event::CreateKind::File))
            .add_path(PathBuf::from("/x/y"))));
        assert!(!rx.has_changed().unwrap());
    }
}
