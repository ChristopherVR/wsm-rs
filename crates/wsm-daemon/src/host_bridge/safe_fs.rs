//! Host file writes that never destroy what they replace before the new data is complete.
//!
//! - PUT streams the body into a temporary file next to the target and only replaces the target
//!   once the whole body has arrived, so an aborted upload (macOS `webdavfs` writes every save
//!   back as one PUT) leaves the original untouched. A target without content has nothing to
//!   protect: a small body is received whole and then written straight into it.
//! - MOVE and COPY stage their result under a temporary name, and set an existing destination
//!   aside instead of deleting it first (see `webdav::transfer`).
//!
//! Temporary entries start with [`TEMP_PREFIX`] and are never listed to macOS.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use http_body_util::BodyExt;
use hyper::body::Incoming;

/// Name prefix of the bridge's own temporary entries.
pub(super) const TEMP_PREFIX: &str = ".orchard-tmp-";

/// True for a temporary entry of the bridge (hidden from PROPFIND, never copied by COPY).
pub(super) fn is_temp_name(name: &str) -> bool {
    name.starts_with(TEMP_PREFIX)
}

/// Bodies up to this size are held in memory when the target has no content yet.
const DIRECT_WRITE_MAX: u64 = 4 << 20;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn candidate(dir: &Path, kind: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(
        "{TEMP_PREFIX}{kind}-{:x}-{n:x}",
        std::process::id()
    ))
}

/// A name for a new temporary entry in `dir` that does not exist right now. Blocking.
pub(super) fn temp_path(dir: &Path, kind: &str) -> PathBuf {
    loop {
        let p = candidate(dir, kind);
        if std::fs::symlink_metadata(&p).is_err() {
            return p;
        }
    }
}

/// The file a write to `path` lands in: the target of a symlink (already confined to its root
/// by the caller), otherwise `path` itself. Replacing the link with a plain file would break it.
fn write_target(path: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path),
        _ => Ok(path.to_path_buf()),
    }
}

/// Stream a request body into `path`. The existing file (if any) is replaced only after the
/// whole body is on disk; until then it keeps its old content. Returns bytes written.
pub(super) async fn write_body_atomic(body: Incoming, path: &Path) -> io::Result<u64> {
    write_stream_atomic(body.map_err(io::Error::other), path).await
}

/// [`write_body_atomic`] for any body (tests feed a failing one).
pub(super) async fn write_stream_atomic<B>(body: B, path: &Path) -> io::Result<u64>
where
    B: hyper::body::Body<Data = bytes::Bytes, Error = io::Error> + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let owned = path.to_path_buf();
    let target = tokio::task::spawn_blocking(move || write_target(&owned))
        .await
        .map_err(io::Error::other)??;
    let old_len = match tokio::fs::metadata(&target).await {
        Ok(m) if m.is_dir() => return Err(io::Error::from(io::ErrorKind::IsADirectory)),
        Ok(m) => Some(m.len()),
        Err(_) => None,
    };
    let existed = old_len.is_some();
    let has_content = old_len.is_some_and(|len| len > 0);

    // macOS saves a new file as an empty PUT and then one with the content. A temporary file and
    // a flush for each made copying small files several times slower.
    if !has_content && body.size_hint().exact().is_some_and(|len| len <= DIRECT_WRITE_MAX) {
        let data = body.collect().await?.to_bytes();
        return tokio::task::spawn_blocking(move || {
            if !write_into_empty(&target, existed, &data)? {
                write_bytes_atomic(&target, &data)?;
            }
            Ok(data.len() as u64)
        })
        .await
        .map_err(io::Error::other)?;
    }

    let dir = target
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .to_path_buf();
    let (tmp, file) = loop {
        let tmp = candidate(&dir, "put");
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .await
        {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            // A writable file in a folder that does not allow creating files: the only way to
            // save is in place, as before.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && existed => {
                tracing::debug!(
                    "host bridge: no temporary file next to {} ({e}), writing in place",
                    target.display()
                );
                return write_in_place(body, &target).await;
            }
            Err(e) => return Err(e),
        }
    };
    let streamed = async {
        let mut out = tokio::io::BufWriter::with_capacity(256 * 1024, file);
        let total = copy_body(body, &mut out).await?;
        out.flush().await?;
        let file = out.into_inner();
        if has_content {
            // The old content is about to go away: make the new content durable first.
            file.sync_data().await?;
        }
        drop(file.into_std().await);
        Ok::<_, io::Error>(total)
    }
    .await;
    let total = match streamed {
        Ok(n) => n,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
    };
    tokio::task::spawn_blocking(move || install_file(&tmp, &target, existed))
        .await
        .map_err(io::Error::other)??;
    Ok(total)
}

