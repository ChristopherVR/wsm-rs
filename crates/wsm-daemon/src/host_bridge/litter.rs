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
/// Largest single entry. AppleDouble sidecars carry resource forks and extended attributes, which
/// can reach several MiB (old fonts, custom icons); larger PUTs are refused with 413 rather than
/// silently truncated.
pub(super) const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
/// Total bytes kept across all entries.
pub(super) const MAX_TOTAL_BYTES: usize = 256 * 1024 * 1024;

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

impl LitterEntry {
    fn bytes(&self) -> usize {
        match self {
            LitterEntry::File(b) => b.len(),
            LitterEntry::Dir => 0,
        }
    }
}

/// The store is full: the entry was not kept.
#[derive(Debug)]
pub(super) struct StoreFull;

#[derive(Default)]
struct Inner {
    map: HashMap<String, (String, LitterEntry)>,
    bytes: usize,
}

impl Inner {
    fn insert(&mut self, key: String, v: (String, LitterEntry)) {
        self.bytes += v.1.bytes();
        if let Some(old) = self.map.insert(key, v) {
            self.bytes -= old.1.bytes();
        }
    }

    fn remove(&mut self, key: &str) -> Option<(String, LitterEntry)> {
        let old = self.map.remove(key)?;
        self.bytes -= old.1.bytes();
        Some(old)
    }

    /// True if replacing `key` with `entry` stays within [`MAX_ENTRIES`] / [`MAX_TOTAL_BYTES`].
    fn fits(&self, key: &str, entry: &LitterEntry) -> bool {
        let old = self.map.get(key);
        let old_bytes = old.map_or(0, |(_, e)| e.bytes());
        (old.is_some() || self.map.len() < MAX_ENTRIES)
            && self.bytes - old_bytes + entry.bytes() <= MAX_TOTAL_BYTES
    }
}

#[derive(Default)]
pub(super) struct LitterStore {
    map: Mutex<Inner>,
}

impl LitterStore {
    pub fn get(&self, key: &str) -> Option<LitterEntry> {
        self.map.lock().map.get(key).map(|(_, e)| e.clone())
    }

    /// Insert or replace; returns whether the key already existed, or [`StoreFull`] (nothing
    /// stored) once the store would exceed [`MAX_ENTRIES`] or [`MAX_TOTAL_BYTES`].
    pub fn put(
        &self,
        key: String,
        display: String,
        entry: LitterEntry,
    ) -> Result<bool, StoreFull> {
        let mut inner = self.map.lock();
        let existed = inner.map.contains_key(&key);
        if !inner.fits(&key, &entry) {
            return Err(StoreFull);
        }
        inner.insert(key, (display, entry));
        Ok(existed)
    }

    /// Remove `key` and everything below it.
    pub fn remove_tree(&self, key: &str) -> bool {
        let prefix = format!("{key}/");
        let mut inner = self.map.lock();
        let had = inner.remove(key).is_some();
        let below: Vec<String> = inner
            .map
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in below {
            inner.remove(&k);
        }
        had
    }

    /// Move `from` and everything below it to `to`.
    pub fn rename_tree(&self, from: &str, to: &str) {
        let prefix = format!("{from}/");
        let mut inner = self.map.lock();
        let moved: Vec<String> = inner
            .map
            .keys()
            .filter(|k| *k == from || k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in moved {
            if let Some(v) = inner.remove(&k) {
                inner.insert(format!("{to}{}", &k[from.len()..]), v);
            }
        }
    }

    /// Copy `from` and everything below it to `to`.
    pub fn copy_tree(&self, from: &str, to: &str) {
        let prefix = format!("{from}/");
        let mut inner = self.map.lock();
        let copied: Vec<(String, (String, LitterEntry))> = inner
            .map
            .iter()
            .filter(|(k, _)| *k == from || k.starts_with(&prefix))
            .map(|(k, v)| (format!("{to}{}", &k[from.len()..]), v.clone()))
            .collect();
        for (k, v) in copied {
            if inner.fits(&k, &v.1) {
                inner.insert(k, v);
            }
        }
    }

    /// Direct children of `key`: (display name, entry).
    pub fn children(&self, key: &str) -> Vec<(String, LitterEntry)> {
        let prefix = format!("{key}/");
        self.map
            .lock()
            .map
            .iter()
            .filter(|(k, _)| k.starts_with(&prefix) && !k[prefix.len()..].contains('/'))
            .map(|(_, (name, e))| (name.clone(), e.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(n: usize) -> LitterEntry {
        LitterEntry::File(Bytes::from(vec![0u8; n]))
    }

    #[test]
    fn total_bytes_are_bounded_and_tracked() {
        let s = LitterStore::default();
        let big = MAX_TOTAL_BYTES / 2;
        assert!(!s.put("a".into(), "a".into(), file(big)).unwrap());
        assert!(!s.put("b".into(), "b".into(), file(big)).unwrap());
        assert!(s.put("c".into(), "c".into(), file(1)).is_err());
        assert!(s.get("c").is_none());
        // Replacing an entry only counts the difference.
        assert!(s.put("a".into(), "a".into(), file(big)).unwrap());
        s.copy_tree("a", "d"); // would exceed the budget: not copied
        assert!(s.get("d").is_none());
        s.rename_tree("a", "e");
        assert!(s.remove_tree("e"));
        assert!(!s.put("c".into(), "c".into(), file(1)).unwrap());
        assert_eq!(s.map.lock().bytes, big + 1);
    }
}
