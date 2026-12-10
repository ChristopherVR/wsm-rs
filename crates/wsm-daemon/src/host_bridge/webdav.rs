//! WebDAV (RFC 4918 class 1 + 2 subset) for macOS Finder, rooted at `/<token>/Host/`.

use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use hyper::body::Incoming;
use hyper::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderMap, HeaderValue,
    LAST_MODIFIED,
};
use hyper::{Request, Response, StatusCode};
use tokio::io::AsyncSeekExt;
use wsm_integration::path_bridge::{BridgeRoot, host_path_within};

use super::litter::{self, LitterEntry};
use super::{
    Body, BridgeState, decode_segments, empty, encode_segment, file_body, full, io_status,
    read_body_capped, read_body_limited, status, valid_segment, write_body_to_file,
};

const SMALL_BODY_MAX: usize = 64 * 1024;
const MAX_COPY_DEPTH: usize = 64;

/// Top-level entries of Windows drives that Finder should never browse.
const WIN_SKIP_ROOT_ENTRIES: [&str; 14] = [
    "$recycle.bin",
    "$winreagent",
    "$windows.~ws",
    "$windows.~bt",
    "$sysreset",
    "system volume information",
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
    "dumpstack.log",
    "dumpstack.log.tmp",
    "config.msi",
    "recovery",
    "perflogs",
];

/// Pseudo filesystems under a Unix `/` that would make Spotlight / Finder crawl forever.
const UNIX_SKIP_ROOT_ENTRIES: [&str; 3] = ["proc", "sys", "dev"];

pub(super) async fn handle(
    state: &BridgeState,
    req: Request<Incoming>,
    rest: &str,
) -> Response<Body> {
    let after = if rest == "Host" {
        ""
    } else if let Some(a) = rest.strip_prefix("Host/") {
        a
    } else {
        return status(StatusCode::NOT_FOUND);
    };
    let Some(segs) = decode_segments(after) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let method = req.method().as_str().to_owned();
    match method.as_str() {
        "OPTIONS" => options(),
        "PROPFIND" => propfind(state, req, segs).await,
        "PROPPATCH" => proppatch(state, req, segs).await,
        "GET" => get(state, req, segs, false).await,
        "HEAD" => get(state, req, segs, true).await,
        "PUT" => put(state, req, segs).await,
        "MKCOL" => mkcol(state, req, segs).await,
        "DELETE" => delete(state, segs).await,
        "MOVE" => move_or_copy(state, req, segs, true).await,
        "COPY" => move_or_copy(state, req, segs, false).await,
        "LOCK" => lock(state, req, segs).await,
        "UNLOCK" => status(StatusCode::NO_CONTENT),
        _ => status(StatusCode::METHOD_NOT_ALLOWED),
    }
}

// ---------------------------------------------------------------------------------------------
// Path resolution

enum Target<'a> {
    /// `/<token>/Host/` itself: lists the bridge roots.
    Virtual,
    /// Inside a bridge root (`rel` empty = the root directory itself).
    Fs {
        root: BridgeRoot,
        rel: &'a [String],
        path: PathBuf,
    },
}

impl Target<'_> {
    /// True for the virtual root or a bridge root itself (never deleted, moved, or replaced).
    fn is_protected(&self) -> bool {
        match self {
            Target::Virtual => true,
            Target::Fs { rel, .. } => rel.is_empty(),
        }
    }

    fn read_only(&self) -> bool {
        match self {
            Target::Virtual => true,
            Target::Fs { root, .. } => root.read_only,
        }
    }
}

fn resolve<'a>(state: &BridgeState, segs: &'a [String]) -> Option<Target<'a>> {
    let Some((first, rel)) = segs.split_first() else {
        return Some(Target::Virtual);
    };
    let roots = state.roots.snapshot();
    let root = roots
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(first))?
        .clone();
    let mut path = root.host_path.clone();
    for s in rel {
        path.push(s);
    }
    // Note the folder macOS is looking at, so host edits there can invalidate its caches
    // (non-blocking: the change thread stats, canonicalizes and watches it).
    state.changes.note_access(&path, &root.host_path);
    Some(Target::Fs { root, rel, path })
}

/// How the last path component is treated by [`confine`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    /// The request reads or writes through it: a symlink/junction there must stay inside the root.
    Follow,
    /// The request acts on the directory entry itself (DELETE, MOVE source): only its parent
    /// chain must stay inside the root; the link is removed or renamed, never followed.
    Entry,
}

fn escape_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "path resolves outside its host bridge root",
    )
}

/// True if `p` (or, for a non-existing tail, its deepest existing ancestor below `root`) resolves
/// inside `canon_root`. Missing trailing components are plain validated names, so they cannot
/// escape; an existing entry that cannot be resolved (dangling link) is treated as escaping,
/// because writing through it would create its target wherever it points. Blocking.
fn resolves_inside(canon_root: &Path, root: &Path, p: &Path) -> io::Result<bool> {
    let mut existing = p.to_path_buf();
    while std::fs::symlink_metadata(&existing).is_err() {
        if existing.as_path() == root || !existing.pop() || !existing.starts_with(root) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
    }
    match std::fs::canonicalize(&existing) {
        Ok(c) => Ok(c.starts_with(canon_root)),
        Err(_) => Ok(false),
    }
}

