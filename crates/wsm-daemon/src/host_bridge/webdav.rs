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
    read_body_capped, read_body_limited, status, valid_segment,
};
use super::safe_fs::{self, temp_path, write_body_atomic};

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
/// `roots` are all bridge roots. The closest shared folder strictly enclosing the target decides,
/// or the closest drive when no shared folder does (a writable share nested in a read-only one
/// or in a read-only drive stays writable, a read-only share nested in a writable one or in a
/// drive stays read-only, also one that shares the whole drive; a root folder itself is an entry
/// of its parent, so creating, deleting or renaming it is decided by the root above it). With
/// [`Reach::Tree`] a target that contains a read-only root is refused too (deleting or moving
/// `C:\Users` must not take a read-only `C:\Users\me\code` with it). Blocking.
fn writable_blocking(
    roots: &[BridgeRoot],
    path: &Path,
    last: Last,
    reach: Reach,
) -> Result<(), StatusCode> {
    let target = canonical_location(path, last);
    let ci = cfg!(windows);
    let depth = |p: &Path| p.components().count();
    // The closest enclosing shared folder, and the closest enclosing drive.
    let (mut share, mut drive): (Option<(usize, bool, PathBuf)>, _) = (None, None);
    for r in roots {
        let root = canonical_location(&r.host_path, Last::Follow);
        if reach == Reach::Tree && r.read_only && host_path_within(&root, &target, ci) {
            tracing::debug!(
                "host bridge refused {} (contains read-only {})",
                path.display(),
                root.display()
            );
            return Err(StatusCode::FORBIDDEN);
        }
        let closest = if r.drive { &mut drive } else { &mut share };
        let encloses = host_path_within(&target, &root, ci) && depth(&target) > depth(&root);
        if encloses && closest.as_ref().is_none_or(|(d, _, _)| depth(&root) > *d) {
            *closest = Some((depth(&root), r.read_only, root));
        }
    }
    match share.or(drive) {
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
    let roots = state.roots.snapshot();
    if !roots.iter().any(|r| r.read_only) {
        return Ok(());
    }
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

/// `t` as a date with a four-digit year. Damaged or odd file times (some file systems store years
/// far beyond 9999, where the conversion panics) become 1970 instead of failing the whole folder.
fn utc(t: SystemTime) -> chrono::DateTime<chrono::Utc> {
    const YEAR_10000: u64 = 253_402_300_800;
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) if d.as_secs() < YEAR_10000 => t.into(),
        _ => chrono::DateTime::UNIX_EPOCH,
    }
}