/// Write `data` straight into `target`, which does not exist or is empty. Returns false, with
/// nothing changed, when it cannot be opened that way or got content in the meantime. On a failed
/// write the target is as it was. Blocking.
fn write_into_empty(target: &Path, existed: bool, data: &[u8]) -> io::Result<bool> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    let Ok(mut file) = options.write(true).create_new(!existed).open(target) else {
        return Ok(false);
    };
    if file.metadata()?.len() > 0 {
        return Ok(false);
    }
    if let Err(e) = file.write_all(data) {
        let _ = file.set_len(0);
        drop(file);
        if !existed {
            let _ = std::fs::remove_file(target);
        }
        return Err(e);
    }
    Ok(true)
}

async fn copy_body<B, W>(mut body: B, out: &mut W) -> io::Result<u64>
where
    B: hyper::body::Body<Data = bytes::Bytes, Error = io::Error> + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let mut total = 0u64;
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame?.into_data() {
            out.write_all(&data).await?;
            total += data.len() as u64;
        }
    }
    Ok(total)
}

/// The pre-staging write (truncate, then stream). Only for files whose folder refuses new files.
async fn write_in_place<B>(body: B, path: &Path) -> io::Result<u64>
where
    B: hyper::body::Body<Data = bytes::Bytes, Error = io::Error> + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let file = tokio::fs::File::create(path).await?;
    let mut out = tokio::io::BufWriter::with_capacity(256 * 1024, file);
    let total = copy_body(body, &mut out).await?;
    out.flush().await?;
    Ok(total)
}

/// Write `data` to `path` the same way as [`write_body_atomic`]. Blocking.
pub(super) fn write_bytes_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let target = write_target(path)?;
    let existed = match std::fs::metadata(&target) {
        Ok(m) if m.is_dir() => return Err(io::Error::from(io::ErrorKind::IsADirectory)),
        Ok(_) => true,
        Err(_) => false,
    };
    let dir = target
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let (tmp, mut file) = loop {
        let tmp = candidate(dir, "put");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let written = file
        .write_all(data)
        .and_then(|()| if existed { file.sync_data() } else { Ok(()) });
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    install_file(&tmp, &target, existed)
}

/// Put the complete temporary file `tmp` in place of `target`. Consumes `tmp`: on success it is
/// gone, on a failure that left `target` untouched it is removed, and if an in-place fallback
/// failed half way it is kept (it then holds the only complete copy of the new data). Blocking.
fn install_file(tmp: &Path, target: &Path, existed: bool) -> io::Result<()> {
    if existed {
        // Keep the original's attributes, permissions and creation time, as an in-place save did.
        #[cfg(unix)]
        if let Ok(m) = std::fs::metadata(target) {
            let _ = std::fs::set_permissions(tmp, m.permissions());
        }
        #[cfg(windows)]
        if replace_file(target, tmp).is_ok() {
            return Ok(());
        }
    }
    // A file replaces a file atomically on both Linux (rename(2)) and Windows (std uses
    // MoveFileExW / FileRenameInfo with replace-existing semantics).
    let renamed = match std::fs::rename(tmp, target) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if !existed {
        let _ = std::fs::remove_file(tmp);
        return Err(renamed);
    }
    // The target cannot be replaced (on Windows: another program holds it open without delete
    // sharing). The new data is complete on disk now, so copy it over the old content.
    tracing::debug!(
        "host bridge: replacing {} failed ({renamed}), copying in place",
        target.display()
    );
    match copy_in_place(tmp, target) {
        Ok(()) => {
            let _ = std::fs::remove_file(tmp);
            Ok(())
        }
        Err(CopyInPlace::Untouched(e)) => {
            tracing::debug!(
                "host bridge: {} cannot be written either: {e}",
                target.display()
            );
            let _ = std::fs::remove_file(tmp);
            Err(renamed)
        }
        Err(CopyInPlace::Partial(e)) => {
            tracing::warn!(
                "host bridge: writing {} failed half way ({e}); the complete upload is kept in {}",
                target.display(),
                tmp.display()
            );
            Err(e)
        }
    }
}

