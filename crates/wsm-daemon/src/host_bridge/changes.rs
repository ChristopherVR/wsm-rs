//! Host-side change notifications for the WebDAV share.
//!
//! macOS's WebDAV client caches file attributes and contents for about 60 seconds and does not
//! honor HTTP cache headers for them, so a file edited in a Windows or Linux editor would look
//! unchanged inside macOS for up to a minute. The bridge therefore watches (non-recursively) the
//! host folders macOS has recently read through the share, and counts changes in them. wsmd
//! subscribes to that counter and asks orchard-agent to drop the WebDAV caches when it moves.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use tokio::sync::watch;

/// Folders watched at most; the least recently added are dropped first.
const MAX_WATCHED: usize = 512;

pub(crate) struct HostChanges {
    watcher: Mutex<Option<RecommendedWatcher>>,
    watched: Mutex<(VecDeque<PathBuf>, HashSet<PathBuf>)>,
    generation: watch::Sender<u64>,
}

impl HostChanges {
    pub(crate) fn new() -> Self {
        let (generation, _) = watch::channel(0u64);
        let tx = generation.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res
                && matches!(
                    ev.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                )
            {
                tx.send_modify(|g| *g = g.wrapping_add(1));
            }
        });
        if let Err(e) = &watcher {
            tracing::warn!(error = %e, "host change watcher unavailable; macOS may see host edits up to a minute late");
        }
        Self {
            watcher: Mutex::new(watcher.ok()),
            watched: Mutex::new((VecDeque::new(), HashSet::new())),
            generation,
        }
    }

    /// Changes counter: bumps whenever a watched host folder changes.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    /// Watch `dir` (a folder macOS just listed or read a file from) if not watched yet.
    pub(crate) fn watch_dir(&self, dir: &Path) {
        {
            let w = self.watched.lock();
            if w.1.contains(dir) {
                return;
            }
        }
        let mut guard = self.watcher.lock();
        let Some(watcher) = guard.as_mut() else {
            return;
        };
        if watcher.watch(dir, RecursiveMode::NonRecursive).is_err() {
            return;
        }
        let mut w = self.watched.lock();
        w.0.push_back(dir.to_path_buf());
        w.1.insert(dir.to_path_buf());
        while w.0.len() > MAX_WATCHED {
            if let Some(old) = w.0.pop_front() {
                w.1.remove(&old);
                let _ = watcher.unwatch(&old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn edits_in_a_watched_folder_bump_the_counter() {
        let dir = std::env::temp_dir().join(format!("wsm-host-changes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one").unwrap();
        let changes = HostChanges::new();
        let mut rx = changes.subscribe();
        changes.watch_dir(&dir);
        changes.watch_dir(&dir); // idempotent
        std::fs::write(dir.join("a.txt"), "two").unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(10), rx.changed()).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(got.is_ok(), "no change notification within 10s");
        assert!(*rx.borrow() >= 1);
    }
}
