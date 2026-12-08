use std::path::{Path, PathBuf};

use wsm_core::{HostOs, SharedFolderConfig};

/// Bidirectional host (Windows / Linux) <-> macOS guest path translator (similar to `wslpath`).
#[derive(Debug, Clone)]
pub struct PathTranslator {
    host_os: HostOs,
    shares: Vec<SharedFolderConfig>,
}

impl PathTranslator {
    pub fn new(host_os: HostOs, shares: Vec<SharedFolderConfig>) -> Self {
        Self { host_os, shares }
    }

    /// Translate a host path (Windows `C:\Users\...` or Linux `/home/...`) to a macOS guest path.
    pub fn host_to_guest(&self, host_path: &str) -> String {
        let stripped = host_path
            .strip_prefix(r"\\?\")
            .or_else(|| host_path.strip_prefix("//?/"))
            .unwrap_or(host_path);
        let normalized_input = stripped.replace('\\', "/");

        // 1. Check explicit configured shared folders first.
        for share in &self.shares {
            let share_host = share.host_path.to_string_lossy().replace('\\', "/");
            let share_host = share_host.trim_end_matches('/');
            if normalized_input
                .to_ascii_lowercase()
                .starts_with(&share_host.to_ascii_lowercase())
            {
                let suffix = &normalized_input[share_host.len()..];
                let mount = share.guest_mount.trim_end_matches('/');
                return format!("{mount}{suffix}");
            }
        }

        // 2. Fallback drive / root mapping
        match self.host_os {
            HostOs::Windows => {
                // e.g. C:/Users/Chris/file.txt -> /Volumes/Host/C/Users/Chris/file.txt
                let bytes = normalized_input.as_bytes();
                if bytes.len() >= 2 && bytes[1] == b':' {
                    let drive = (bytes[0] as char).to_ascii_uppercase();
                    let rest = normalized_input[2..].trim_start_matches('/');
                    if rest.is_empty() {
                        format!("/Volumes/Host/{drive}")
                    } else {
                        format!("/Volumes/Host/{drive}/{rest}")
                    }
                } else {
                    format!("/Volumes/Host/{}", normalized_input.trim_start_matches('/'))
                }
            }
            _ => {
                // Linux: /home/chris/doc.txt -> /Volumes/Host/root/home/chris/doc.txt
                format!(
                    "/Volumes/Host/root/{}",
                    normalized_input.trim_start_matches('/')
                )
            }
        }
    }

    /// Translate a macOS guest path (`/Volumes/Host/...`) back to a native Windows or Linux host path.
    pub fn guest_to_host(&self, guest_path: &str) -> PathBuf {
        // 1. Check explicit shares
        for share in &self.shares {
            let mount = share.guest_mount.trim_end_matches('/');
            if guest_path == mount {
                return share.host_path.clone();
            }
            if let Some(rest) = guest_path.strip_prefix(&format!("{mount}/")) {
                return join_normalized(&share.host_path, rest, self.host_os);
            }
        }

        // 2. Fallback drive / root mapping
        if let Some(rest) = guest_path.strip_prefix("/Volumes/Host/") {
            match self.host_os {
                HostOs::Windows => {
                    let mut parts = rest.splitn(2, '/');
                    if let Some(drive) = parts.next() {
                        if drive.len() == 1 {
                            let tail = parts.next().unwrap_or("");
                            let win_tail = tail.replace('/', "\\");
                            return PathBuf::from(format!(
                                "{}:\\{}",
                                drive.to_ascii_uppercase(),
                                win_tail
                            ));
                        }
                    }
                }
                _ => {
                    if let Some(linux_rest) = rest.strip_prefix("root/") {
                        return PathBuf::from(format!("/{linux_rest}"));
                    }
                }
            }
        }

        PathBuf::from(guest_path)
    }
}

fn join_normalized(base: &Path, rel: &str, host_os: HostOs) -> PathBuf {
    let mut out = base.to_path_buf();
    for seg in rel.split('/') {
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    if host_os == HostOs::Windows {
        PathBuf::from(out.to_string_lossy().replace('/', "\\"))
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_windows_paths_roundtrip() {
        let tr = PathTranslator::new(HostOs::Windows, vec![]);
        let guest = tr.host_to_guest(r"D:\Development\wsm-rs\Cargo.toml");
        assert_eq!(guest, "/Volumes/Host/D/Development/wsm-rs/Cargo.toml");
        let host = tr.guest_to_host(&guest);
        assert_eq!(host.to_string_lossy(), r"D:\Development\wsm-rs\Cargo.toml");
    }

    #[test]
    fn translates_linux_paths_roundtrip() {
        let tr = PathTranslator::new(HostOs::Linux, vec![]);
        let guest = tr.host_to_guest("/home/alice/projects/app");
        assert_eq!(guest, "/Volumes/Host/root/home/alice/projects/app");
        let host = tr.guest_to_host(&guest);
        assert_eq!(host.to_string_lossy(), "/home/alice/projects/app");
    }
}