enum CopyInPlace {
    /// The target was not opened for writing: it still holds its old content.
    Untouched(io::Error),
    /// The target was truncated and only partly rewritten.
    Partial(io::Error),
}

fn copy_in_place(from: &Path, to: &Path) -> Result<(), CopyInPlace> {
    let mut src = std::fs::File::open(from).map_err(CopyInPlace::Untouched)?;
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(to)
        .map_err(CopyInPlace::Untouched)?;
    io::copy(&mut src, &mut dst)
        .and_then(|_| dst.sync_data())
        .map_err(CopyInPlace::Partial)
}

/// `ReplaceFileW`: swaps in the new content while keeping the replaced file's attributes,
/// ACL, alternate data streams and creation time (what Windows applications use for safe saves).
#[cfg(windows)]
fn replace_file(target: &Path, replacement: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        REPLACEFILE_IGNORE_ACL_ERRORS, REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW,
    };
    use windows::core::PCWSTR;
    let wide = |p: &Path| {
        p.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<u16>>()
    };
    let (t, r) = (wide(target), wide(replacement));
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call; no backup
    // file, exclude or reserved pointers are passed.
    unsafe {
        ReplaceFileW(
            PCWSTR(t.as_ptr()),
            PCWSTR(r.as_ptr()),
            PCWSTR::null(),
            REPLACEFILE_IGNORE_MERGE_ERRORS | REPLACEFILE_IGNORE_ACL_ERRORS,
            None,
            None,
        )
    }
    .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "wsm-safe-fs-{}",
            wsm_integration::random_token_hex(8).unwrap()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// A body that yields `chunks` and then fails (a client that disconnects mid-upload).
    fn aborted_body(
        chunks: &[&'static [u8]],
    ) -> impl hyper::body::Body<Data = bytes::Bytes, Error = io::Error> + Unpin {
        let mut items: Vec<io::Result<hyper::body::Frame<bytes::Bytes>>> = chunks
            .iter()
            .map(|c| Ok(hyper::body::Frame::data(bytes::Bytes::from_static(c))))
            .collect();
        items.push(Err(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "client went away",
        )));
        http_body_util::StreamBody::new(futures::stream::iter(items))
    }

    fn ok_body(
        data: &'static [u8],
    ) -> impl hyper::body::Body<Data = bytes::Bytes, Error = io::Error> + Unpin {
        http_body_util::Full::new(bytes::Bytes::from_static(data)).map_err(|n| match n {})
    }

    #[tokio::test]
    async fn aborted_put_keeps_the_original() {
        let d = scratch();
        let f = d.join("doc.txt");
        std::fs::write(&f, b"original content").unwrap();
        let err = write_stream_atomic(aborted_body(&[b"new ", b"partial"]), &f)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
        assert_eq!(std::fs::read(&f).unwrap(), b"original content");
        assert_eq!(entries(&d), ["doc.txt"], "temporary file left behind");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn aborted_put_of_a_new_file_leaves_nothing() {
        let d = scratch();
        let f = d.join("new.txt");
        assert!(
            write_stream_atomic(aborted_body(&[b"x"]), &f)
                .await
                .is_err()
        );
        assert!(entries(&d).is_empty(), "{:?}", entries(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Announces its full length, like a PUT with a Content-Length, and then fails or not.
    struct Announced<B>(B, u64);

    impl<B: hyper::body::Body + Unpin> hyper::body::Body for Announced<B> {
        type Data = B::Data;
        type Error = B::Error;
        fn poll_frame(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<hyper::body::Frame<B::Data>, B::Error>>> {
            std::pin::Pin::new(&mut self.0).poll_frame(cx)
        }
        fn size_hint(&self) -> hyper::body::SizeHint {
            hyper::body::SizeHint::with_exact(self.1)
        }
    }

    #[tokio::test]
    async fn small_put_goes_straight_into_a_file_without_content() {
        let d = scratch();
        let f = d.join("new.txt");
        // How macOS saves a new file.
        assert_eq!(write_stream_atomic(ok_body(b""), &f).await.unwrap(), 0);
        assert_eq!(std::fs::read(&f).unwrap(), b"");
        assert_eq!(write_stream_atomic(ok_body(b"content"), &f).await.unwrap(), 7);
        assert_eq!(std::fs::read(&f).unwrap(), b"content");

        // An upload that breaks off changes nothing, whether the file was empty, new or neither.
        for (name, old) in [("empty.txt", Some(&b""[..])), ("none.txt", None), ("full.txt", Some(b"old"))] {
            let f = d.join(name);
            if let Some(old) = old {
                std::fs::write(&f, old).unwrap();
            }
            let body = Announced(aborted_body(&[b"part"]), 100);
            assert!(write_stream_atomic(body, &f).await.is_err());
            assert_eq!(std::fs::read(&f).ok().as_deref(), old, "{name}");
        }
        assert_eq!(entries(&d), ["empty.txt", "full.txt", "new.txt"]);

        // Too large for memory: through the temporary file, with the same result.
        let big: &'static [u8] = vec![7; DIRECT_WRITE_MAX as usize + 1].leak();
        write_stream_atomic(ok_body(big), &d.join("empty.txt")).await.unwrap();
        assert!(std::fs::read(d.join("empty.txt")).unwrap() == big);
        assert_eq!(entries(&d), ["empty.txt", "full.txt", "new.txt"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn content_that_appeared_meanwhile_is_not_overwritten_directly() {
        let d = scratch();
        let f = d.join("raced.txt");
        std::fs::write(&f, b"someone else's").unwrap();
        assert!(!write_into_empty(&f, true, b"mine").unwrap());
        assert!(!write_into_empty(&f, false, b"mine").unwrap());
        assert_eq!(std::fs::read(&f).unwrap(), b"someone else's");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn put_replaces_and_creates() {
        let d = scratch();
        let f = d.join("doc.txt");
        assert_eq!(write_stream_atomic(ok_body(b"one"), &f).await.unwrap(), 3);
        assert_eq!(std::fs::read(&f).unwrap(), b"one");
        std::fs::write(&f, b"a much longer original").unwrap();
        assert_eq!(write_stream_atomic(ok_body(b"two"), &f).await.unwrap(), 3);
        assert_eq!(std::fs::read(&f).unwrap(), b"two");
        assert_eq!(entries(&d), ["doc.txt"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn put_onto_a_directory_is_refused() {
        let d = scratch();
        std::fs::create_dir(d.join("sub")).unwrap();
        assert!(
            write_stream_atomic(ok_body(b"x"), &d.join("sub"))
                .await
                .is_err()
        );
        assert_eq!(entries(&d), ["sub"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn put_keeps_permissions_and_writes_through_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let d = scratch();
        let f = d.join("script.sh");
        std::fs::write(&f, b"old").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o750)).unwrap();
        write_stream_atomic(ok_body(b"new"), &f).await.unwrap();
        let mode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);

        std::os::unix::fs::symlink(&f, d.join("link.sh")).unwrap();
        write_stream_atomic(ok_body(b"via link"), &d.join("link.sh"))
            .await
            .unwrap();
        assert!(
            std::fs::symlink_metadata(d.join("link.sh"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&f).unwrap(), b"via link");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Another program holds the file open without delete sharing (Excel, many editors): it
    /// cannot be renamed over, so the complete upload is copied into it instead.
    #[cfg(windows)]
    #[tokio::test]
    async fn put_over_a_file_open_without_delete_sharing() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        let d = scratch();
        let f = d.join("open.txt");
        std::fs::write(&f, b"original").unwrap();
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&f)
            .unwrap();
        write_stream_atomic(ok_body(b"updated"), &f).await.unwrap();
        drop(holder);
        assert_eq!(std::fs::read(&f).unwrap(), b"updated");
        assert_eq!(entries(&d), ["open.txt"]);

        // Opened without write sharing: nothing can be written, and the original survives.
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&f)
            .unwrap();
        assert!(write_stream_atomic(ok_body(b"lost?"), &f).await.is_err());
        drop(holder);
        assert_eq!(std::fs::read(&f).unwrap(), b"updated");
        assert_eq!(entries(&d), ["open.txt"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bytes_atomic() {
        let d = scratch();
        let f = d.join("x.bin");
        write_bytes_atomic(&f, b"first").unwrap();
        write_bytes_atomic(&f, b"second").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"second");
        assert_eq!(entries(&d), ["x.bin"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn temp_names_are_hidden_and_unique() {
        let d = scratch();
        let a = temp_path(&d, "put");
        std::fs::write(&a, b"").unwrap();
        let b = temp_path(&d, "put");
        assert_ne!(a, b);
        for p in [&a, &b] {
            let name = p.file_name().unwrap().to_str().unwrap();
            assert!(is_temp_name(name), "{name}");
            assert!(super::super::valid_segment(name), "{name}");
        }
        assert!(!is_temp_name("orchard-tmp-x"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
