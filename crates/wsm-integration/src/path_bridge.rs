//! Single source of truth for how host files appear inside the macOS guest.
//!
//! The host bridge WebDAV share is mounted in the guest at [`GUEST_HOST_MOUNT`] (`/Volumes/Host`).
//! Its top level holds one virtual root per entry returned by [`bridge_roots`]:
//! - Windows host: every existing drive letter (`C:\` -> `/Volumes/Host/C`).
//! - Linux host: the filesystem root (`/` -> `/Volumes/Host/root`).
//! - Every `[[shared_folders]]` entry, named after the last component of its `guest_mount`
//!   (`/Volumes/Host/Home` -> `/Volumes/Host/Home`).
//!
//! [`PathTranslator`] (`wsm path`) uses exactly the same naming rules, so a translated path always
//! points at the file the bridge serves.

use std::path::{Path, PathBuf};

use wsm_core::{HostOs, SharedFolderConfig};

/// Where the host bridge share is mounted inside macOS.
pub const GUEST_HOST_MOUNT: &str = "/Volumes/Host";

/// Root name used for the Linux (and other Unix) host filesystem root `/`.
pub const UNIX_ROOT_NAME: &str = "root";

/// One top-level directory of the host bridge share (`/Volumes/Host/<name>` in the guest).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeRoot {
    /// Single path segment, unique case-insensitively among all roots.
    pub name: String,
    /// Host directory served under this root.
    pub host_path: PathBuf,
    /// Reject every write that would touch the host disk. Drive roots (`C`, `root`) overlap the
    /// shares, so the bridge must also refuse writes that land inside a read-only root's
    /// `host_path` through any other root (see [`host_path_within`]).
    pub read_only: bool,
    /// A whole drive (or `/`) from `[automount]`, not a `[[shared_folders]]` entry. Inside a
    /// shared folder the folder's own `read_only` counts, not the drive's.
    pub drive: bool,
}

/// True if host path `path` is `base` or lies below it, comparing whole components
/// (`/home/al` does not contain `/home/alice`). `case_insensitive` should be true for Windows
/// hosts. Purely lexical: callers compare canonicalized paths so links and `..` cannot hide
/// the relation.
pub fn host_path_within(path: &Path, base: &Path, case_insensitive: bool) -> bool {
    let mut p = path.components();
    for b in base.components() {
        let Some(c) = p.next() else {
            return false;
        };
        let (b, c) = (b.as_os_str(), c.as_os_str());
        let same = if case_insensitive {
            b.to_string_lossy().to_lowercase() == c.to_string_lossy().to_lowercase()
        } else {
            b == c
        };
        if !same {
            return false;
        }
    }
    true
}

/// Bridge roots for this machine: existing drives (Windows) or `/` (Linux), then valid shares.
/// `drives_read_only` is `[automount] read_only`.
pub fn bridge_roots(host_os: HostOs, shares: &[SharedFolderConfig], drives_read_only: bool) -> Vec<BridgeRoot> {
    bridge_roots_with_drives(host_os, shares, &existing_drive_letters(), drives_read_only)
}

/// Like [`bridge_roots`] but with an explicit list of Windows drive letters (ignored for
/// non-Windows hosts). Useful for tests and for callers that enumerate drives themselves.
pub fn bridge_roots_with_drives(
    host_os: HostOs,
    shares: &[SharedFolderConfig],
    drives: &[char],
    drives_read_only: bool,
) -> Vec<BridgeRoot> {
    let mut roots = Vec::new();
    match host_os {
        HostOs::Windows => {
            let mut letters: Vec<char> = drives
                .iter()
                .filter(|c| c.is_ascii_alphabetic())
                .map(|c| c.to_ascii_uppercase())
                .collect();
            letters.sort_unstable();
            letters.dedup();
            for letter in letters {
                roots.push(BridgeRoot {
                    name: letter.to_string(),
                    host_path: PathBuf::from(format!("{letter}:\\")),
                    read_only: drives_read_only,
                    drive: true,
                });
            }
        }
        _ => roots.push(BridgeRoot {
            name: UNIX_ROOT_NAME.to_string(),
            host_path: PathBuf::from("/"),
            read_only: drives_read_only,
            drive: true,
        }),
    }
    roots.extend(share_roots(host_os, shares));
    roots
}