/// Refuse paths that symlinks or junctions redirect outside `root` (see [`Last`]). Blocking.
fn confine_blocking(root: &Path, path: &Path, last: Last) -> io::Result<()> {
    let canon_root = std::fs::canonicalize(root)?;
    let check = match last {
        Last::Follow => path,
        Last::Entry => match path.parent() {
            Some(parent) if path != root => parent,
            _ => path,
        },
    };
    if resolves_inside(&canon_root, root, check)? {
        Ok(())
    } else {
        Err(escape_error())
    }
}

/// Async wrapper of [`confine_blocking`] that maps failures to an HTTP status.
async fn confine(root: &BridgeRoot, path: &Path, last: Last) -> Result<(), StatusCode> {
    let (root, owned) = (root.host_path.clone(), path.to_path_buf());
    match tokio::task::spawn_blocking(move || confine_blocking(&root, &owned, last)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            if e.kind() == io::ErrorKind::PermissionDenied {
                tracing::debug!("host bridge refused {}: {e}", path.display());
            }
            Err(io_status(&e))
        }
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// `p` with symlinks, junctions and `..` resolved as far as it exists; a missing tail is
/// appended as-is (it is made of validated plain names). With [`Last::Entry`] the last
/// component itself is not followed. Blocking.
fn canonical_location(p: &Path, last: Last) -> PathBuf {
    if last == Last::Entry
        && let (Some(parent), Some(name)) = (p.parent(), p.file_name())
    {
        return canonical_location(parent, Last::Follow).join(name);
    }
    let mut tail = Vec::new();
    let mut cur = p;
    loop {
        if let Ok(c) = std::fs::canonicalize(cur) {
            return tail.iter().rev().fold(c, |acc, n| acc.join(n));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// How a write affects the tree below its target.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Creates or rewrites only the target itself (PUT, MKCOL, LOCK).
    Entry,
    /// Removes or renames the whole tree below the target (DELETE, MOVE, overwritten destination).
    Tree,
}

/// Error if writing `path` would modify a read-only root's host folder, whichever root the
/// request came through: drive roots (`C`, `root`) overlap the shares, so a share's
/// `read_only` flag alone would protect only its alias.
///
/// `roots` are every bridge root's `(host_path, read_only)`. The closest root folder strictly
/// enclosing the target decides (a writable share nested in a read-only one stays writable,
/// a read-only share nested in a writable one or in a drive stays read-only; a root folder
/// itself is an entry of its parent, so creating, deleting or renaming it is decided by the
/// root above it). With [`Reach::Tree`] a target that contains a read-only root is refused too
/// (deleting or moving `C:\Users` must not take a read-only `C:\Users\me\code` with it).
/// Blocking.
fn writable_blocking(
    roots: &[(PathBuf, bool)],
    path: &Path,
    last: Last,
    reach: Reach,
) -> Result<(), StatusCode> {
    let target = canonical_location(path, last);
    let ci = cfg!(windows);
    let depth = |p: &Path| p.components().count();
    let mut closest: Option<(usize, bool, PathBuf)> = None;
    for (host_path, read_only) in roots {
        let root = canonical_location(host_path, Last::Follow);
        if reach == Reach::Tree && *read_only && host_path_within(&root, &target, ci) {
            tracing::debug!(
                "host bridge refused {} (contains read-only {})",
                path.display(),
                root.display()
            );
            return Err(StatusCode::FORBIDDEN);
        }
        let encloses = host_path_within(&target, &root, ci) && depth(&target) > depth(&root);
        if encloses && closest.as_ref().is_none_or(|(d, _, _)| depth(&root) > *d) {
            closest = Some((depth(&root), *read_only, root));
        }
    }
    match closest {
        Some((_, true, root)) => {
            tracing::debug!(
                "host bridge refused write to {} (read-only {})",
                path.display(),
                root.display()
            );
            Err(StatusCode::FORBIDDEN)
        }
        _ => Ok(()),
    }
}

/// Async wrapper of [`writable_blocking`] against the current roots.
async fn writable(
    state: &BridgeState,
    path: &Path,
    last: Last,
    reach: Reach,
) -> Result<(), StatusCode> {
    let snapshot = state.roots.snapshot();
    if !snapshot.iter().any(|r| r.read_only) {
        return Ok(());
    }
    let roots: Vec<(PathBuf, bool)> = snapshot
        .iter()
        .map(|r| (r.host_path.clone(), r.read_only))
        .collect();
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || writable_blocking(&roots, &path, last, reach))
        .await
        .unwrap_or(Err(StatusCode::INTERNAL_SERVER_ERROR))
}

fn href(state: &BridgeState, segs: &[String], dir: bool) -> String {
    let mut h = format!("/{}/Host/", state.webdav_secret);
    for (i, s) in segs.iter().enumerate() {
        if i > 0 {
            h.push('/');
        }
        h.push_str(&encode_segment(s));
    }
    if dir && !segs.is_empty() {
        h.push('/');
    }
    h
}

fn names_eq(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// True if `prefix` equals or is an ancestor of `path` (host filesystem case rules).
fn is_prefix(prefix: &[String], path: &[String]) -> bool {
    prefix.len() <= path.len() && prefix.iter().zip(path).all(|(a, b)| names_eq(a, b))
}

// ---------------------------------------------------------------------------------------------
// Methods

fn options() -> Response<Body> {
    let mut r = status(StatusCode::OK);
    let h = r.headers_mut();
    h.insert("DAV", HeaderValue::from_static("1, 2"));
    h.insert("MS-Author-Via", HeaderValue::from_static("DAV"));
    h.insert(
        "Allow",
        HeaderValue::from_static(
            "OPTIONS, GET, HEAD, PUT, DELETE, MKCOL, PROPFIND, PROPPATCH, MOVE, COPY, LOCK, UNLOCK",
        ),
    );
    r
}

/// Properties reported for one resource.
struct Info {
    name: String,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
}

impl Info {
    fn from_meta(name: String, m: &std::fs::Metadata) -> Self {
        Self {
            name,
            is_dir: m.is_dir(),
            len: if m.is_dir() { 0 } else { m.len() },
            modified: m.modified().ok(),
            created: m.created().ok(),
        }
    }

    fn litter(name: String, entry: &LitterEntry) -> Self {
        let now = Some(SystemTime::now());
        let (is_dir, len) = match entry {
            LitterEntry::File(b) => (false, b.len() as u64),
            LitterEntry::Dir => (true, 0),
        };
        Self {
            name,
            is_dir,
            len,
            modified: now,
            created: now,
        }
    }
}

fn http_date(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(t)
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

fn etag(info: &Info) -> String {
    let nanos = info
        .modified
        .and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    format!("\"{nanos:x}-{:x}\"", info.len)
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("txt" | "log" | "md" | "rs" | "toml" | "py" | "sh" | "c" | "h" | "cpp" | "swift") => {
            "text/plain"
        }
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("json") => "application/json",
        Some("xml" | "plist") => "application/xml",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("mp3") => "audio/mpeg",
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("dmg") => "application/x-apple-diskimage",
        _ => "application/octet-stream",
    }
}

fn push_entry(out: &mut String, href: &str, info: &Info) {
    let modified = info.modified.unwrap_or(SystemTime::UNIX_EPOCH);
    let created = chrono::DateTime::<chrono::Utc>::from(info.created.unwrap_or(modified))
        .format("%Y-%m-%dT%H:%M:%SZ");
    out.push_str("<D:response><D:href>");
    out.push_str(&xml_escape(href));
    out.push_str("</D:href><D:propstat><D:prop><D:displayname>");
    out.push_str(&xml_escape(&info.name));
    out.push_str("</D:displayname>");
    if info.is_dir {
        out.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
    } else {
        out.push_str(&format!(
            "<D:resourcetype/><D:getcontentlength>{}</D:getcontentlength><D:getcontenttype>{}</D:getcontenttype>",
            info.len,
            content_type(&info.name)
        ));
    }
    out.push_str(&format!(
        "<D:getetag>{}</D:getetag><D:getlastmodified>{}</D:getlastmodified><D:creationdate>{created}</D:creationdate>",
        xml_escape(&etag(info)),
        http_date(modified)
    ));
    out.push_str(
        "<D:supportedlock><D:lockentry><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype></D:lockentry></D:supportedlock>",
    );
    out.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
}

fn multistatus(entries: String) -> Response<Body> {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">{entries}</D:multistatus>"
    );
    let mut r = Response::new(full(body));
    *r.status_mut() = StatusCode::MULTI_STATUS;
    r.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    no_cache(r.headers_mut());
    r
}

/// Host files change underneath macOS (edited in a Windows or Linux editor), so tell the
/// macOS WebDAV client not to reuse attributes or contents without asking again.
fn no_cache(h: &mut HeaderMap) {
    h.insert(
        hyper::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, must-revalidate, max-age=0"),
    );
    h.insert(hyper::header::EXPIRES, HeaderValue::from_static("0"));
}

fn depth_is_zero(h: &HeaderMap) -> bool {
    h.get("Depth")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|d| d.trim() == "0")
}

async fn propfind(
    state: &BridgeState,
    req: Request<Incoming>,
    segs: Vec<String>,
) -> Response<Body> {
    let list = !depth_is_zero(req.headers());
    if let Err(code) = read_body_limited(req.into_body(), SMALL_BODY_MAX).await {
        return status(code);
    }
    let mut out = String::new();

    if litter::is_litter_path(&segs) {
        let key = litter::key(&segs);
        let Some(entry) = state.litter.get(&key) else {
            return status(StatusCode::NOT_FOUND);
        };
        let name = segs.last().cloned().unwrap_or_default();
        let info = Info::litter(name, &entry);
        push_entry(&mut out, &href(state, &segs, info.is_dir), &info);
        if info.is_dir && list {
            for (child, e) in state.litter.children(&key) {
                let mut cs = segs.clone();
                cs.push(child.clone());
                let ci = Info::litter(child, &e);
                push_entry(&mut out, &href(state, &cs, ci.is_dir), &ci);
            }
        }
        return multistatus(out);
    }

    match resolve(state, &segs) {
        None => status(StatusCode::NOT_FOUND),
        Some(Target::Virtual) => {
            let now = Some(SystemTime::now());
            let me = Info {
                name: "Host".into(),
                is_dir: true,
                len: 0,
                modified: now,
                created: now,
            };
            push_entry(&mut out, &href(state, &[], true), &me);
            if list {
                // Re-enumerate on every top-level listing: drives plugged in or mapped after
                // startup show up as soon as Finder looks at /Volumes/Host.
                let roots: Vec<(String, PathBuf)> = state
                    .roots
                    .refreshed()
                    .iter()
                    .map(|r| (r.name.clone(), r.host_path.clone()))
                    .collect();
                let infos = tokio::task::spawn_blocking(move || {
                    roots
                        .into_iter()
                        .filter_map(|(name, path)| {
                            let m = std::fs::metadata(&path).ok().filter(|m| m.is_dir())?;
                            Some(Info::from_meta(name, &m))
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default();
                for info in infos {
                    push_entry(&mut out, &href(state, std::slice::from_ref(&info.name), true), &info);
                }
            }
            multistatus(out)
        }
        Some(Target::Fs { root, rel, path }) => {
            if let Err(code) = confine(&root, &path, Last::Follow).await {
                return status(code);
            }
            let name = segs.last().cloned().unwrap_or_default();
            let skip: &'static [&'static str] = if !rel.is_empty() {
                &[]
            } else if is_windows_drive_root(&root.host_path) {
                &WIN_SKIP_ROOT_ENTRIES
            } else if root.host_path == Path::new("/") {
                &UNIX_SKIP_ROOT_ENTRIES
            } else {
                &[]
            };
            let root_path = root.host_path.clone();
            let listed = tokio::task::spawn_blocking(move || {
                stat_and_list(&root_path, &path, name, list, skip)
            })
            .await;
            let (me, children) = match listed {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => return status(io_status(&e)),
                Err(_) => return status(StatusCode::INTERNAL_SERVER_ERROR),
            };
            push_entry(&mut out, &href(state, &segs, me.is_dir), &me);
            let mut cs = segs.clone();
            for child in children {
                cs.push(child.name.clone());
                push_entry(&mut out, &href(state, &cs, child.is_dir), &child);
                cs.pop();
            }
            multistatus(out)
        }
    }
}

fn is_windows_drive_root(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    (b.len() == 2 || (b.len() == 3 && (b[2] == b'\\' || b[2] == b'/')))
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
}

/// Stat `path` and (if `list` and it is a directory) its children. Child symlinks / junctions
/// that resolve outside `root` are left out of the listing. Blocking.
fn stat_and_list(
    root: &Path,
    path: &Path,
    name: String,
    list: bool,
    skip: &[&str],
) -> io::Result<(Info, Vec<Info>)> {
    let meta = std::fs::metadata(path)?;
    let me = Info::from_meta(name, &meta);
    let mut children = Vec::new();
    if list && meta.is_dir() {
        let canon_root = std::fs::canonicalize(root)?;
        for entry in std::fs::read_dir(path)?.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if litter::is_litter_name(&name)
                || !valid_segment(&name)
                || skip.contains(&name.to_ascii_lowercase().as_str())
            {
                continue;
            }
            // DirEntry metadata is free on Windows (FindNextFile); follow symlinks explicitly.
            let m = match entry.metadata() {
                Ok(m) if is_link(&m) => {
                    if !resolves_inside(&canon_root, root, &entry.path()).unwrap_or(false) {
                        continue;
                    }
                    std::fs::metadata(entry.path()).unwrap_or(m)
                }
                Ok(m) => m,
                Err(_) => continue,
            };
            children.push(Info::from_meta(name, &m));
        }
        children.sort_by_cached_key(|i| i.name.to_lowercase());
    }
    Ok((me, children))
}

async fn proppatch(
    state: &BridgeState,
    req: Request<Incoming>,
    segs: Vec<String>,
) -> Response<Body> {
    if let Err(code) = read_body_limited(req.into_body(), SMALL_BODY_MAX).await {
        return status(code);
    }
    // Accept and ignore dead properties (Finder sets a few; nothing needs persisting).
    multistatus(format!(
        "<D:response><D:href>{}</D:href><D:propstat><D:prop/><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        xml_escape(&href(state, &segs, false))
    ))
}

/// Parse a single `Range: bytes=...` spec. `None` = serve the whole file, `Some(Err)` = 416.
fn parse_range(h: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = h.trim().strip_prefix("bytes=")?.split(',').next()?.trim();
    let (s, e) = spec.split_once('-')?;
    let (s, e) = (s.trim(), e.trim());
    if s.is_empty() {
        let n: u64 = e.parse().ok()?;
        if n == 0 || size == 0 {
            return Some(Err(()));
        }
        return Some(Ok((size.saturating_sub(n), size - 1)));
    }
    let start: u64 = s.parse().ok()?;
    let end = if e.is_empty() {
        size.saturating_sub(1)
    } else {
        let end: u64 = e.parse().ok()?;
        if end < start {
            return None;
        }
        end.min(size.saturating_sub(1))
    };
    if start >= size {
        return Some(Err(()));
    }
    Some(Ok((start, end)))
}

async fn get(
    state: &BridgeState,
    req: Request<Incoming>,
    segs: Vec<String>,
    head: bool,
) -> Response<Body> {
    if litter::is_litter_path(&segs) {
        return match state.litter.get(&litter::key(&segs)) {
            Some(LitterEntry::File(b)) => {
                let len = b.len();
                let mut r = Response::new(if head { empty() } else { full(b) });
                r.headers_mut().insert(CONTENT_LENGTH, len.into());
                r.headers_mut().insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/octet-stream"),
                );
                r
            }
            Some(LitterEntry::Dir) if head => status(StatusCode::OK),
            _ => status(StatusCode::NOT_FOUND),
        };
    }
    let path = match resolve(state, &segs) {
        None => return status(StatusCode::NOT_FOUND),
        Some(Target::Virtual) => {
            return status(if head {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            });
        }
        Some(Target::Fs { root, path, .. }) => {
            if let Err(code) = confine(&root, &path, Last::Follow).await {
                return status(code);
            }
            path
        }
    };
    let meta = match tokio::fs::metadata(&path).await {
        Ok(m) => m,
        Err(e) => return status(io_status(&e)),
    };
    if meta.is_dir() {
        return status(if head {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        });
    }
    let name = segs.last().cloned().unwrap_or_default();
    let info = Info::from_meta(name, &meta);
    let size = info.len;
    let range = req
        .headers()
        .get(hyper::header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| parse_range(h, size));

    let (code, start, len) = match range {
        None => (StatusCode::OK, 0, size),
        Some(Err(())) => {
            let mut r = status(StatusCode::RANGE_NOT_SATISFIABLE);
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                r.headers_mut().insert(CONTENT_RANGE, v);
            }
            return r;
        }
        Some(Ok((s, e))) => (StatusCode::PARTIAL_CONTENT, s, e - s + 1),
    };

    let body = if head {
        empty()
    } else {
        let mut file = match tokio::fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) => return status(io_status(&e)),
        };
        if start > 0
            && let Err(e) = file.seek(SeekFrom::Start(start)).await
        {
            return status(io_status(&e));
        }
        file_body(file, len)
    };
    let mut r = Response::new(body);
    *r.status_mut() = code;
    let h = r.headers_mut();
    h.insert(CONTENT_LENGTH, len.into());
    h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_static(content_type(&info.name)),
    );
    if let Ok(v) = HeaderValue::from_str(&etag(&info)) {
        h.insert(ETAG, v);
    }
    no_cache(h);
    if let Some(m) = info.modified
        && let Ok(v) = HeaderValue::from_str(&http_date(m))
    {
        h.insert(LAST_MODIFIED, v);
    }
    if code == StatusCode::PARTIAL_CONTENT
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{}/{size}", start + len - 1))
    {
        h.insert(CONTENT_RANGE, v);
    }
    r
}

