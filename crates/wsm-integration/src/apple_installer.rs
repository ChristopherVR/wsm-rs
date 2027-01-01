//! Apple's full macOS installer (`InstallAssistant.pkg`), downloaded once on the host.
//!
//! Without it, Recovery's installer downloads about 15 GB through the VM's user-mode network,
//! which is several times slower than the host's own connection, on every install. Orchard
//! instead finds the newest full installer for the release in Apple's software update catalog,
//! downloads it on the host over several connections (resumable, every 10 MiB chunk checked
//! against Apple's integrity data), and keeps it for later installs and other instances.
//!
//! Trust: the catalog, integrity data and package all come over HTTPS from Apple's servers
//! (`swscan.apple.com`, `swcdn.apple.com`); the integrity data is a chunklist whose trailer is
//! a SHA-256 of itself (not an RSA signature, unlike Recovery's); and macOS's `installer`
//! checks the package's Apple signature before it installs anything from it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::apple_recovery::{Chunklist, MacOsRelease, read_body_capped};

/// Apple's public software update catalog (the one `softwareupdate --list-full-installers`
/// reads on macOS 15).
pub const CATALOG_URL: &str = "https://swscan.apple.com/content/catalogs/others/index-15-14-13-12-10.16-10.15-10.14-10.13-10.12-10.11-10.10-10.9-mountainlion-lion-snowleopard-leopard.merged-1.sucatalog";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const CATALOG_MAX_BYTES: usize = 64 * 1024 * 1024;
const SMALL_MAX_BYTES: usize = 4 * 1024 * 1024;
const SMALL_TIMEOUT: Duration = Duration::from_secs(60);
/// One chunk (10 MiB for Apple's installers) must arrive within this.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(180);
const CHUNK_ATTEMPTS: u32 = 6;
/// Parallel connections to Apple's CDN.
pub const DEFAULT_CONNECTIONS: usize = 8;

/// A full installer listed in Apple's catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FullInstaller {
    pub product_id: String,
    /// `15.8.3`.
    pub version: String,
    /// `24H241`.
    pub build: String,
    pub url: String,
    pub size: u64,
    pub integrity_url: String,
    pub post_date: String,
}

impl FullInstaller {
    /// File name in the cache.
    pub fn file_name(&self) -> String {
        format!("InstallAssistant-{}-{}.pkg", self.version, self.build)
    }
}

/// A catalog product before its version is known (that needs its `.dist` file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub product_id: String,
    pub url: String,
    pub size: u64,
    pub integrity_url: String,
    pub dist_url: String,
    pub post_date: String,
}

/// `com.apple.pkg.InstallAssistant.macOSSequoia`: how the catalog names each release.
pub fn shared_support_id(release: MacOsRelease) -> &'static str {
    match release {
        MacOsRelease::Tahoe => "com.apple.pkg.InstallAssistant.macOSTahoe",
        MacOsRelease::Sequoia => "com.apple.pkg.InstallAssistant.macOSSequoia",
        MacOsRelease::Sonoma => "com.apple.pkg.InstallAssistant.macOSSonoma",
        MacOsRelease::Ventura => "com.apple.pkg.InstallAssistant.macOSVentura",
        MacOsRelease::Monterey => "com.apple.pkg.InstallAssistant.macOSMonterey",
    }
}

/// Full installers for `release` in a catalog (plist bytes).
pub fn candidates(catalog: &[u8], release: MacOsRelease) -> Result<Vec<Candidate>> {
    let root: plist::Value = plist::from_bytes(catalog).context("Apple's catalog is not a property list")?;
    let products = root
        .as_dictionary()
        .and_then(|d| d.get("Products"))
        .and_then(|p| p.as_dictionary())
        .context("Apple's catalog lists no products")?;
    let want = shared_support_id(release);
    let mut out = Vec::new();
    for (id, p) in products {
        let Some(p) = p.as_dictionary() else { continue };
        let shared = p
            .get("ExtendedMetaInfo")
            .and_then(|e| e.as_dictionary())
            .and_then(|e| e.get("InstallAssistantPackageIdentifiers"))
            .and_then(|e| e.as_dictionary())
            .and_then(|e| e.get("SharedSupport"))
            .and_then(|s| s.as_string());
        if shared != Some(want) {
            continue;
        }
        let Some(pkg) = p.get("Packages").and_then(|v| v.as_array()).and_then(|pk| {
            pk.iter().filter_map(|x| x.as_dictionary()).find(|x| {
                x.get("URL").and_then(|u| u.as_string()).is_some_and(|u| u.ends_with("/InstallAssistant.pkg"))
            })
        }) else {
            continue;
        };
        let s = |k: &str| pkg.get(k).and_then(|v| v.as_string()).map(str::to_string);
        let (Some(url), Some(integrity_url)) = (s("URL"), s("IntegrityDataURL")) else { continue };
        let Some(size) = pkg.get("Size").and_then(|v| v.as_unsigned_integer()) else { continue };
        let Some(dist_url) = p
            .get("Distributions")
            .and_then(|d| d.as_dictionary())
            .and_then(|d| d.get("English").or_else(|| d.get("en")))
            .and_then(|d| d.as_string())
        else {
            continue;
        };
        if !(apple_https(&url) && apple_https(&integrity_url) && apple_https(dist_url)) {
            continue;
        }
        let post_date = p
            .get("PostDate")
            .and_then(|d| d.as_date())
            .map(|d| d.to_xml_format())
            .unwrap_or_default();
        out.push(Candidate {
            product_id: id.clone(),
            url,
            size,
            integrity_url,
            dist_url: dist_url.to_string(),
            post_date,
        });
    }
    Ok(out)
}

