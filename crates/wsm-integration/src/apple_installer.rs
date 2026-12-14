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

fn verify_reader(mut source: impl std::io::Read, chunks: &Chunklist) -> Result<()> {
    let mut buffer = vec![0; 1024 * 1024];
    let mut verifier = chunks.verifier();
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            return verifier.finish();
        }
        verifier.update(&buffer[..n])?;
    }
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
    out.sort_by(|a, b| version_key(&b.1.installer.version).cmp(&version_key(&a.1.installer.version)));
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

    /// Live: `cargo test -p wsm-integration latest_sequoia -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn latest_sequoia_from_apple() {
        let i = latest(MacOsRelease::Sequoia).await.unwrap();
        println!("{i:?}");
        assert!(i.version.starts_with("15."));
        assert!(i.size > 10_000_000_000);
    }
}
