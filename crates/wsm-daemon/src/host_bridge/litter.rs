//! In-memory store for macOS Finder metadata ("litter").
//!
//! Finder writes AppleDouble sidecars (`._name`), `.DS_Store` and similar files on network
//! volumes and immediately reads them back. Keeping them in memory makes that round trip work
//! without polluting host drives (same approach as mxhm11cr/WSM).

use std::collections::HashMap;

use bytes::Bytes;
use parking_lot::Mutex;

/// Names Finder / Spotlight create that must never reach the host disk.
const LITTER_NAMES: [&str; 13] = [
    ".DS_Store",
    ".localized",
    ".metadata_never_index",
    ".Spotlight-V100",
    ".Trashes",
    ".fseventsd",
    ".TemporaryItems",
    ".VolumeIcon.icns",
    ".ql_disablethumbnails",
    ".ql_disablecache",
    ".hidden",
    "Backups.backupdb",
    "mach_kernel",
];

pub(super) const MAX_ENTRIES: usize = 20_000;
pub(super) const MAX_ENTRY_BYTES: usize = 1024 * 1024;

pub(super) fn is_litter_name(name: &str) -> bool {
    name.starts_with("._") || LITTER_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// True if any segment is litter: children of a litter directory (`.Trashes/x`) stay in memory.
pub(super) fn is_litter_path(segs: &[String]) -> bool {
    segs.iter().any(|s| is_litter_name(s))
}

/// Store key for a logical path (case-insensitive, like the volumes Finder expects).
pub(super) fn key(segs: &[String]) -> String {
    segs.join("/").to_lowercase()
}

#[derive(Clone)]
pub(super) enum LitterEntry {
    File(Bytes),
    Dir,
}

#[derive(Default)]
pub(super) struct LitterStore {
    map: Mutex<HashMap<String, (String, LitterEntry)>>,
}

impl LitterStore {
    pub fn get(&self, key: &str) -> Option<LitterEntry> {
        self.map.lock().get(key).map(|(_, e)| e.clone())
    }

    /// Insert or replace; returns whether the key already existed. New keys are dropped silently
    /// once the store is full (Finder treats the missing sidecar as "no metadata").
    pub fn put(&self, key: String, display: String, entry: LitterEntry) -> bool {
        let mut map = self.map.lock();
        let existed = map.contains_key(&key);
        if existed || map.len() < MAX_ENTRIES {
            map.insert(key, (display, entry));
        }
        existed
    }

    /// Remove `key` and everything below it.
    pub fn remove_tree(&self, key: &str) -> bool {
        let prefix = format!("{key}/");
        let mut map = self.map.lock();
        let had = map.remove(key).is_some();
        map.retain(|k, _| !k.starts_with(&prefix));
        had
    }

    /// Move `from` and everything below it to `to`.
    pub fn rename_tree(&self, from: &str, to: &str) {
        let prefix = format!("{from}/");
        let mut map = self.map.lock();
        let moved: Vec<String> = map
            .keys()
            .filter(|k| *k == from || k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in moved {
            if let Some(v) = map.remove(&k) {
                map.insert(format!("{to}{}", &k[from.len()..]), v);
            }
        }
    }

    /// Copy `from` and everything below it to `to`.
    pub fn copy_tree(&self, from: &str, to: &str) {
        let prefix = format!("{from}/");
        let mut map = self.map.lock();
        let copied: Vec<(String, (String, LitterEntry))> = map
            .iter()
            .filter(|(k, _)| *k == from || k.starts_with(&prefix))
            .map(|(k, v)| (format!("{to}{}", &k[from.len()..]), v.clone()))
            .collect();
        for (k, v) in copied {
            if map.len() < MAX_ENTRIES || map.contains_key(&k) {
                map.insert(k, v);
            }
        }
    }

    /// Direct children of `key`: (display name, entry).
    pub fn children(&self, key: &str) -> Vec<(String, LitterEntry)> {
        let prefix = format!("{key}/");
        self.map
            .lock()
            .iter()
            .filter(|(k, _)| k.starts_with(&prefix) && !k[prefix.len()..].contains('/'))
            .map(|(_, (name, e))| (name.clone(), e.clone()))
            .collect()
    }
}