/// Only Apple's own HTTPS hosts.
fn apple_https(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|r| r.split('/').next())
        .is_some_and(|host| host == "apple.com" || host.ends_with(".apple.com"))
}

/// `VERSION` and `BUILD` from a product's `.dist` file.
pub fn parse_dist(dist: &str) -> Option<(String, String)> {
    let value = |key: &str| {
        let at = dist.find(&format!("<key>{key}</key>"))?;
        let rest = &dist[at..];
        let start = rest.find("<string>")? + "<string>".len();
        let end = rest[start..].find("</string>")?;
        let v = rest[start..start + end].trim();
        (!v.is_empty() && v.len() < 32 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'))
            .then(|| v.to_string())
    };
    Some((value("VERSION")?, value("BUILD")?))
}

/// Numeric version key: `15.8.3` sorts after `15.8.2` and `15.10` after `15.9`.
fn version_key(v: &str) -> Vec<u32> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// The installer to use: the newest version; among builds of one version, the plain public
/// build (Apple also lists longer-numbered builds for specific new Macs), then the newest.
pub fn pick(mut found: Vec<FullInstaller>) -> Option<FullInstaller> {
    found.sort_by(|a, b| {
        version_key(&a.version)
            .cmp(&version_key(&b.version))
            .then(b.build.len().cmp(&a.build.len()))
            .then(a.post_date.cmp(&b.post_date))
    });
    found.pop()
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent("Orchard (wsm-rs) installer cache")
        .build()?)
}

async fn get_small(client: &reqwest::Client, url: &str, cap: usize) -> Result<Vec<u8>> {
    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("could not reach {url}"))?
        .error_for_status()
        .with_context(|| format!("{url} refused the download"))?;
    read_body_capped(resp, cap, SMALL_TIMEOUT).await
}

/// The newest full installer for `release` in Apple's catalog.
pub async fn latest(release: MacOsRelease) -> Result<FullInstaller> {
    let client = client()?;
    let catalog = get_small(&client, CATALOG_URL, CATALOG_MAX_BYTES)
        .await
        .context("could not read Apple's software update catalog")?;
    let cands = candidates(&catalog, release)?;
    ensure!(!cands.is_empty(), "Apple's catalog has no full installer for {}", release.display_name());
    let mut found = Vec::new();
    for c in cands {
        let Ok(dist) = get_small(&client, &c.dist_url, SMALL_MAX_BYTES).await else { continue };
        let Some((version, build)) = parse_dist(&String::from_utf8_lossy(&dist)) else { continue };
        found.push(FullInstaller {
            product_id: c.product_id,
            version,
            build,
            url: c.url,
            size: c.size,
            integrity_url: c.integrity_url,
            post_date: c.post_date,
        });
    }
    pick(found).with_context(|| format!("could not read the version of any {} installer", release.display_name()))
}

/// Check a package in place against Apple's current catalog. A copied sidecar alone
/// cannot establish the release or certify that a transfer completed intact.
pub async fn verify_local(path: &Path, release: MacOsRelease) -> Result<(PathBuf, u64)> {
    let path = std::path::absolute(path)?;
    let meta = std::fs::metadata(&path).with_context(|| format!("opening {}", path.display()))?;
    ensure!(meta.is_file() && meta.len() > 0, "expected a full InstallAssistant.pkg file");
    let client = client()?;
    let catalog = get_small(&client, CATALOG_URL, CATALOG_MAX_BYTES).await?;
    let mut mismatch = None;
    for candidate in candidates(&catalog, release)?.into_iter().filter(|c| c.size == meta.len()) {
        let raw = get_small(&client, &candidate.integrity_url, SMALL_MAX_BYTES).await?;
        let list = Chunklist::parse(&raw)?;
        ensure!(list.total_size() == candidate.size, "Apple's catalog and chunklist disagree");
        let source = path.clone();
        let result = tokio::task::spawn_blocking(move || {
            verify_reader(std::fs::File::open(source)?, &list)
        }).await?;
        match result {
            Ok(()) => return Ok((path, candidate.size)),
            Err(e) => mismatch = Some(e),
        }
    }
    if let Some(e) = mismatch {
        return Err(e.context("the supplied installer failed verification"));
    }
    bail!("no {} InstallAssistant.pkg of this size in Apple's current catalog", release.display_name())
}

