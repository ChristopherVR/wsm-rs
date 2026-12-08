use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use wsm_proto::{ClipboardMessage, ClipboardPayload};

use crate::path_bridge::PathTranslator;

/// Loop-free bidirectional clipboard bridge between Windows/Linux host and macOS guest.
pub struct ClipboardBridge {
    last_hash: Mutex<[u8; 32]>,
    generation: Mutex<u64>,
    path_translator: PathTranslator,
}

impl ClipboardBridge {
    pub fn new(path_translator: PathTranslator) -> Self {
        Self {
            last_hash: Mutex::new([0u8; 32]),
            generation: Mutex::new(0),
            path_translator,
        }
    }

    pub fn fingerprint(items: &[ClipboardPayload]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        for item in items {
            match item {
                ClipboardPayload::PlainText(s) => {
                    hasher.update(b"txt:");
                    hasher.update(s.as_bytes());
                }
                ClipboardPayload::Html(s) => {
                    hasher.update(b"html:");
                    hasher.update(s.as_bytes());
                }
                ClipboardPayload::Rtf(b) => {
                    hasher.update(b"rtf:");
                    hasher.update(b);
                }
                ClipboardPayload::PngImage(b) => {
                    hasher.update(b"png:");
                    hasher.update(b);
                }
                ClipboardPayload::FilePaths(paths) => {
                    hasher.update(b"files:");
                    for p in paths {
                        hasher.update(p.as_bytes());
                        hasher.update(b"\0");
                    }
                }
            }
        }
        hasher.finalize().into()
    }

    /// Build an outbound host -> guest clipboard update if content actually changed.
    /// Automatically translates host file paths into macOS `/Volumes/Host/...` paths.
    pub fn prepare_host_to_guest(&self, items: Vec<ClipboardPayload>) -> Option<ClipboardMessage> {
        let translated: Vec<ClipboardPayload> = items
            .into_iter()
            .map(|item| match item {
                ClipboardPayload::FilePaths(paths) => ClipboardPayload::FilePaths(
                    paths
                        .into_iter()
                        .map(|p| self.path_translator.host_to_guest(&p))
                        .collect(),
                ),
                other => other,
            })
            .collect();

        let hash = Self::fingerprint(&translated);
        let mut last = self.last_hash.lock();
        if *last == hash {
            return None;
        }
        *last = hash;
        let mut generation = self.generation.lock();
        *generation += 1;

        Some(ClipboardMessage::Update {
            generation: *generation,
            content_hash: hash,
            items: translated,
        })
    }

    /// Accept an inbound guest -> host clipboard update, returning translated payloads
    /// if it is not a duplicate echo.
    pub fn accept_guest_to_host(&self, msg: ClipboardMessage) -> Option<Vec<ClipboardPayload>> {
        match msg {
            ClipboardMessage::Update {
                content_hash,
                items,
                ..
            } => {
                let mut last = self.last_hash.lock();
                if *last == content_hash {
                    return None;
                }
                *last = content_hash;
                let translated = items
                    .into_iter()
                    .map(|item| match item {
                        ClipboardPayload::FilePaths(paths) => ClipboardPayload::FilePaths(
                            paths
                                .into_iter()
                                .map(|p| {
                                    self.path_translator
                                        .guest_to_host(&p)
                                        .to_string_lossy()
                                        .into_owned()
                                })
                                .collect(),
                        ),
                        other => other,
                    })
                    .collect();
                Some(translated)
            }
            ClipboardMessage::RequestSync => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_core::HostOs;

    #[test]
    fn prevents_clipboard_echo_loops_and_rewrites_paths() {
        let bridge = ClipboardBridge::new(PathTranslator::new(HostOs::Windows, vec![]));
        let msg = bridge
            .prepare_host_to_guest(vec![ClipboardPayload::FilePaths(vec![
                r"C:\Users\Chris\notes.txt".into(),
            ])])
            .expect("first update should emit");

        if let ClipboardMessage::Update { ref items, .. } = msg {
            assert_eq!(
                items[0],
                ClipboardPayload::FilePaths(vec!["/Volumes/Host/C/Users/Chris/notes.txt".into()])
            );
        }

        // Echoing back the exact same message must be suppressed
        assert!(bridge.accept_guest_to_host(msg).is_none());
    }
}