async fn put(state: &BridgeState, req: Request<Incoming>, segs: Vec<String>) -> Response<Body> {
    if litter::is_litter_path(&segs) {
        // Never truncate: a short AppleDouble file would corrupt the file's metadata in macOS.
        let data = match read_body_capped(req.into_body(), litter::MAX_ENTRY_BYTES).await {
            Ok(d) => d,
            Err(code) => return status(code),
        };
        let name = segs.last().cloned().unwrap_or_default();
        let existed = state
            .litter
            .put(litter::key(&segs), name, LitterEntry::File(data));
        return status(if existed {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::CREATED
        });
    }
    let target = match resolve(state, &segs) {
        Some(t) => t,
        None => return status(StatusCode::CONFLICT),
    };
    if target.is_protected() {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    if target.read_only() {
        return status(StatusCode::FORBIDDEN);
    }
    let Target::Fs { root, path, .. } = target else {
        return status(StatusCode::FORBIDDEN);
    };
    if !parent_is_dir(&path).await {
        return status(StatusCode::CONFLICT);
    }
    if let Err(code) = confine(&root, &path, Last::Follow).await {
        return status(code);
    }
    if let Err(code) = writable(state, &path, Last::Follow, Reach::Entry).await {
        return status(code);
    }
    let existed = match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_dir() => return status(StatusCode::METHOD_NOT_ALLOWED),
        Ok(_) => true,
        Err(_) => false,
    };
    match write_body_to_file(req.into_body(), &path).await {
        Ok(_) => status(if existed {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::CREATED
        }),
        Err(e) => {
            tracing::debug!("host bridge PUT {}: {e}", path.display());
            status(io_status(&e))
        }
    }
}