/// The roots of the shared folders alone, for `[automount] drives = false`. Their names follow
/// the same rules as next to the drives, so turning the drives off renames nothing.
pub fn share_roots(host_os: HostOs, shares: &[SharedFolderConfig]) -> Vec<BridgeRoot> {
    let shares = valid_shares(host_os, shares).into_iter();
    let root = |(name, share): (String, &SharedFolderConfig)| BridgeRoot {
        name,
        host_path: share.host_path.clone(),
        read_only: share.read_only,
        drive: false,
    };
    shares.map(root).collect()
}

/// Root name a shared folder is exposed under: the last component of its `guest_mount`.
/// Returns `None` when that component is not a usable single path segment.
pub fn share_root_name(share: &SharedFolderConfig) -> Option<String> {
    let name = share
        .guest_mount
        .trim_end_matches('/')
        .rsplit('/')
        .next()?
        .trim();
    let usable =
        !name.is_empty() && name != "." && name != ".." && !name.contains(['\\', ':', '\0']);
    usable.then(|| name.to_string())
}

/// True if `name` belongs to the built-in drive namespace (`C`, `D`, ... or `root`).
fn is_builtin_root_name(host_os: HostOs, name: &str) -> bool {
    match host_os {
        HostOs::Windows => name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic(),
        _ => name.eq_ignore_ascii_case(UNIX_ROOT_NAME),
    }
}

/// Shares that get a bridge root, with their root name. Shares whose name is unusable, collides
/// with the drive namespace, or duplicates an earlier share (case-insensitively) are skipped.
fn valid_shares(
    host_os: HostOs,
    shares: &[SharedFolderConfig],
) -> Vec<(String, &SharedFolderConfig)> {
    let mut out: Vec<(String, &SharedFolderConfig)> = Vec::new();
    for share in shares {
        let Some(name) = share_root_name(share) else {
            continue;
        };
        if is_builtin_root_name(host_os, &name)
            || out.iter().any(|(n, _)| n.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        out.push((name, share));
    }
    out
}

#[cfg(windows)]
fn existing_drive_letters() -> Vec<char> {
    // SAFETY: GetLogicalDrives takes no arguments and only returns a bitmask.
    let mask = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i) as char)
        .collect()
}

#[cfg(not(windows))]
fn existing_drive_letters() -> Vec<char> {
    Vec::new()
}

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
        let input = stripped.replace('\\', "/");
        let windows = self.host_os == HostOs::Windows;

        // 1. Most specific (longest) matching shared folder wins.
        let mut best: Option<(usize, &str)> = None;
        let shares = valid_shares(self.host_os, &self.shares);
        for (name, share) in &shares {
            let share_host = share.host_path.to_string_lossy().replace('\\', "/");
            let share_host = share_host.trim_end_matches('/');
            if share_host.is_empty() {
                continue;
            }
            if let Some(len) = prefix_match(&input, share_host, windows)
                && best.is_none_or(|(l, _)| len > l)
            {
                best = Some((len, name.as_str()));
            }
        }
        if let Some((len, name)) = best {
            return join_guest(name, &input[len..]);
        }

        // 2. Drive / root mapping.
        if windows {
            // C:/Users/Chris/file.txt -> /Volumes/Host/C/Users/Chris/file.txt
            let bytes = input.as_bytes();
            if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
                let drive = (bytes[0] as char).to_ascii_uppercase().to_string();
                return join_guest(&drive, &input[2..]);
            }
            format!("{GUEST_HOST_MOUNT}/{}", input.trim_start_matches('/'))
        } else {
            // /home/chris/doc.txt -> /Volumes/Host/root/home/chris/doc.txt
            join_guest(UNIX_ROOT_NAME, &input)
        }
    }

    /// Translate a macOS guest path (`/Volumes/Host/...`) back to a native Windows or Linux host path.
    pub fn guest_to_host(&self, guest_path: &str) -> PathBuf {
        let windows = self.host_os == HostOs::Windows;
        let shares = valid_shares(self.host_os, &self.shares);

        // 1. Canonical bridge location `/Volumes/Host/<root>/...`.
        if let Some(rest) = strip_dir_prefix(guest_path, GUEST_HOST_MOUNT) {
            let rest = rest.trim_start_matches('/');
            let (first, tail) = rest.split_once('/').unwrap_or((rest, ""));
            if !first.is_empty() {
                if let Some((_, share)) = shares
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(first))
                {
                    return join_normalized(&share.host_path, tail, self.host_os);
                }
                if windows && first.len() == 1 && first.as_bytes()[0].is_ascii_alphabetic() {
                    let drive = first.to_ascii_uppercase();
                    return PathBuf::from(format!("{drive}:\\{}", tail.replace('/', "\\")));
                }
                if !windows && first == UNIX_ROOT_NAME {
                    return PathBuf::from(format!("/{tail}"));
                }
            }
        }

        // 2. Legacy: a share's configured `guest_mount` outside `/Volumes/Host`.
        for (_, share) in &shares {
            let mount = share.guest_mount.trim_end_matches('/');
            if let Some(rest) = strip_dir_prefix(guest_path, mount) {
                return join_normalized(&share.host_path, rest, self.host_os);
            }
        }

        PathBuf::from(guest_path)
    }
}