fn verify_reader(source: impl std::io::Read, chunks: &Chunklist) -> Result<()> {
    mismatch(source, chunks)?.map_or(Ok(()), Err)
}

/// Where `source` first differs from what Apple published, if it does. `Err`: it could not be
/// read, which says nothing about its content.
fn mismatch(mut source: impl std::io::Read, chunks: &Chunklist) -> std::io::Result<Option<anyhow::Error>> {
    let mut buffer = vec![0; 1024 * 1024];
    let mut verifier = chunks.verifier();
    loop {
        let n = source.read(&mut buffer)?;
        let checked = if n == 0 { verifier.finish() } else { verifier.update(&buffer[..n]) };
        if n == 0 || checked.is_err() {
            return Ok(checked.err());
        }
    }
}

/// An installer package whose content is not what Apple published.
///
/// Checking for damage only after an installation failed, and never deleting a file the user
/// chose, follow WSM 0.3.0 (`provisioner.cpp`, `discard_damaged_installer`, Apache-2.0, Copyright
/// 2026 mxhm11cr and WSM contributors). This is an independent implementation.
#[derive(Debug)]
pub struct DamagedInstaller {
    path: PathBuf,
    /// What is wrong with it.
    pub reason: String,
    /// Orchard downloaded it into its own cache: [`DamagedInstaller::discard`] may delete it.
    own: bool,
    stamp: Stamp,
}

/// Size and time of a file, to notice that it is another one by now.
type Stamp = (u64, Option<std::time::SystemTime>);

fn stamp(path: &Path) -> std::io::Result<Stamp> {
    std::fs::metadata(path).map(|m| (m.len(), m.modified().ok()))
}

/// Check `pkg` again against Apple's integrity data, after a failure that a damaged package
/// explains. This reads the whole file (about 15 GB). `supplied`: the user named it with
/// `--installer`. `Err` when it cannot be told, for example offline.
pub async fn find_damage(
    pkg: &Path,
    release: MacOsRelease,
    cache_dir: &Path,
    supplied: bool,
) -> Result<Option<DamagedInstaller>> {
    let client = client()?;
    let downloaded = own_download(pkg, cache_dir).filter(|_| !supplied);
    let urls = match &downloaded {
        Some(meta) => vec![meta.installer.integrity_url.clone()],
        None => {
            let size = std::fs::metadata(pkg).with_context(|| format!("opening {}", pkg.display()))?.len();
            let catalog = get_small(&client, CATALOG_URL, CATALOG_MAX_BYTES).await?;
            let same_size = candidates(&catalog, release)?.into_iter().filter(|c| c.size == size);
            same_size.map(|c| c.integrity_url).collect()
        }
    };
    let mut lists = Vec::new();
    for url in urls {
        ensure!(apple_https(&url), "{url} is not on Apple's servers");
        lists.push(Chunklist::parse(&get_small(&client, &url, SMALL_MAX_BYTES).await?)?);
    }
    let (pkg, cache_dir) = (pkg.to_path_buf(), cache_dir.to_path_buf());
    tokio::task::spawn_blocking(move || compare(&pkg, &lists, &cache_dir, supplied)).await?
}

/// [`find_damage`] with Apple's integrity data at hand: `pkg` is fine when it matches one of
/// `lists`. Blocking.
pub fn compare(pkg: &Path, lists: &[Chunklist], cache_dir: &Path, supplied: bool) -> Result<Option<DamagedInstaller>> {
    let before = stamp(pkg)?;
    let mut reason = None;
    for list in lists {
        match mismatch(std::fs::File::open(pkg)?, list)? {
            None => return Ok(None),
            Some(e) => reason = Some(format!("{e:#}")),
        }
    }
    let reason = reason.context("Apple's catalog has no installer to compare it with")?;
    ensure!(stamp(pkg)? == before, "{} changed while it was checked", pkg.display());
    Ok(Some(DamagedInstaller {
        path: pkg.to_path_buf(),
        reason,
        own: !supplied && own_download(pkg, cache_dir).is_some(),
        stamp: before,
    }))
}

impl DamagedInstaller {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether Orchard downloaded it. Otherwise it is the user's file, and stays as it is.
    pub fn is_own(&self) -> bool {
        self.own
    }