async fn parent_is_dir(path: &Path) -> bool {
    match path.parent() {
        Some(p) => tokio::fs::metadata(p).await.is_ok_and(|m| m.is_dir()),
        None => false,
    }
}

async fn mkcol(state: &BridgeState, req: Request<Incoming>, segs: Vec<String>) -> Response<Body> {
    if let Err(code) = read_body_limited(req.into_body(), 0).await {
        return status(code);
    }
    if litter::is_litter_path(&segs) {
        let name = segs.last().cloned().unwrap_or_default();
        let existed = state.litter.put(litter::key(&segs), name, LitterEntry::Dir);
        return status(if existed {
            StatusCode::METHOD_NOT_ALLOWED
        } else {
            StatusCode::CREATED
        });
    }
    let target = match resolve(state, &segs) {
        Some(t) => t,
        None => return status(StatusCode::CONFLICT),
    };
    if target.is_protected() {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    if target.read_only() {
        return status(StatusCode::FORBIDDEN);
    }
    let Target::Fs { root, path, .. } = target else {
        return status(StatusCode::FORBIDDEN);
    };
    if let Err(code) = confine(&root, &path, Last::Follow).await {
        return status(if code == StatusCode::NOT_FOUND {
            StatusCode::CONFLICT
        } else {
            code
        });
    }
    if let Err(code) = writable(state, &path, Last::Follow, Reach::Entry).await {
        return status(code);
    }
    match tokio::fs::create_dir(&path).await {
        Ok(()) => status(StatusCode::CREATED),
        Err(e) if e.kind() == io::ErrorKind::NotFound => status(StatusCode::CONFLICT),
        Err(e) => status(io_status(&e)),
    }
}

async fn delete(state: &BridgeState, segs: Vec<String>) -> Response<Body> {
    if litter::is_litter_path(&segs) {
        state.litter.remove_tree(&litter::key(&segs));
        return status(StatusCode::NO_CONTENT);
    }
    let target = match resolve(state, &segs) {
        Some(t) => t,
        None => return status(StatusCode::NOT_FOUND),
    };
    if target.is_protected() || target.read_only() {
        return status(StatusCode::FORBIDDEN);
    }
    let Target::Fs { root, path, .. } = target else {
        return status(StatusCode::FORBIDDEN);
    };
    if let Err(code) = confine(&root, &path, Last::Entry).await {
        return status(code);
    }
    if let Err(code) = writable(state, &path, Last::Entry, Reach::Tree).await {
        return status(code);
    }
    match tokio::task::spawn_blocking(move || remove_path(&path)).await {
        Ok(Ok(())) => {
            state.litter.remove_tree(&litter::key(&segs));
            status(StatusCode::NO_CONTENT)
        }
        Ok(Err(e)) => status(io_status(&e)),
        Err(_) => status(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

/// Remove a file, symlink, or directory tree (never following symlinks). Blocking.
fn remove_path(path: &Path) -> io::Result<()> {
    let m = std::fs::symlink_metadata(path)?;
    if m.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        // Windows directory symlinks / junctions need remove_dir.
        std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
    }
}

/// Symlink or (on Windows) junction: std reports every name-surrogate reparse point (symlinks
/// and mount points) as a symlink, while plain reparse points such as OneDrive placeholders are not.
fn is_link(m: &std::fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

/// Root a copy source is confined to: `(host root, canonical host root)`.
type CopyBounds<'a> = (&'a Path, &'a Path);

/// Copy a file or directory tree (following symlinks that stay inside `bounds`, skipping
/// links that leave it and Finder litter). Blocking.
fn copy_tree(
    src: &Path,
    dst: &Path,
    shallow: bool,
    depth: usize,
    bounds: CopyBounds<'_>,
) -> io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Err(io::Error::other("directory tree too deep"));
    }
    if is_link(&std::fs::symlink_metadata(src)?) && !resolves_inside(bounds.1, bounds.0, src)? {
        if depth == 0 {
            return Err(escape_error());
        }
        // A link nested in the tree that leaves the root: never copy its target.
        return Ok(());
    }
    let m = std::fs::metadata(src)?;
    if !m.is_dir() {
        std::fs::copy(src, dst)?;
        return Ok(());
    }
    std::fs::create_dir(dst)?;
    if shallow {
        return Ok(());
    }
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().is_some_and(litter::is_litter_name) {
            continue;
        }
        copy_tree(&entry.path(), &dst.join(&name), false, depth + 1, bounds)?;
    }
    Ok(())
}

fn is_cross_device(e: &io::Error) -> bool {
    // ERROR_NOT_SAME_DEVICE on Windows, EXDEV on Linux.
    let raw = if cfg!(windows) { 17 } else { 18 };
    e.kind() == io::ErrorKind::CrossesDevices || e.raw_os_error() == Some(raw)
}

/// Destination header -> decoded segments under `/<token>/Host/`.
fn destination(state: &BridgeState, headers: &HeaderMap) -> Result<Vec<String>, StatusCode> {
    let raw = headers
        .get("Destination")
        .and_then(|v| v.to_str().ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    let uri: hyper::Uri = raw.trim().parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    let rest = super::strip_token(uri.path(), &state.webdav_secret).ok_or(StatusCode::FORBIDDEN)?;
    let after = if rest == "Host" {
        ""
    } else {
        rest.strip_prefix("Host/").ok_or(StatusCode::BAD_GATEWAY)?
    };
    decode_segments(after).ok_or(StatusCode::BAD_REQUEST)
}

async fn move_or_copy(
    state: &BridgeState,
    req: Request<Incoming>,
    segs: Vec<String>,
    is_move: bool,
) -> Response<Body> {
    let dst_segs = match destination(state, req.headers()) {
        Ok(d) => d,
        Err(code) => return status(code),
    };
    let overwrite = req
        .headers()
        .get("Overwrite")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| !v.trim().eq_ignore_ascii_case("F"));
    let shallow = !is_move && depth_is_zero(req.headers());
    if let Err(code) = read_body_limited(req.into_body(), 0).await {
        return status(code);
    }
    if segs == dst_segs {
        return status(StatusCode::FORBIDDEN);
    }
    let created_or_replaced = |existed: bool| {
        status(if existed {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::CREATED
        })
    };

    let src_litter = litter::is_litter_path(&segs);
    let dst_litter = litter::is_litter_path(&dst_segs);
    if src_litter {
        let (sk, dk) = (litter::key(&segs), litter::key(&dst_segs));
        let Some(entry) = state.litter.get(&sk) else {
            return status(StatusCode::NOT_FOUND);
        };
        if dst_litter {
            let existed = state.litter.get(&dk).is_some();
            if existed && !overwrite {
                return status(StatusCode::PRECONDITION_FAILED);
            }
            if existed {
                state.litter.remove_tree(&dk);
            }
            if is_move {
                state.litter.rename_tree(&sk, &dk);
            } else {
                state.litter.copy_tree(&sk, &dk);
            }
            return created_or_replaced(existed);
        }
        // Litter becoming a real file (e.g. a renamed temporary save): materialize it on disk.
        let LitterEntry::File(data) = entry else {
            return status(StatusCode::FORBIDDEN);
        };
        let dst = match resolve(state, &dst_segs) {
            Some(t) => t,
            None => return status(StatusCode::CONFLICT),
        };
        if dst.is_protected() || dst.read_only() {
            return status(StatusCode::FORBIDDEN);
        }
        let Target::Fs { root, path, .. } = dst else {
            return status(StatusCode::FORBIDDEN);
        };
        if !parent_is_dir(&path).await {
            return status(StatusCode::CONFLICT);
        }
        if let Err(code) = confine(&root, &path, Last::Follow).await {
            return status(code);
        }
        if let Err(code) = writable(state, &path, Last::Follow, Reach::Entry).await {
            return status(code);
        }
        let existed = tokio::fs::symlink_metadata(&path).await.is_ok();
        if existed && !overwrite {
            return status(StatusCode::PRECONDITION_FAILED);
        }
        if let Err(e) = tokio::fs::write(&path, &data).await {
            return status(io_status(&e));
        }
        if is_move {
            state.litter.remove_tree(&sk);
        }
        return created_or_replaced(existed);
    }
    if dst_litter {
        return status(StatusCode::FORBIDDEN);
    }

    let Some(src) = resolve(state, &segs) else {
        return status(StatusCode::NOT_FOUND);
    };
    if matches!(src, Target::Virtual) || (is_move && (src.is_protected() || src.read_only())) {
        return status(StatusCode::FORBIDDEN);
    }
    let Some(dst) = resolve(state, &dst_segs) else {
        return status(StatusCode::CONFLICT);
    };
    if dst.is_protected() || dst.read_only() {
        return status(StatusCode::FORBIDDEN);
    }
    let (
        Target::Fs {
            root: src_root,
            path: src_path,
            ..
        },
        Target::Fs {
            root: dst_root,
            path: dst_path,
            ..
        },
    ) = (src, dst)
    else {
        return status(StatusCode::FORBIDDEN);
    };
    // MOVE renames the source entry itself; COPY reads through it.
    let src_last = if is_move { Last::Entry } else { Last::Follow };
    if let Err(code) = confine(&src_root, &src_path, src_last).await {
        return status(code);
    }
    // The destination entry is replaced (removed first), so only its parent must stay inside.
    if let Err(code) = confine(&dst_root, &dst_path, Last::Entry).await {
        return status(if code == StatusCode::NOT_FOUND {
            StatusCode::CONFLICT
        } else {
            code
        });
    }
    if is_move && let Err(code) = writable(state, &src_path, Last::Entry, Reach::Tree).await {
        return status(code);
    }
    if let Err(code) = writable(state, &dst_path, Last::Entry, Reach::Tree).await {
        return status(code);
    }
    let src_host_root = src_root.host_path.clone();

    // Same resource modulo case (Windows): a case-only rename, never "replace destination".
    let case_only = is_prefix(&segs, &dst_segs) && segs.len() == dst_segs.len();
    if case_only {
        if !is_move {
            return status(StatusCode::FORBIDDEN);
        }
        return match tokio::fs::rename(&src_path, &dst_path).await {
            Ok(()) => status(StatusCode::CREATED),
            Err(e) => status(io_status(&e)),
        };
    }
    if is_prefix(&segs, &dst_segs) || is_prefix(&dst_segs, &segs) {
        return status(StatusCode::FORBIDDEN);
    }
    if tokio::fs::symlink_metadata(&src_path).await.is_err() {
        return status(StatusCode::NOT_FOUND);
    }
    if !parent_is_dir(&dst_path).await {
        return status(StatusCode::CONFLICT);
    }

    let result = tokio::task::spawn_blocking(move || -> io::Result<bool> {
        let canon_src_root = std::fs::canonicalize(&src_host_root)?;
        let bounds: CopyBounds<'_> = (&src_host_root, &canon_src_root);
        let existed = std::fs::symlink_metadata(&dst_path).is_ok();
        if existed {
            if !overwrite {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists));
            }
            remove_path(&dst_path)?;
        }
        if is_move {
            match std::fs::rename(&src_path, &dst_path) {
                Ok(()) => {}
                Err(e) if is_cross_device(&e) => {
                    copy_tree(&src_path, &dst_path, false, 0, bounds)?;
                    remove_path(&src_path)?;
                }
                Err(e) => return Err(e),
            }
        } else {
            copy_tree(&src_path, &dst_path, shallow, 0, bounds)?;
        }
        Ok(existed)
    })
    .await;
    match result {
        Ok(Ok(existed)) => {
            let (sk, dk) = (litter::key(&segs), litter::key(&dst_segs));
            if is_move {
                state.litter.rename_tree(&sk, &dk);
            } else {
                state.litter.copy_tree(&sk, &dk);
            }
            created_or_replaced(existed)
        }
        Ok(Err(e)) if e.kind() == io::ErrorKind::AlreadyExists => {
            status(StatusCode::PRECONDITION_FAILED)
        }
        Ok(Err(e)) => status(io_status(&e)),
        Err(_) => status(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn lock(state: &BridgeState, req: Request<Incoming>, segs: Vec<String>) -> Response<Body> {
    // Refresh requests carry the existing token in `If: (<opaquelocktoken:...>)`.
    let existing = req
        .headers()
        .get("If")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let start = v.find("<opaquelocktoken:")? + 1;
            let end = start + v[start..].find('>')?;
            Some(v[start..end].to_string())
        });
    if let Err(code) = read_body_limited(req.into_body(), SMALL_BODY_MAX).await {
        return status(code);
    }
    if !litter::is_litter_path(&segs) {
        match resolve(state, &segs) {
            None => return status(StatusCode::NOT_FOUND),
            Some(t @ Target::Fs { .. }) if t.read_only() && !t.is_protected() => {
                return status(StatusCode::FORBIDDEN);
            }
            // Same answer for a read-only folder reached through another root (a drive).
            Some(Target::Fs { rel, path, .. }) if !rel.is_empty() => {
                if let Err(code) = writable(state, &path, Last::Entry, Reach::Entry).await {
                    return status(code);
                }
            }
            Some(_) => {}
        }
    }
    // Advisory only: Finder needs class 2 to mount read-write, the host is the only other writer.
    let token = existing.unwrap_or_else(|| {
        format!(
            "opaquelocktoken:orchard-{}-{}",
            state.lock_prefix,
            state.lock_seq.fetch_add(1, Ordering::Relaxed)
        )
    });
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock>\
         <D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope>\
         <D:depth>0</D:depth><D:timeout>Second-600</D:timeout>\
         <D:locktoken><D:href>{token}</D:href></D:locktoken>\
         <D:lockroot><D:href>{}</D:href></D:lockroot>\
         </D:activelock></D:lockdiscovery></D:prop>",
        xml_escape(&href(state, &segs, false))
    );
    let mut r = Response::new(full(body));
    r.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("<{token}>")) {
        r.headers_mut().insert("Lock-Token", v);
    }
    r
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Some(Ok((0, 9))));
        assert_eq!(parse_range("bytes=90-", 100), Some(Ok((90, 99))));
        assert_eq!(parse_range("bytes=-10", 100), Some(Ok((90, 99))));
        assert_eq!(parse_range("bytes=50-500", 100), Some(Ok((50, 99))));
        assert_eq!(parse_range("bytes=100-", 100), Some(Err(())));
        assert_eq!(parse_range("bytes=9-1", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    #[test]
    fn drive_roots() {
        assert!(is_windows_drive_root(Path::new(r"C:\")));
        assert!(is_windows_drive_root(Path::new("d:")));
        assert!(!is_windows_drive_root(Path::new(r"C:\Users")));
        assert!(!is_windows_drive_root(Path::new("/")));
    }
}