/// If `input` starts with directory `prefix` on a path boundary, return the matched byte length.
fn prefix_match(input: &str, prefix: &str, case_insensitive: bool) -> Option<usize> {
    let head = input.get(..prefix.len())?;
    let equal = if case_insensitive {
        head.eq_ignore_ascii_case(prefix)
    } else {
        head == prefix
    };
    if !equal {
        return None;
    }
    // `prefix` never ends with '/', so the next byte must start a new segment (or end the path).
    match input.as_bytes().get(prefix.len()) {
        None | Some(b'/') => Some(prefix.len()),
        _ => None,
    }
}

/// `rest` after `dir` when `path` is `dir` itself or lies below it.
fn strip_dir_prefix<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(dir)?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

fn join_guest(root: &str, rest: &str) -> String {
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        format!("{GUEST_HOST_MOUNT}/{root}")
    } else {
        format!("{GUEST_HOST_MOUNT}/{root}/{rest}")
    }
}

/// Join guest-style `rel` onto `base` using the *host* OS separator (independent of the OS this
/// code runs on, so translations for a Linux host stay `/`-separated everywhere).
fn join_normalized(base: &Path, rel: &str, host_os: HostOs) -> PathBuf {
    let sep = if host_os == HostOs::Windows { '\\' } else { '/' };
    let mut out = base.to_string_lossy().into_owned();
    if host_os == HostOs::Windows {
        out = out.replace('/', "\\");
    }
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        if !out.ends_with(sep) {
            out.push(sep);
        }
        out.push_str(seg);
    }
    PathBuf::from(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn share(host: &str, mount: &str, ro: bool) -> SharedFolderConfig {
        SharedFolderConfig {
            tag: "t".into(),
            host_path: PathBuf::from(host),
            guest_mount: mount.into(),
            read_only: ro,
        }
    }

    #[test]
    fn translates_windows_paths_roundtrip() {
        let tr = PathTranslator::new(HostOs::Windows, vec![]);
        let guest = tr.host_to_guest(r"D:\Development\wsm-rs\Cargo.toml");
        assert_eq!(guest, "/Volumes/Host/D/Development/wsm-rs/Cargo.toml");
        let host = tr.guest_to_host(&guest);
        assert_eq!(host.to_string_lossy(), r"D:\Development\wsm-rs\Cargo.toml");
        assert_eq!(tr.host_to_guest(r"c:\"), "/Volumes/Host/C");
        assert_eq!(
            tr.guest_to_host("/Volumes/Host/c").to_string_lossy(),
            r"C:\"
        );
        assert_eq!(
            tr.host_to_guest(r"\\?\C:\Windows\notepad.exe"),
            "/Volumes/Host/C/Windows/notepad.exe"
        );
    }

    #[test]
    fn translates_linux_paths_roundtrip() {
        let tr = PathTranslator::new(HostOs::Linux, vec![]);
        let guest = tr.host_to_guest("/home/alice/projects/app");
        assert_eq!(guest, "/Volumes/Host/root/home/alice/projects/app");
        let host = tr.guest_to_host(&guest);
        assert_eq!(host.to_string_lossy(), "/home/alice/projects/app");
        assert_eq!(tr.host_to_guest("/"), "/Volumes/Host/root");
        assert_eq!(
            tr.guest_to_host("/Volumes/Host/root").to_string_lossy(),
            "/"
        );
    }

    #[test]
    fn windows_share_roundtrip_case_insensitive() {
        let tr = PathTranslator::new(
            HostOs::Windows,
            vec![share(r"C:\Users\Alice", "/Volumes/Host/Home", false)],
        );
        assert_eq!(
            tr.host_to_guest(r"c:\users\alice\Docs\a.txt"),
            "/Volumes/Host/Home/Docs/a.txt"
        );
        assert_eq!(tr.host_to_guest(r"C:\Users\Alice"), "/Volumes/Host/Home");
        assert_eq!(
            tr.guest_to_host("/Volumes/Host/Home/Docs/a.txt")
                .to_string_lossy(),
            r"C:\Users\Alice\Docs\a.txt"
        );
        assert_eq!(
            tr.guest_to_host("/Volumes/Host/home").to_string_lossy(),
            r"C:\Users\Alice"
        );
    }

    #[test]
    fn share_prefix_respects_path_boundary() {
        let tr = PathTranslator::new(
            HostOs::Windows,
            vec![share(r"C:\Users\Al", "/Volumes/Host/Al", false)],
        );
        assert_eq!(
            tr.host_to_guest(r"C:\Users\Alice\x.txt"),
            "/Volumes/Host/C/Users/Alice/x.txt"
        );
        assert_eq!(
            tr.host_to_guest(r"C:\Users\Al\x.txt"),
            "/Volumes/Host/Al/x.txt"
        );

        let tr = PathTranslator::new(
            HostOs::Linux,
            vec![share("/home/al", "/Volumes/Host/Al", false)],
        );
        assert_eq!(
            tr.host_to_guest("/home/alice/x"),
            "/Volumes/Host/root/home/alice/x"
        );
        assert_eq!(tr.host_to_guest("/home/al/x"), "/Volumes/Host/Al/x");
        // Guest side boundary: `/Volumes/Host/Alx` is not inside share `Al`.
        assert_eq!(
            tr.guest_to_host("/Volumes/Host/Alx/y").to_string_lossy(),
            "/Volumes/Host/Alx/y"
        );
    }

    #[test]
    fn linux_share_match_is_case_sensitive() {
        let tr = PathTranslator::new(
            HostOs::Linux,
            vec![share("/home/alice", "/Volumes/Host/Home", false)],
        );
        assert_eq!(tr.host_to_guest("/home/alice/a"), "/Volumes/Host/Home/a");
        assert_eq!(
            tr.host_to_guest("/HOME/alice/a"),
            "/Volumes/Host/root/HOME/alice/a"
        );
        assert_eq!(
            tr.guest_to_host("/Volumes/Host/Home/a").to_string_lossy(),
            "/home/alice/a"
        );
    }

    #[test]
    fn longest_share_wins_and_legacy_mount_resolves() {
        let tr = PathTranslator::new(
            HostOs::Linux,
            vec![
                share("/home/alice", "/Volumes/Host/Home", false),
                share("/home/alice/code", "/Volumes/Code", true),
            ],
        );
        assert_eq!(
            tr.host_to_guest("/home/alice/code/x"),
            "/Volumes/Host/Code/x"
        );
        assert_eq!(
            tr.guest_to_host("/Volumes/Code/x").to_string_lossy(),
            "/home/alice/code/x"
        );
        assert_eq!(
            tr.guest_to_host("/Volumes/Host/Code/x").to_string_lossy(),
            "/home/alice/code/x"
        );
    }

    #[test]
    fn path_within_compares_components() {
        let w = |p: &str, b: &str, ci| host_path_within(Path::new(p), Path::new(b), ci);
        assert!(w("/home/alice/x", "/home/alice", false));
        assert!(w("/home/alice", "/home/alice", false));
        assert!(w("/home/alice/", "/home/alice", false));
        assert!(!w("/home/alicex", "/home/alice", false));
        assert!(!w("/home", "/home/alice", false));
        assert!(!w("/HOME/alice/x", "/home/alice", false));
        assert!(w("/HOME/Alice/x", "/home/alice", true));
        assert!(w("/anything", "/", false));
        if cfg!(windows) {
            assert!(w(r"C:\Users\Alice\Docs", r"c:\users\alice", true));
            assert!(!w(r"C:\Users\Alicia", r"C:\Users\Alice", true));
            assert!(w(r"\\?\C:\Users\Alice\a", r"\\?\c:\USERS\alice", true));
        }
    }

    #[test]
    fn share_roots_hold_no_drive() {
        let shares = [
            share(r"C:\Users\Alice", "/Volumes/Host/Home", false),
            share(r"D:\x", "/Volumes/Host/D", false), // a drive's name stays reserved
            share("/srv/data", "/Volumes/Host/Data", true),
        ];
        for os in [HostOs::Windows, HostOs::Linux] {
            let all = bridge_roots_with_drives(os, &shares, &['C', 'D'], false);
            let only = share_roots(os, &shares);
            assert!(all.ends_with(&only) && all.len() > only.len());
        }
        let names: Vec<_> = share_roots(HostOs::Windows, &shares).into_iter().map(|r| (r.name, r.read_only)).collect();
        assert_eq!(names, [("Home".to_string(), false), ("Data".to_string(), true)]);
    }

    #[test]
    fn read_only_drives_leave_the_shares_as_they_are() {
        let shares = [
            share("/data/rw", "/Volumes/Host/Work", false),
            share("/data/ro", "/Volumes/Host/Archive", true),
        ];
        for os in [HostOs::Windows, HostOs::Linux] {
            for read_only in [false, true] {
                let roots = bridge_roots_with_drives(os, &shares, &['C', 'D'], read_only);
                let (drives, shared): (Vec<_>, Vec<_>) = roots.into_iter().partition(|r| r.drive);
                assert_eq!(drives.len(), if os == HostOs::Windows { 2 } else { 1 });
                assert!(drives.iter().all(|r| r.read_only == read_only));
                assert_eq!(shared, share_roots(os, &shares));
            }
        }
    }

    #[test]
    fn bridge_roots_windows() {
        let roots = bridge_roots_with_drives(
            HostOs::Windows,
            &[
                share(r"C:\Users\Alice", "/Volumes/Host/Home", false),
                share(r"D:\x", "/Volumes/Host/D", false), // collides with drive D
                share(r"E:\y", "/Volumes/Host/home/", true), // duplicate name
                share(r"F:\z", "/Volumes/Host/..", false), // unusable
            ],
            &['d', 'C', 'C'],
            false,
        );
        let names: Vec<_> = roots.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["C", "D", "Home"]);
        assert_eq!(roots[0].host_path, PathBuf::from(r"C:\"));
        assert!(!roots[2].read_only);
    }

    #[test]
    fn bridge_roots_linux() {
        let roots = bridge_roots_with_drives(
            HostOs::Linux,
            &[
                share("/home/alice", "/Volumes/Host/Home", true),
                share("/srv", "/Volumes/Host/root", false), // collides with root
            ],
            &['C'],
            false,
        );
        assert_eq!(
            roots,
            vec![
                BridgeRoot {
                    name: "root".into(),
                    host_path: PathBuf::from("/"),
                    read_only: false,
                    drive: true,
                },
                BridgeRoot {
                    name: "Home".into(),
                    host_path: PathBuf::from("/home/alice"),
                    read_only: true,
                    drive: false,
                },
            ]
        );
    }

    #[test]
    fn translator_agrees_with_bridge_roots() {
        let shares = vec![share("/home/alice", "/Volumes/Host/Home", false)];
        let tr = PathTranslator::new(HostOs::Linux, shares.clone());
        for root in bridge_roots_with_drives(HostOs::Linux, &shares, &[], false) {
            let guest = tr.host_to_guest(&root.host_path.to_string_lossy());
            assert_eq!(guest, format!("{GUEST_HOST_MOUNT}/{}", root.name));
            assert_eq!(tr.guest_to_host(&guest), root.host_path);
        }
        let shares = vec![share(r"C:\Users\Alice", "/Volumes/Host/Home", false)];
        let tr = PathTranslator::new(HostOs::Windows, shares.clone());
        for root in bridge_roots_with_drives(HostOs::Windows, &shares, &['C', 'D'], false) {
            let guest = tr.host_to_guest(&root.host_path.to_string_lossy());
            assert_eq!(guest, format!("{GUEST_HOST_MOUNT}/{}", root.name));
            assert_eq!(tr.guest_to_host(&guest), root.host_path);
        }
    }
}