    /// Delete the package and the files next to it, so that the next install downloads it again.
    /// The description goes first: without it, [`cached`] no longer offers the package even if the
    /// package itself cannot be deleted yet (on Windows, while QEMU has it open).
    pub fn discard(&self) -> Result<()> {
        ensure!(self.own, "{} is not Orchard's own download", self.path.display());
        ensure!(
            sole_file(&self.path) && stamp(&self.path)? == self.stamp,
            "{} is another file by now",
            self.path.display()
        );
        let with = |end: &str| {
            let mut name = self.path.clone().into_os_string();
            name.push(end);
            PathBuf::from(name)
        };
        for file in [sidecar(&self.path), with(".part"), with(".done"), self.path.clone()] {
            match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(e).with_context(|| format!("could not delete {}", file.display()));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// The description of `pkg` when it is a file that [`download`] put into `cache_dir`: in that very
/// folder, under the name it gives, with its description, and under no other name. A link, a copy
/// that somebody placed there, and a file that also has a name elsewhere are the user's.
fn own_download(pkg: &Path, cache_dir: &Path) -> Option<CachedInstaller> {
    let folder = std::fs::canonicalize(pkg.parent()?).ok()?;
    if folder != std::fs::canonicalize(cache_dir).ok()? || !sole_file(pkg) {
        return None;
    }
    let meta: CachedInstaller = serde_json::from_slice(&std::fs::read(sidecar(pkg)).ok()?).ok()?;
    (pkg.file_name()?.to_str()? == meta.installer.file_name()).then_some(meta)
}

/// Whether `path` is a regular file, no link, and the only name of its content.
fn sole_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) && names_of(path).is_ok_and(|n| n == 1)
}

/// How many names (hard links) a file has.
#[cfg(unix)]
fn names_of(path: &Path) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).map(|m| m.nlink())
}

/// How many names (hard links) a file has.
#[cfg(windows)]
fn names_of(path: &Path) -> std::io::Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let file = std::fs::File::open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for the whole call, and `info` is a valid buffer.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }?;
    Ok(u64::from(info.nNumberOfLinks))
}

/// Metadata kept next to a complete cached installer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedInstaller {
    pub release: MacOsRelease,
    pub installer: FullInstaller,
}

fn sidecar(pkg: &Path) -> PathBuf {
    pkg.with_extension("json")
}

/// Complete installers in `dir` for `release`, newest first. Only packages whose metadata was
/// written after verification count; the size is checked again.
pub fn cached(dir: &Path, release: MacOsRelease) -> Vec<(PathBuf, CachedInstaller)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(PathBuf, CachedInstaller)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "pkg"))
        .filter_map(|p| {
            let meta: CachedInstaller = serde_json::from_slice(&std::fs::read(sidecar(&p)).ok()?).ok()?;
            let len = std::fs::metadata(&p).ok()?.len();
            (meta.release == release && len == meta.installer.size).then_some((p, meta))
        })
        .collect();
    out.sort_by_cached_key(|(_, meta)| std::cmp::Reverse(version_key(&meta.installer.version)));
    out
}