fn http_date(t: SystemTime) -> String {
    utc(t)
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
    let created = utc(info.created.unwrap_or(modified))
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
                || safe_fs::is_temp_name(&name)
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
/// Multiple ranges and anything that is not plain digits are ignored (RFC 9110 14.2 lets a
/// server ignore a Range header; the whole file is always a correct answer).
fn parse_range(h: &str, size: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = h.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (s, e) = spec.split_once('-')?;
    let (s, e) = (s.trim(), e.trim());
    let digits = |v: &str| v.is_empty() || v.bytes().all(|b| b.is_ascii_digit());
    if !digits(s) || !digits(e) {
        return None;
    }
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
    match write_body_atomic(req.into_body(), &path).await {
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

/// The filesystem steps of a MOVE or COPY, so tests can make any of them fail.
pub(super) trait TransferOps: Sync {
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::copy(from, to).map(drop)
    }
}

/// The real host filesystem.
pub(super) struct HostOps;

impl TransferOps for HostOps {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    Move,
    /// `shallow`: `Depth: 0` (a directory is copied without its members).
    Copy { shallow: bool },
}

/// What a MOVE or COPY did.
#[derive(Debug, Default)]
pub(super) struct Transferred {
    /// The destination existed and was replaced.
    pub(super) replaced: bool,
    /// Source members a cross-volume MOVE could not carry over, relative to the source, with
    /// the reason. They (and the folders holding them) stay at the source.
    pub(super) left_behind: Vec<(PathBuf, StatusCode)>,
}

/// Source entries a copy wrote to the destination, for a cross-volume MOVE to remove afterwards.
#[derive(Default)]
struct CopyLog {
    /// `(source path, is a real directory)`, members before their folder.
    copied: Vec<(PathBuf, bool)>,
    /// Links leaving the root, which are never copied.
    skipped: Vec<PathBuf>,
}

/// Copy a file or directory tree (following symlinks that stay inside `bounds`, skipping
/// links that leave it). COPY also skips Finder litter and the bridge's temporary entries,
/// which macOS never sees; a MOVE copies them, like the rename it stands in for would move
/// them. With a `log`, every copied source entry is recorded. Blocking.
fn copy_tree(
    ops: &dyn TransferOps,
    src: &Path,
    dst: &Path,
    mode: Mode,
    depth: usize,
    bounds: CopyBounds<'_>,
    mut log: Option<&mut CopyLog>,
) -> io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Err(io::Error::other("directory tree too deep"));
    }
    let link = is_link(&std::fs::symlink_metadata(src)?);
    if link && !resolves_inside(bounds.1, bounds.0, src)? {
        if depth == 0 {
            return Err(escape_error());
        }
        // A link nested in the tree that leaves the root: never copy its target.
        if let Some(log) = log {
            log.skipped.push(src.to_path_buf());
        }
        return Ok(());
    }
    let m = std::fs::metadata(src)?;
    if !m.is_dir() {
        ops.copy_file(src, dst)?;
        if let Some(log) = log {
            log.copied.push((src.to_path_buf(), false));
        }
        return Ok(());
    }
    std::fs::create_dir(dst)?;
    if mode == (Mode::Copy { shallow: true }) {
        return Ok(());
    }
    {
        // What a followed link points to stays where it is (a MOVE only moves the link
        // entry), so nothing below a link is recorded for removal.
        let mut child_log = if link { None } else { log.as_deref_mut() };
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            let name = entry.file_name();
            if mode != Mode::Move
                && name
                    .to_str()
                    .is_some_and(|n| litter::is_litter_name(n) || safe_fs::is_temp_name(n))
            {
                continue;
            }
            copy_tree(
                ops,
                &entry.path(),
                &dst.join(&name),
                mode,
                depth + 1,
                bounds,
                child_log.as_deref_mut(),
            )?;
        }
    }
    if let Some(log) = log {
        log.copied.push((src.to_path_buf(), !link));
    }
    Ok(())
}

/// Remove a file or a link entry (never what a link points to). Blocking.
fn remove_entry(path: &Path) -> io::Result<()> {
    // Windows directory symlinks / junctions need remove_dir.
    std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
}

/// Replace the existing `dst` with what `install` puts there: `dst` is first renamed aside to a
/// temporary name in its folder (atomic, same volume), and deleted only after `install`
/// succeeded. If `install` fails, the old entry is renamed back. Blocking.
fn swap_in(
    ops: &dyn TransferOps,
    dst: &Path,
    install: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let aside = temp_path(parent, "aside");
    ops.rename(dst, &aside)?;
    if let Err(e) = install() {
        if let Err(re) = ops.rename(&aside, dst) {
            tracing::error!(
                "host bridge: could not put {} back from {}: {re}",
                dst.display(),
                aside.display()
            );
        }
        return Err(e);
    }
    if let Err(e) = remove_path(&aside) {
        tracing::warn!(
            "host bridge: replaced {} but could not delete the old copy {}: {e}",
            dst.display(),
            aside.display()
        );
    }
    Ok(())
}

/// Rename `from` onto `to` (which may exist). A plain file replaces a plain file with one
/// atomic rename (Finder's safe save: PUT a temporary file, MOVE it over the original);
/// anything else goes through [`swap_in`]. Blocking.
fn rename_over(
    ops: &dyn TransferOps,
    from: &Path,
    to: &Path,
    existing: Option<&std::fs::Metadata>,
) -> io::Result<()> {
    match existing {
        None => ops.rename(from, to),
        Some(dst) if dst.is_file() && std::fs::symlink_metadata(from)?.is_file() => {
            ops.rename(from, to)
        }
        Some(_) => swap_in(ops, to, || ops.rename(from, to)),
    }
}

