//! In-memory store for macOS Finder metadata ("litter").
//!
//! Finder writes AppleDouble sidecars (`._name`), `.DS_Store` and similar files on network
//! volumes and immediately reads them back. Keeping them in memory makes that round trip work
//! without polluting host drives (same approach as mxhm11cr/WSM).

use std::collections::{BTreeMap, HashMap};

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

/// Stored value: display name, entry, and its last-use stamp (for LRU eviction).
struct Slot {
    display: String,
    entry: LitterEntry,
    stamp: u64,
}

#[derive(Default)]
struct Inner {
    map: HashMap<String, Slot>,
    /// Keys by last-use stamp, oldest first.
    order: BTreeMap<u64, String>,
    next_stamp: u64,
    bytes: usize,
}

impl Inner {
    fn stamp(&mut self) -> u64 {
        self.next_stamp += 1;
        self.next_stamp
    }

    fn get(&mut self, key: &str) -> Option<LitterEntry> {
        let stamp = self.stamp();
        let slot = self.map.get_mut(key)?;
        self.order.remove(&slot.stamp);
        slot.stamp = stamp;
        self.order.insert(stamp, key.to_string());
        Some(slot.entry.clone())
    }

    fn remove(&mut self, key: &str) -> Option<(String, LitterEntry)> {
        let old = self.map.remove(key)?;
        self.order.remove(&old.stamp);
        self.bytes -= old.entry.bytes();
        Some((old.display, old.entry))
    }

    /// Insert or replace, evicting the least recently used entries until the store stays
    /// within [`MAX_ENTRIES`] and [`MAX_TOTAL_BYTES`]. Returns whether `key` existed.
    ///
    /// The store never refuses: macOS 13+ attaches provenance extended attributes (an
    /// AppleDouble `._` file) to nearly every file it copies, and an error for any of them
    /// makes Finder abort the copy. A forgotten old sidecar only loses that file's metadata.
    fn insert(&mut self, key: String, display: String, entry: LitterEntry) -> bool {
        let existed = self.remove(&key).is_some();
        if entry.bytes() > MAX_TOTAL_BYTES {
            return existed;
        }
        while self.map.len() >= MAX_ENTRIES || self.bytes + entry.bytes() > MAX_TOTAL_BYTES {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some(old) = self.map.remove(&oldest) {
                self.bytes -= old.entry.bytes();
            }
        }
        let stamp = self.stamp();
        self.bytes += entry.bytes();
        self.order.insert(stamp, key.clone());
        self.map.insert(
            key,
            Slot {
                display,
                entry,
                stamp,
            },
        );
        existed
    }

    /// Keys equal to `key` or below it.
    fn tree_keys(&self, key: &str) -> Vec<String> {
        let prefix = format!("{key}/");
        self.map
            .keys()
            .filter(|k| *k == key || k.starts_with(&prefix))
            .cloned()
            .collect()
    }
}

#[derive(Default)]
pub(super) struct LitterStore {
    map: Mutex<Inner>,
}

impl LitterStore {
    pub fn get(&self, key: &str) -> Option<LitterEntry> {
        self.map.lock().get(key)
    }

    /// Insert or replace (evicting least recently used entries when full); returns whether the
    /// key already existed.
    pub fn put(&self, key: String, display: String, entry: LitterEntry) -> bool {
        self.map.lock().insert(key, display, entry)
    }

    /// Remove `key` and everything below it.
    pub fn remove_tree(&self, key: &str) -> bool {
        let mut inner = self.map.lock();
        let had = inner.map.contains_key(key);
        for k in inner.tree_keys(key) {
            inner.remove(&k);
        }
        had
    }

    /// Move `from` and everything below it to `to`.
    pub fn rename_tree(&self, from: &str, to: &str) {
        let mut inner = self.map.lock();
        for k in inner.tree_keys(from) {
            if let Some((display, entry)) = inner.remove(&k) {
                inner.insert(format!("{to}{}", &k[from.len()..]), display, entry);
            }
        }
    }

    /// Copy `from` and everything below it to `to`.
    pub fn copy_tree(&self, from: &str, to: &str) {
        let mut inner = self.map.lock();
        let copied: Vec<(String, String, LitterEntry)> = inner
            .tree_keys(from)
            .into_iter()
            .filter_map(|k| {
                let slot = inner.map.get(&k)?;
                Some((
                    format!("{to}{}", &k[from.len()..]),
                    slot.display.clone(),
                    slot.entry.clone(),
                ))
            })
            .collect();
        for (k, display, entry) in copied {
            inner.insert(k, display, entry);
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
            .map(|(_, slot)| (slot.display.clone(), slot.entry.clone()))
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
    fn full_store_evicts_least_recently_used() {
        let s = LitterStore::default();
        let third = MAX_TOTAL_BYTES / 3;
        assert!(!s.put("a".into(), "a".into(), file(third)));
        assert!(!s.put("b".into(), "b".into(), file(third)));
        assert!(!s.put("c".into(), "c".into(), file(third)));
        assert!(s.get("a").is_some()); // `a` is now the most recently used
        // Over the byte budget: the oldest (`b`) goes, the new entry is kept.
        assert!(!s.put("d".into(), "d".into(), file(third)));
        assert!(s.get("b").is_none());
        for k in ["a", "c", "d"] {
            assert!(s.get(k).is_some(), "{k}");
        }
        // Replacing counts only the new size.
        assert!(s.put("d".into(), "d".into(), file(1)));
        let inner = s.map.lock();
        assert_eq!(inner.bytes, 2 * third + 1);
        assert_eq!(inner.order.len(), inner.map.len());
    }

    #[test]
    fn full_store_evicts_by_entry_count() {
        let s = LitterStore::default();
        for i in 0..MAX_ENTRIES + 5 {
            s.put(format!("k{i}"), String::new(), LitterEntry::Dir);
        }
        let inner = s.map.lock();
        assert_eq!(inner.map.len(), MAX_ENTRIES);
        assert!(!inner.map.contains_key("k0") && inner.map.contains_key("k20004"));
    }

    #[test]
    fn trees_keep_accounting() {
        let s = LitterStore::default();
        s.put("t".into(), "t".into(), LitterEntry::Dir);
        s.put("t/x".into(), "x".into(), file(10));
        s.copy_tree("t", "u");
        s.rename_tree("u", "v");
        assert!(s.get("v/x").is_some() && s.get("u/x").is_none());
        assert!(s.remove_tree("t"));
        assert!(s.get("t/x").is_none());
        let inner = s.map.lock();
        assert_eq!(inner.bytes, 10);
        assert_eq!(inner.order.len(), inner.map.len());
    }
}