/// Download `inst` into `dir` (resuming an earlier attempt) and return the package's path.
/// `on_progress(done_bytes, total_bytes)` is called from worker tasks.
pub async fn download(
    inst: &FullInstaller,
    release: MacOsRelease,
    dir: &Path,
    connections: usize,
    on_progress: impl Fn(u64, u64) + Send + Sync + 'static,
) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let final_path = dir.join(inst.file_name());
    if cached(dir, release).iter().any(|(p, _)| *p == final_path) {
        return Ok(final_path);
    }
    let client = client()?;
    let raw = get_small(&client, &inst.integrity_url, SMALL_MAX_BYTES)
        .await
        .context("could not download the installer's integrity data")?;
    let chunklist = Chunklist::parse(&raw).context("the installer's integrity data is not valid")?;
    ensure!(
        chunklist.total_size() == inst.size,
        "the installer's integrity data describes {} bytes, the catalog {}",
        chunklist.total_size(),
        inst.size
    );

    let part = dir.join(format!("{}.part", inst.file_name()));
    let done_path = dir.join(format!("{}.done", inst.file_name()));
    let chunks = chunklist.chunks().to_vec();
    let mut offsets = Vec::with_capacity(chunks.len());
    let mut at = 0u64;
    for c in &chunks {
        offsets.push(at);
        at += u64::from(c.size);
    }

    // Which chunks an earlier attempt finished: one byte per chunk, written after the chunk.
    let mut done = std::fs::read(&done_path).unwrap_or_default();
    if done.len() != chunks.len() || !part.is_file() {
        done = vec![0; chunks.len()];
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&part)
        .with_context(|| format!("could not open {}", part.display()))?;
    file.set_len(inst.size)?;
    std::fs::write(&done_path, &done)?;

    let pending: Vec<usize> = (0..chunks.len()).filter(|&i| done[i] == 0).collect();
    let done_bytes: u64 = (0..chunks.len()).filter(|&i| done[i] != 0).map(|i| u64::from(chunks[i].size)).sum();

    struct Shared {
        file: parking_lot::Mutex<std::fs::File>,
        done: parking_lot::Mutex<(std::fs::File, Vec<u8>)>,
        next: AtomicUsize,
        bytes: AtomicU64,
    }
    let done_file = std::fs::OpenOptions::new().write(true).open(&done_path)?;
    let shared = Arc::new(Shared {
        file: parking_lot::Mutex::new(file),
        done: parking_lot::Mutex::new((done_file, done)),
        next: AtomicUsize::new(0),
        bytes: AtomicU64::new(done_bytes),
    });
    let on_progress = Arc::new(on_progress);
    on_progress(done_bytes, inst.size);

    let pending = Arc::new(pending);
    let chunks = Arc::new(chunks);
    let offsets = Arc::new(offsets);
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..connections.clamp(1, 32) {
        let (client, shared, pending, chunks, offsets, on_progress) = (
            client.clone(),
            Arc::clone(&shared),
            Arc::clone(&pending),
            Arc::clone(&chunks),
            Arc::clone(&offsets),
            Arc::clone(&on_progress),
        );
        let url = inst.url.clone();
        let total = inst.size;
        workers.spawn(async move {
            loop {
                let n = shared.next.fetch_add(1, Ordering::Relaxed);
                let Some(&i) = pending.get(n) else { return Ok::<(), anyhow::Error>(()) };
                let (off, chunk) = (offsets[i], chunks[i]);
                let data = fetch_chunk(&client, &url, off, chunk.size, &chunk.sha256, i, chunks.len()).await?;
                let shared2 = Arc::clone(&shared);
                tokio::task::spawn_blocking(move || -> Result<()> {
                    use std::io::{Seek, SeekFrom, Write};
                    {
                        let mut f = shared2.file.lock();
                        f.seek(SeekFrom::Start(off))?;
                        f.write_all(&data)?;
                    }
                    let mut d = shared2.done.lock();
                    d.1[i] = 1;
                    let (file, bits) = &mut *d;
                    file.seek(SeekFrom::Start(i as u64))?;
                    file.write_all(&bits[i..=i])?;
                    Ok(())
                })
                .await??;
                let now = shared.bytes.fetch_add(u64::from(chunk.size), Ordering::Relaxed) + u64::from(chunk.size);
                on_progress(now, total);
            }
        });
    }
    let mut first_err = None;
    while let Some(r) = workers.join_next().await {
        let r = r.map_err(anyhow::Error::from).and_then(|r| r);
        if let Err(e) = r
            && first_err.is_none()
        {
            // Stop handing out work; the other workers finish their chunk and return.
            shared.next.store(usize::MAX / 2, Ordering::Relaxed);
            first_err = Some(e);
        }
    }
    if let Some(e) = first_err {
        return Err(e.context("the installer download stopped; run the command again to resume it"));
    }
    {
        let d = shared.done.lock();
        ensure!(d.1.iter().all(|&b| b != 0), "the installer download is incomplete");
        shared.file.lock().sync_all()?;
    }
    drop(shared);
    std::fs::rename(&part, &final_path)
        .with_context(|| format!("could not move the installer to {}", final_path.display()))?;
    let _ = std::fs::remove_file(&done_path);
    std::fs::write(
        sidecar(&final_path),
        serde_json::to_vec_pretty(&CachedInstaller { release, installer: inst.clone() })?,
    )?;
    // Older builds of the same release are no longer needed.
    for (p, _) in cached(dir, release) {
        if p != final_path {
            let _ = std::fs::remove_file(&p);
            let _ = std::fs::remove_file(sidecar(&p));
        }
    }
    Ok(final_path)
}