/// MOVE or COPY `src` to `dst` (whose parent exists). An existing destination is replaced only
/// once the new entry is complete; whatever fails, it is either still there or replaced, never
/// lost. Blocking.
pub(super) fn transfer(
    ops: &dyn TransferOps,
    src: &Path,
    dst: &Path,
    mode: Mode,
    overwrite: bool,
    bounds: CopyBounds<'_>,
) -> io::Result<Transferred> {
    let existing = std::fs::symlink_metadata(dst).ok();
    let replaced = existing.is_some();
    if replaced && !overwrite {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    if mode == Mode::Move {
        match rename_over(ops, src, dst, existing.as_ref()) {
            Ok(()) => {
                return Ok(Transferred {
                    replaced,
                    left_behind: Vec::new(),
                });
            }
            // Different volumes: copy, then remove the source below.
            Err(e) if is_cross_device(&e) => {}
            Err(e) => return Err(e),
        }
    }
    // Copy into a staging entry next to the destination, so a failed copy never leaves a
    // partial tree under the destination's name, and the destination is untouched until the
    // copy is complete.
    let parent = dst
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let stage = temp_path(parent, "stage");
    let mut log = CopyLog::default();
    let logged = (mode == Mode::Move).then_some(&mut log);
    if let Err(e) = copy_tree(ops, src, &stage, mode, 0, bounds, logged)
        .and_then(|()| rename_over(ops, &stage, dst, existing.as_ref()))
    {
        if std::fs::symlink_metadata(&stage).is_ok()
            && let Err(re) = remove_path(&stage)
        {
            tracing::warn!(
                "host bridge: could not remove the partial copy {}: {re}",
                stage.display()
            );
        }
        return Err(e);
    }
    let mut left_behind: Vec<(PathBuf, StatusCode)> = log
        .skipped
        .iter()
        .map(|p| (p.clone(), StatusCode::FORBIDDEN))
        .collect();
    if mode == Mode::Move {
        // Remove exactly what was copied. A folder that still holds a member that could not be
        // copied (or one that appeared meanwhile) is not empty, so it stays.
        for (path, is_dir) in &log.copied {
            let removed = if *is_dir {
                std::fs::remove_dir(path)
            } else {
                remove_entry(path)
            };
            match removed {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) if *is_dir => {}
                Err(e) => left_behind.push((path.clone(), super::io_status(&e))),
            }
        }
    }
    let left_behind = left_behind
        .into_iter()
        .filter_map(|(p, code)| Some((p.strip_prefix(src).ok()?.to_path_buf(), code)))
        .collect();
    Ok(Transferred {
        replaced,
        left_behind,
    })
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
        match tokio::task::spawn_blocking(move || safe_fs::write_bytes_atomic(&path, &data)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return status(io_status(&e)),
            Err(_) => return status(StatusCode::INTERNAL_SERVER_ERROR),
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
    // The destination entry is replaced (renamed aside, never written through), so only its
    // parent must stay inside.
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

    let mode = if is_move {
        Mode::Move
    } else {
        Mode::Copy { shallow }
    };
    let result = tokio::task::spawn_blocking(move || -> io::Result<Transferred> {
        let canon_src_root = std::fs::canonicalize(&src_host_root)?;
        let bounds: CopyBounds<'_> = (&src_host_root, &canon_src_root);
        transfer(&HostOps, &src_path, &dst_path, mode, overwrite, bounds)
    })
    .await;
    match result {
        Ok(Ok(done)) => {
            let (sk, dk) = (litter::key(&segs), litter::key(&dst_segs));
            if is_move {
                state.litter.rename_tree(&sk, &dk);
            } else {
                state.litter.copy_tree(&sk, &dk);
            }
            if done.left_behind.is_empty() {
                return created_or_replaced(done.replaced);
            }
            // RFC 4918 9.9.4: the members that could not be moved, each with its error. They
            // stay at the source, so nothing is lost.
            let mut out = String::new();
            for (rel, code) in &done.left_behind {
                let mut member = segs.clone();
                member.extend(
                    rel.components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned()),
                );
                out.push_str(&format!(
                    "<D:response><D:href>{}</D:href><D:status>HTTP/1.1 {} {}</D:status></D:response>",
                    xml_escape(&href(state, &member, false)),
                    code.as_u16(),
                    code.canonical_reason().unwrap_or("")
                ));
            }
            tracing::info!(
                "host bridge: MOVE left {} member(s) at the source that cannot be moved",
                done.left_behind.len()
            );
            multistatus(out)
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
    fn odd_file_times_give_valid_dates() {
        use std::time::Duration;
        let at = |secs| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(secs));
        let epoch = "Thu, 01 Jan 1970 00:00:00 GMT";
        assert_eq!(http_date(at(1_700_000_000).unwrap()), "Tue, 14 Nov 2023 22:13:20 GMT");
        assert_eq!(http_date(at(199_715_418_909).unwrap()), "Sat, 24 Sep 8298 01:15:09 GMT");
        assert_eq!(http_date(at(253_402_300_800).unwrap()), epoch);
        // Beyond what chrono can hold, where the host's clock type allows it at all.
        if let Some(t) = at(1 << 53) {
            assert_eq!(http_date(t), epoch);
        }
        assert_eq!(http_date(SystemTime::UNIX_EPOCH - Duration::from_secs(86400)), epoch);
    }

    #[test]
    fn range_edge_cases() {
        // Suffix of zero bytes can never be satisfied.
        assert_eq!(parse_range("bytes=-0", 100), Some(Err(())));
        assert_eq!(parse_range("bytes=-0", 0), Some(Err(())));
        // Last-byte before first-byte is invalid syntax: ignored, the whole file is served.
        assert_eq!(parse_range("bytes=5-2", 100), None);
        // First byte at or beyond the end.
        assert_eq!(parse_range("bytes=100-200", 100), Some(Err(())));
        assert_eq!(parse_range("bytes=500-", 100), Some(Err(())));
        // Empty file: nothing is satisfiable, and nothing underflows.
        assert_eq!(parse_range("bytes=0-0", 0), Some(Err(())));
        assert_eq!(parse_range("bytes=0-", 0), Some(Err(())));
        assert_eq!(parse_range("bytes=-5", 0), Some(Err(())));
        // Suffix ranges, including one longer than the file.
        assert_eq!(parse_range("bytes=-1", 100), Some(Ok((99, 99))));
        assert_eq!(parse_range("bytes=-100", 100), Some(Ok((0, 99))));
        assert_eq!(parse_range("bytes=-1000", 100), Some(Ok((0, 99))));
        assert_eq!(parse_range("bytes=-1", 1), Some(Ok((0, 0))));
        assert_eq!(
            parse_range(&format!("bytes=-{}", u64::MAX), 100),
            Some(Ok((0, 99)))
        );
        // Last byte position past the end is clamped.
        assert_eq!(parse_range("bytes=99-", 100), Some(Ok((99, 99))));
        assert_eq!(parse_range(&format!("bytes=0-{}", u64::MAX), 10), Some(Ok((0, 9))));
        // Malformed, overflowing, signed, or multiple ranges: ignored.
        for h in [
            "bytes=",
            "bytes=-",
            "bytes=a-b",
            "bytes=99999999999999999999999-",
            "bytes=0-99999999999999999999999",
            "bytes=+5-",
            "bytes=5-+9",
            "bytes=-+5",
            "bytes=0-1,4-5",
            "bytes=0-0,-1",
        ] {
            assert_eq!(parse_range(h, 100), None, "{h}");
        }
        assert_eq!(parse_range(" bytes= 2 - 3 ", 100), Some(Ok((2, 3))));
    }

    #[test]
    fn drive_roots() {
        assert!(is_windows_drive_root(Path::new(r"C:\")));
        assert!(is_windows_drive_root(Path::new("d:")));
        assert!(!is_windows_drive_root(Path::new(r"C:\Users")));
        assert!(!is_windows_drive_root(Path::new("/")));
    }

    // -----------------------------------------------------------------------------------------
    // MOVE / COPY never lose an existing destination or source data.

    use std::sync::atomic::AtomicUsize;

    /// [`TransferOps`] with injected failures.
    #[derive(Default)]
    struct Faults {
        /// Renames from these paths fail like a file another program holds open.
        locked: Vec<PathBuf>,
        /// Renames from these paths report another volume (forces the copy path).
        other_volume: Vec<PathBuf>,
        /// The copy of the n-th file (0-based) fails like a full disk.
        fail_copy: Option<usize>,
        copies: AtomicUsize,
    }

    impl TransferOps for Faults {
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            if self.other_volume.iter().any(|p| p == from) {
                return Err(io::Error::from(io::ErrorKind::CrossesDevices));
            }
            if self.locked.iter().any(|p| p == from) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "in use by another program",
                ));
            }
            std::fs::rename(from, to)
        }

        fn copy_file(&self, from: &Path, to: &Path) -> io::Result<()> {
            let n = self.copies.fetch_add(1, Ordering::SeqCst);
            if self.fail_copy == Some(n) {
                // Leave a partial file behind, like a copy that ran out of space.
                std::fs::write(to, b"partial")?;
                return Err(io::Error::other("no space left on device"));
            }
            std::fs::copy(from, to).map(drop)
        }
    }

    struct Tree {
        root: PathBuf,
        canon: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "wsm-dav-transfer-{}",
                wsm_integration::random_token_hex(8).unwrap()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let canon = std::fs::canonicalize(&root).unwrap();
            Self { root, canon }
        }

        fn p(&self, rel: &str) -> PathBuf {
            rel.split('/').fold(self.root.clone(), |p, s| p.join(s))
        }

        fn write(&self, rel: &str, data: &str) {
            let p = self.p(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, data).unwrap();
        }

        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.p(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
        }

        fn exists(&self, rel: &str) -> bool {
            std::fs::symlink_metadata(self.p(rel)).is_ok()
        }

        /// No staging or set-aside entries anywhere in the tree.
        fn assert_no_temp(&self) {
            fn walk(d: &Path) {
                for e in std::fs::read_dir(d).unwrap() {
                    let e = e.unwrap();
                    let name = e.file_name().to_string_lossy().into_owned();
                    assert!(!safe_fs::is_temp_name(&name), "left behind: {}", e.path().display());
                    if e.file_type().unwrap().is_dir() {
                        walk(&e.path());
                    }
                }
            }
            walk(&self.root);
        }

        fn run(
            &self,
            ops: &Faults,
            src: &str,
            dst: &str,
            mode: Mode,
            overwrite: bool,
        ) -> io::Result<Transferred> {
            transfer(
                ops,
                &self.p(src),
                &self.p(dst),
                mode,
                overwrite,
                (&self.root, &self.canon),
            )
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn finder_safe_save_replaces_the_file_atomically() {
        let t = Tree::new();
        t.write("doc.txt", "old");
        t.write(".doc.txt.sb-1234", "new");
        let done = t
            .run(&Faults::default(), ".doc.txt.sb-1234", "doc.txt", Mode::Move, true)
            .unwrap();
        assert!(done.replaced && done.left_behind.is_empty());
        assert_eq!(t.read("doc.txt"), "new");
        assert!(!t.exists(".doc.txt.sb-1234"));
        t.assert_no_temp();
    }

    #[test]
    fn failed_rename_keeps_the_replaced_file() {
        let t = Tree::new();
        t.write("a.txt", "source");
        t.write("b.txt", "destination");
        let ops = Faults {
            locked: vec![t.p("a.txt")],
            ..Default::default()
        };
        assert!(t.run(&ops, "a.txt", "b.txt", Mode::Move, true).is_err());
        assert_eq!(t.read("a.txt"), "source");
        assert_eq!(t.read("b.txt"), "destination");
        t.assert_no_temp();
    }

    #[test]
    fn failed_rename_puts_the_replaced_folder_back() {
        let t = Tree::new();
        t.write("new/a.txt", "a");
        t.write("old/keep.txt", "precious");
        t.write("old/deep/er.txt", "also precious");
        let ops = Faults {
            locked: vec![t.p("new")],
            ..Default::default()
        };
        assert!(t.run(&ops, "new", "old", Mode::Move, true).is_err());
        assert_eq!(t.read("old/keep.txt"), "precious");
        assert_eq!(t.read("old/deep/er.txt"), "also precious");
        assert_eq!(t.read("new/a.txt"), "a");
        t.assert_no_temp();

        // A file over a folder and a folder over a file go through the same swap.
        t.write("f.txt", "file");
        let ops = Faults {
            locked: vec![t.p("f.txt")],
            ..Default::default()
        };
        assert!(t.run(&ops, "f.txt", "old", Mode::Move, true).is_err());
        assert_eq!(t.read("old/keep.txt"), "precious");
        t.assert_no_temp();
    }

    #[test]
    fn destination_that_cannot_be_set_aside_stays() {
        let t = Tree::new();
        t.write("new/a.txt", "a");
        t.write("old/keep.txt", "precious");
        let ops = Faults {
            locked: vec![t.p("old")],
            ..Default::default()
        };
        assert!(t.run(&ops, "new", "old", Mode::Move, true).is_err());
        assert_eq!(t.read("old/keep.txt"), "precious");
        assert_eq!(t.read("new/a.txt"), "a");
        t.assert_no_temp();
    }

    #[test]
    fn replacing_moves_succeed_and_clean_up() {
        let t = Tree::new();
        t.write("new/a.txt", "a");
        t.write("old/keep.txt", "gone");
        let done = t.run(&Faults::default(), "new", "old", Mode::Move, true).unwrap();
        assert!(done.replaced);
        assert_eq!(t.read("old/a.txt"), "a");
        assert!(!t.exists("old/keep.txt") && !t.exists("new"));
        t.write("f.txt", "file");
        t.run(&Faults::default(), "f.txt", "old", Mode::Move, true).unwrap();
        assert_eq!(t.read("old"), "file");
        t.write("d/x.txt", "x");
        t.run(&Faults::default(), "d", "old", Mode::Move, true).unwrap();
        assert_eq!(t.read("old/x.txt"), "x");
        t.assert_no_temp();
    }

    #[test]
    fn overwrite_f_never_touches_the_destination() {
        let t = Tree::new();
        t.write("a.txt", "a");
        t.write("b.txt", "b");
        for mode in [Mode::Move, Mode::Copy { shallow: false }] {
            let e = t.run(&Faults::default(), "a.txt", "b.txt", mode, false).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        }
        assert_eq!((t.read("a.txt"), t.read("b.txt")), ("a".into(), "b".into()));
    }

    #[test]
    fn failed_copy_keeps_the_replaced_destination() {
        let t = Tree::new();
        for i in 0..4 {
            t.write(&format!("src/f{i}.txt"), "new");
        }
        t.write("dst/keep.txt", "precious");
        let ops = Faults {
            fail_copy: Some(2),
            ..Default::default()
        };
        let mode = Mode::Copy { shallow: false };
        assert!(t.run(&ops, "src", "dst", mode, true).is_err());
        assert_eq!(t.read("dst/keep.txt"), "precious");
        assert!(!t.exists("dst/f0.txt"));
        t.assert_no_temp();

        // A file copy over a file, too.
        t.write("one.txt", "new");
        t.write("two.txt", "precious");
        let ops = Faults {
            fail_copy: Some(0),
            ..Default::default()
        };
        assert!(t.run(&ops, "one.txt", "two.txt", mode, true).is_err());
        assert_eq!(t.read("two.txt"), "precious");
        t.assert_no_temp();

        // And it replaces once it works.
        let done = t.run(&Faults::default(), "src", "dst", mode, true).unwrap();
        assert!(done.replaced);
        assert_eq!(t.read("dst/f3.txt"), "new");
        assert!(!t.exists("dst/keep.txt"));
        assert_eq!(t.read("src/f0.txt"), "new");
        t.assert_no_temp();
    }

    #[test]
    fn failed_cross_volume_move_keeps_source_and_destination() {
        let t = Tree::new();
        for i in 0..3 {
            t.write(&format!("src/f{i}.txt"), "data");
        }
        t.write("dst/keep.txt", "precious");
        let ops = Faults {
            other_volume: vec![t.p("src")],
            fail_copy: Some(1),
            ..Default::default()
        };
        assert!(t.run(&ops, "src", "dst", Mode::Move, true).is_err());
        assert_eq!(t.read("dst/keep.txt"), "precious");
        for i in 0..3 {
            assert_eq!(t.read(&format!("src/f{i}.txt")), "data");
        }
        // Without an existing destination, no partial tree appears under its name either.
        let ops = Faults {
            other_volume: vec![t.p("src")],
            fail_copy: Some(1),
            ..Default::default()
        };
        assert!(t.run(&ops, "src", "fresh", Mode::Move, true).is_err());
        assert!(!t.exists("fresh"));
        t.assert_no_temp();
    }

    #[test]
    fn cross_volume_move_replaces_and_removes_the_source() {
        let t = Tree::new();
        t.write("src/a.txt", "a");
        t.write("src/sub/b.txt", "b");
        t.write("src/.hidden", "real host file, not Finder litter");
        t.write("dst/old.txt", "old");
        let ops = Faults {
            other_volume: vec![t.p("src")],
            ..Default::default()
        };
        let done = t.run(&ops, "src", "dst", Mode::Move, true).unwrap();
        assert!(done.replaced && done.left_behind.is_empty(), "{done:?}");
        assert_eq!(t.read("dst/a.txt"), "a");
        assert_eq!(t.read("dst/sub/b.txt"), "b");
        assert_eq!(t.read("dst/.hidden"), "real host file, not Finder litter");
        assert!(!t.exists("dst/old.txt"));
        assert!(!t.exists("src"));
        t.assert_no_temp();

        // A single file.
        t.write("x.txt", "x");
        let ops = Faults {
            other_volume: vec![t.p("x.txt")],
            ..Default::default()
        };
        let done = t.run(&ops, "x.txt", "y.txt", Mode::Move, true).unwrap();
        assert!(!done.replaced);
        assert_eq!(t.read("y.txt"), "x");
        assert!(!t.exists("x.txt"));
    }

    #[test]
    fn cross_volume_move_leaves_uncopyable_members_at_the_source() {
        let t = Tree::new();
        let outside = Tree::new();
        outside.write("secret.txt", "outside the root");
        t.write("shared/target.txt", "inside the root");
        t.write("src/a.txt", "a");
        t.write("src/sub/b.txt", "b");
        t.write("src/sub/c.txt", "c");
        if !super::super::tests::make_dir_link(&t.p("src/sub/escape"), &outside.root)
            || !super::super::tests::make_dir_link(&t.p("src/inner"), &t.p("shared"))
        {
            eprintln!("skipped: cannot create directory links here");
            return;
        }
        let ops = Faults {
            other_volume: vec![t.p("src")],
            ..Default::default()
        };
        let done = t.run(&ops, "src", "dst", Mode::Move, true).unwrap();
        let rel: Vec<_> = done.left_behind.iter().map(|(p, c)| (p.clone(), *c)).collect();
        assert_eq!(
            rel,
            vec![(Path::new("sub").join("escape"), StatusCode::FORBIDDEN)]
        );
        // Everything copied moved; the link that leaves the root stays, with its folders.
        assert_eq!(t.read("dst/a.txt"), "a");
        assert_eq!(t.read("dst/sub/b.txt"), "b");
        assert!(!t.exists("dst/sub/escape"));
        assert!(!t.exists("src/a.txt") && !t.exists("src/sub/b.txt"));
        assert!(t.exists("src/sub/escape"));
        assert_eq!(t.read("src/sub/escape/secret.txt"), "outside the root");
        // A link inside the root is copied by content; only the link entry is removed and
        // what it points to stays.
        assert_eq!(t.read("dst/inner/target.txt"), "inside the root");
        assert!(!t.exists("src/inner"));
        assert_eq!(t.read("shared/target.txt"), "inside the root");
        assert_eq!(outside.read("secret.txt"), "outside the root");
        t.assert_no_temp();
    }

    #[test]
    fn copy_skips_litter_and_bridge_temporaries() {
        let t = Tree::new();
        t.write("src/a.txt", "a");
        t.write("src/.DS_Store", "litter");
        t.write("src/.orchard-tmp-put-1-2", "half an upload");
        t.run(&Faults::default(), "src", "dst", Mode::Copy { shallow: false }, true)
            .unwrap();
        assert!(t.exists("dst/a.txt"));
        assert!(!t.exists("dst/.DS_Store"));
        assert!(!t.exists("dst/.orchard-tmp-put-1-2"));
    }
}