async fn fetch_chunk(
    client: &reqwest::Client,
    url: &str,
    off: u64,
    size: u32,
    sha256: &[u8; 32],
    index: usize,
    count: usize,
) -> Result<Vec<u8>> {
    let mut last = None;
    for attempt in 0..CHUNK_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2u64.pow(attempt.min(5)))).await;
        }
        let r = async {
            let resp = client
                .get(url)
                .header(reqwest::header::RANGE, format!("bytes={off}-{}", off + u64::from(size) - 1))
                .send()
                .await?
                .error_for_status()?;
            ensure!(
                resp.status() == reqwest::StatusCode::PARTIAL_CONTENT,
                "Apple's server ignored the byte range (status {})",
                resp.status()
            );
            let data = read_body_capped(resp, size as usize, CHUNK_TIMEOUT).await?;
            ensure!(data.len() == size as usize, "chunk {} arrived short ({} of {size} bytes)", index + 1, data.len());
            let data = tokio::task::spawn_blocking(move || {
                let d: [u8; 32] = Sha256::digest(&data).into();
                (d, data)
            })
            .await?;
            if data.0 != *sha256 {
                bail!("chunk {} of {count} failed SHA-256 verification", index + 1);
            }
            Ok(data.1)
        };
        match tokio::time::timeout(CHUNK_TIMEOUT, r).await {
            Ok(Ok(data)) => return Ok(data),
            Ok(Err(e)) => last = Some(e),
            Err(_) => last = Some(anyhow::anyhow!("chunk {} took over {}s", index + 1, CHUNK_TIMEOUT.as_secs())),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("chunk {} failed", index + 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Vec<u8> {
        let product = |shared: &str, url: &str, date: &str| {
            format!(
                "<dict><key>PostDate</key><date>{date}</date>\
<key>ExtendedMetaInfo</key><dict><key>InstallAssistantPackageIdentifiers</key><dict><key>SharedSupport</key><string>{shared}</string></dict></dict>\
<key>Packages</key><array><dict><key>URL</key><string>{url}/BuildManifest.plist</string><key>Size</key><integer>1</integer></dict>\
<dict><key>URL</key><string>{url}/InstallAssistant.pkg</string><key>Size</key><integer>15667278673</integer>\
<key>IntegrityDataURL</key><string>{url}/InstallAssistant.pkg.integrityDataV1</string></dict></array>\
<key>Distributions</key><dict><key>English</key><string>{url}/x.English.dist</string></dict></dict>"
            )
        };
        format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>Products</key><dict>\
<key>142-1</key>{}<key>142-2</key>{}<key>142-3</key>{}<key>142-4</key><dict/></dict></dict></plist>",
            product("com.apple.pkg.InstallAssistant.macOSSequoia", "https://swcdn.apple.com/a", "2026-11-16T19:32:30Z"),
            product("com.apple.pkg.InstallAssistant.macOSTahoe", "https://swcdn.apple.com/b", "2026-11-16T19:34:02Z"),
            product("com.apple.pkg.InstallAssistant.macOSSequoia", "https://evil.example/c", "2026-11-17T00:00:00Z"),
        )
        .into_bytes()
    }

    #[test]
    fn catalog_lists_the_release_from_apple_only() {
        let c = candidates(&catalog(), MacOsRelease::Sequoia).unwrap();
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].product_id, "142-1");
        assert_eq!(c[0].size, 15_667_278_673);
        assert_eq!(c[0].url, "https://swcdn.apple.com/a/InstallAssistant.pkg");
        assert_eq!(c[0].integrity_url, "https://swcdn.apple.com/a/InstallAssistant.pkg.integrityDataV1");
        assert_eq!(c[0].dist_url, "https://swcdn.apple.com/a/x.English.dist");
        assert_eq!(candidates(&catalog(), MacOsRelease::Tahoe).unwrap()[0].product_id, "142-2");
        assert!(candidates(&catalog(), MacOsRelease::Sonoma).unwrap().is_empty());
        assert!(!apple_https("https://apple.com.evil.example/x"));
        assert!(!apple_https("http://swcdn.apple.com/x"));
    }

    #[test]
    fn dist_version_and_build() {
        let d = "<dict>\n<key>BUILD</key>\n<string>24H241</string>\n<key>VERSION</key>\n<string>15.8.3</string>\n</dict>";
        assert_eq!(parse_dist(d), Some(("15.8.3".into(), "24H241".into())));
        assert_eq!(parse_dist("<key>VERSION</key><string>15;rm</string><key>BUILD</key><string>x</string>"), None);
    }

    #[test]
    fn picks_newest_public_build() {
        let i = |v: &str, b: &str, d: &str| FullInstaller {
            product_id: b.into(),
            version: v.into(),
            build: b.into(),
            url: String::new(),
            size: 1,
            integrity_url: String::new(),
            post_date: d.into(),
        };
        let p = pick(vec![
            i("15.9", "24J1", "1"),
            i("15.10", "24K8125", "3"),
            i("15.10", "24K123", "2"),
            i("15.8.3", "24H241", "4"),
        ])
        .unwrap();
        assert_eq!(p.build, "24K123");
        assert!(pick(Vec::new()).is_none());
    }

    #[test]
    fn digest_only_chunklists_parse_and_are_not_apple_signed() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"CNKL");
        raw.extend_from_slice(&36u32.to_le_bytes());
        raw.extend_from_slice(&[1, 1, 2, 0]);
        raw.extend_from_slice(&2u64.to_le_bytes());
        raw.extend_from_slice(&36u64.to_le_bytes());
        raw.extend_from_slice(&(36u64 + 72).to_le_bytes());
        for (size, data) in [(4u32, b"abcd".as_slice()), (2, b"ef")] {
            raw.extend_from_slice(&size.to_le_bytes());
            raw.extend_from_slice(&Sha256::digest(data));
        }
        let digest = Sha256::digest(&raw);
        raw.extend_from_slice(&digest);
        let c = Chunklist::parse(&raw).unwrap();
        assert_eq!(c.total_size(), 6);
        verify_reader(&b"abcdef"[..], &c).unwrap();
        for bad in [b"abcde".as_slice(), b"abcdex", b"abcdefg"] {
            assert!(verify_reader(bad, &c).is_err());
        }
        assert!(c.verify_apple_signature().is_err());
        let mut v = c.verifier();
        v.update(b"abcdef").unwrap();
        v.finish().unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        assert!(Chunklist::parse(&raw).is_err(), "a wrong digest is refused");
    }

    #[test]
    fn cache_needs_metadata_and_full_size() {
        let dir = std::env::temp_dir().join(format!("wsm-inst-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let inst = FullInstaller {
            product_id: "142-1".into(),
            version: "15.8.3".into(),
            build: "24H241".into(),
            url: String::new(),
            size: 5,
            integrity_url: String::new(),
            post_date: String::new(),
        };
        let p = dir.join(inst.file_name());
        std::fs::write(&p, b"12345").unwrap();
        assert!(cached(&dir, MacOsRelease::Sequoia).is_empty(), "no metadata: not verified");
        let meta = CachedInstaller { release: MacOsRelease::Sequoia, installer: inst };
        std::fs::write(sidecar(&p), serde_json::to_vec(&meta).unwrap()).unwrap();
        assert_eq!(cached(&dir, MacOsRelease::Sequoia).len(), 1);
        assert!(cached(&dir, MacOsRelease::Tahoe).is_empty());
        std::fs::write(&p, b"1234").unwrap();
        assert!(cached(&dir, MacOsRelease::Sequoia).is_empty(), "wrong size");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Integrity data in Apple's format for `data`, in chunks of 4 bytes.
    fn chunklist(data: &[u8]) -> Chunklist {
        let chunks: Vec<&[u8]> = data.chunks(4).collect();
        let mut raw = b"CNKL".to_vec();
        raw.extend_from_slice(&36u32.to_le_bytes());
        raw.extend_from_slice(&[1, 1, 2, 0]);
        raw.extend_from_slice(&(chunks.len() as u64).to_le_bytes());
        raw.extend_from_slice(&36u64.to_le_bytes());
        raw.extend_from_slice(&(36 + 36 * chunks.len() as u64).to_le_bytes());
        for c in chunks {
            raw.extend_from_slice(&(c.len() as u32).to_le_bytes());
            raw.extend_from_slice(&Sha256::digest(c));
        }
        let digest = Sha256::digest(&raw);
        raw.extend_from_slice(&digest);
        Chunklist::parse(&raw).unwrap()
    }

    const GOOD: &[u8] = b"InstallAssistant";
    const BAD: &[u8] = b"InstallAsXistant";

    /// A cache folder with one download of Orchard's that holds `content`, and the package's path.
    fn cache_with(name: &str, content: &[u8]) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("wsm-inst-damage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("cache");
        std::fs::create_dir_all(&dir).unwrap();
        let installer = FullInstaller {
            product_id: "142-1".into(),
            version: "15.8.3".into(),
            build: "24H241".into(),
            url: String::new(),
            size: GOOD.len() as u64,
            integrity_url: String::new(),
            post_date: String::new(),
        };
        let pkg = dir.join(installer.file_name());
        std::fs::write(&pkg, content).unwrap();
        let meta = CachedInstaller { release: MacOsRelease::Sequoia, installer };
        std::fs::write(sidecar(&pkg), serde_json::to_vec(&meta).unwrap()).unwrap();
        (root, pkg)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }

    #[test]
    fn a_damaged_download_is_deleted_with_its_files() {
        let (root, pkg) = cache_with("own", BAD);
        let dir = pkg.parent().unwrap();
        for other in ["InstallAssistant-15.8.3-24H241.pkg.part", "InstallAssistant-15.8.3-24H241.pkg.done", "keep.txt"] {
            std::fs::write(dir.join(other), b"x").unwrap();
        }
        // It has the right size, so the cache offers it.
        assert_eq!(cached(dir, MacOsRelease::Sequoia).len(), 1);
        let d = compare(&pkg, &[chunklist(GOOD)], dir, false).unwrap().expect("damaged");
        assert!(d.is_own() && d.path() == pkg && d.reason.contains("chunk 3 of 4"), "{d:?}");
        assert!(pkg.exists(), "only discard() deletes");
        d.discard().unwrap();
        assert_eq!(names(dir), ["keep.txt"]);
        assert!(cached(dir, MacOsRelease::Sequoia).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_intact_or_unknown_package_is_not_damaged() {
        let (root, pkg) = cache_with("intact", GOOD);
        let dir = pkg.parent().unwrap();
        assert!(compare(&pkg, &[chunklist(GOOD)], dir, false).unwrap().is_none());
        // Two products of the same size: one match is enough.
        assert!(compare(&pkg, &[chunklist(BAD), chunklist(GOOD)], dir, false).unwrap().is_none());
        // Nothing to compare with, or no file: not known, which is not "damaged".
        assert!(compare(&pkg, &[], dir, false).is_err());
        assert!(compare(&dir.join("gone.pkg"), &[chunklist(GOOD)], dir, false).is_err());
        assert_eq!(names(dir).len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Whatever way the user's own package takes to get here, it stays as it is.
    #[test]
    fn a_users_damaged_package_is_never_deleted() {
        let list = [chunklist(GOOD)];
        let kept = |pkg: &Path, dir: &Path, supplied: bool, what: &str| {
            let before = names(dir);
            let d = compare(pkg, &list, dir, supplied).unwrap().expect(what);
            assert!(!d.is_own(), "{what}");
            assert!(d.discard().is_err(), "{what}");
            assert_eq!(std::fs::read(pkg).unwrap(), BAD, "{what}");
            assert_eq!(names(dir), before, "{what}");
        };
        let (root, pkg) = cache_with("user", BAD);
        let dir = pkg.parent().unwrap().to_path_buf();
        kept(&pkg, &dir, true, "named with --installer, although in the cache");

        // Outside the cache, also with a description next to it.
        let elsewhere = root.join("Downloads");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let mine = elsewhere.join(pkg.file_name().unwrap());
        std::fs::copy(&pkg, &mine).unwrap();
        std::fs::copy(sidecar(&pkg), sidecar(&mine)).unwrap();
        kept(&mine, &dir, false, "another folder");
        kept(&dir.join("..").join("Downloads").join(pkg.file_name().unwrap()), &dir, false, "a path through the cache");

        // In the cache, but not put there by Orchard.
        let copied = dir.join("InstallAssistant-mine.pkg");
        std::fs::copy(&mine, &copied).unwrap();
        kept(&copied, &dir, false, "no description");
        std::fs::copy(sidecar(&pkg), sidecar(&copied)).unwrap();
        kept(&copied, &dir, false, "a description of another file");

        // The cached name is a hard link to the user's file.
        std::fs::remove_file(&pkg).unwrap();
        std::fs::hard_link(&mine, &pkg).unwrap();
        kept(&pkg, &dir, false, "a hard link in the cache");
        kept(&mine, &dir, false, "the other name of that file");

        // ... or a symbolic link (on Windows this needs Developer Mode).
        std::fs::remove_file(&pkg).unwrap();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&mine, &pkg).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&mine, &pkg).is_ok();
        if linked {
            kept(&pkg, &dir, false, "a symbolic link in the cache");
        }
        assert_eq!(std::fs::read(&mine).unwrap(), BAD);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_package_replaced_after_the_check_is_kept() {
        let (root, pkg) = cache_with("replaced", BAD);
        let dir = pkg.parent().unwrap();
        let d = compare(&pkg, &[chunklist(GOOD)], dir, false).unwrap().unwrap();
        // Another `wsm install-os` downloaded it again in the meantime.
        std::fs::write(&pkg, GOOD).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(60);
        std::fs::File::options().write(true).open(&pkg).unwrap().set_modified(later).unwrap();
        assert!(d.discard().is_err());
        assert_eq!(cached(dir, MacOsRelease::Sequoia).len(), 1);
        assert_eq!(std::fs::read(&pkg).unwrap(), GOOD);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Live: `cargo test -p wsm-integration latest_sequoia -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn latest_sequoia_from_apple() {
        let i = latest(MacOsRelease::Sequoia).await.unwrap();
        println!("{i:?}");
        assert!(i.version.starts_with("15."));
        assert!(i.size > 10_000_000_000);
    }

    /// Live, with Apple's catalog and integrity data, and an empty file of the right size (it needs
    /// that much free space): `cargo test -p wsm-integration damage_from_apple -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn finds_damage_from_apple() {
        let installer = latest(MacOsRelease::Sequoia).await.unwrap();
        let (root, old) = cache_with("live", BAD);
        let dir = old.parent().unwrap();
        let pkg = dir.join(installer.file_name());
        std::fs::File::create(&pkg).unwrap().set_len(installer.size).unwrap();
        // The user's: compared with the catalog's packages of that size, and kept.
        let d = find_damage(&pkg, MacOsRelease::Sequoia, dir, true).await.unwrap().expect("damaged");
        assert!(!d.is_own() && d.discard().is_err() && pkg.exists());
        // Orchard's: compared with the integrity data of its description, and deleted.
        let meta = CachedInstaller { release: MacOsRelease::Sequoia, installer };
        std::fs::write(sidecar(&pkg), serde_json::to_vec(&meta).unwrap()).unwrap();
        let d = find_damage(&pkg, MacOsRelease::Sequoia, dir, false).await.unwrap().expect("damaged");
        d.discard().unwrap();
        assert!(!pkg.exists() && !sidecar(&pkg).exists() && old.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
