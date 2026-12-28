//! Ready-built reims-vgpu releases (<https://github.com/steelbrain/reims-vgpu/releases>), and
//! whether a reims-vgpu build can encode low-latency H.264.
//!
//! A release archive holds the QEMU, the device ROM and the macOS kexts built from one commit,
//! so the host and guest halves always match. Orchard only takes a release that contains
//! [`LOW_LATENCY_COMMIT`]: apps that stream the screen (ChatGPT Skydive, video calls) open a
//! low-latency encoder and give up without one. The archive is checked against the SHA-256
//! GitHub records for it before anything is unpacked.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::apple_recovery::read_body_capped;

const API: &str = "https://api.github.com/repos/steelbrain/reims-vgpu";
/// Every asset must come from here.
const DOWNLOADS: &str = "https://github.com/steelbrain/reims-vgpu/releases/download/";
/// "Key the low-latency H.264 pair by release and check its block": the first commit that
/// offers the encoder on every macOS 26 build instead of one.
const LOW_LATENCY_COMMIT: &str = "135f26cb25d2f04766c8acfeb14244d011f53751";
/// Text only builds with the low-latency encoder hold: a log line of the macOS video driver
/// (inside `RgfxGate.kext`), and an error of the host's encoder (inside QEMU). Both have been there
/// since [`LOW_LATENCY_COMMIT`] and still are in the release of 2026-12-28, which dropped the
/// host's text Orchard looked for before.
const GUEST_MARKER: &[u8] = b"names no bitstream buffer";
const HOST_MARKER: &[u8] = b"interactive H.264 requires display order";

const MAX_JSON_BYTES: usize = 8 << 20;
const MAX_ARCHIVE_BYTES: u64 = 2 << 30;
const STALL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    /// `sha256:<hex>`, computed by GitHub when the file was uploaded.
    #[serde(default)]
    pub digest: Option<String>,
    pub browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    /// The commit the release was built from.
    pub target_commitish: String,
    #[serde(default)]
    pub draft: bool,
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Comparison {
    status: String,
}

fn asset_suffix() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok("-windows-x86_64.zip"),
        ("linux", "x86_64") => Ok("-linux-x86_64.tar.gz"),
        (os, arch) => bail!("reims-vgpu has no release for {os} on {arch}"),
    }
}

impl Release {
    fn asset(&self, suffix: &str) -> Option<&Asset> {
        self.assets
            .iter()
            .find(|a| a.name.starts_with("reims-vgpu-") && a.name.ends_with(suffix))
    }
}

impl Asset {
    /// The expected SHA-256, or an error for an asset Orchard must not use.
    fn checked_sha256(&self) -> Result<&str> {
        ensure!(is_plain_name(&self.name), "unsafe file name in the release: {}", self.name);
        ensure!(self.browser_download_url.starts_with(DOWNLOADS), "{} is not on reims-vgpu's release page", self.name);
        ensure!(self.size > 0 && self.size <= MAX_ARCHIVE_BYTES, "{} has an unexpected size", self.name);
        self.digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .with_context(|| format!("GitHub lists no SHA-256 for {}", self.name))
    }
}

fn is_plain_name(name: &str) -> bool {
    !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// The newest weekly release and the newest nightly with an archive for this host, in the
/// order to try them (`nightly`: that one first). An older release of either kind cannot hold a commit its newest lacks.
fn newest_of_each_kind(mut releases: Vec<Release>, suffix: &str, nightly_first: bool) -> Vec<Release> {
    releases.retain(|r| !r.draft && r.asset(suffix).is_some());
    releases.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    let weekly = releases.iter().find(|r| !r.prerelease).cloned();
    let nightly = releases.into_iter().find(|r| r.prerelease);
    let mut order: Vec<_> = weekly.into_iter().chain(nightly).collect();
    if nightly_first {
        order.reverse();
    }
    order
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .user_agent("Orchard (wsm-rs)")
        .build()?)
}

async fn get_json<T: serde::de::DeserializeOwned>(client: &reqwest::Client, url: &str) -> Result<T> {
    let resp = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .context("could not reach GitHub")?
        .error_for_status()
        .context("GitHub refused the request (it limits how often one address may ask; try again in an hour)")?;
    let body = read_body_capped(resp, MAX_JSON_BYTES, STALL).await?;
    serde_json::from_slice(&body).with_context(|| format!("unexpected reply from {url}"))
}

/// The release to install and its archive for this host: the newest weekly release if it has
/// the low-latency encoder, else the newest nightly that does. `nightly` asks for that one first.
pub async fn find(nightly: bool) -> Result<(Release, Asset)> {
    let suffix = asset_suffix()?;
    let client = client()?;
    let releases: Vec<Release> = get_json(&client, &format!("{API}/releases?per_page=30")).await?;
    for release in newest_of_each_kind(releases, suffix, nightly) {
        let commit = &release.target_commitish;
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        // Page 2 leaves out the changed files, which can be megabytes.
        let url = format!("{API}/compare/{LOW_LATENCY_COMMIT}...{commit}?per_page=1&page=2");
        let cmp: Comparison = get_json(&client, &url).await?;
        if matches!(cmp.status.as_str(), "ahead" | "identical")
            && let Some(asset) = release.asset(suffix).cloned()
        {
            return Ok((release, asset));
        }
    }
    bail!("reims-vgpu has no ready-built release with the low-latency encoder for this PC at the moment")
}

/// Download `asset`, check it and unpack it into `dir`, which is emptied first. Returns the
/// folder that holds `qemu`, `firmware` and `guest`.
pub async fn fetch(asset: &Asset, dir: &Path, on_progress: impl Fn(u64, u64)) -> Result<PathBuf> {
    let want = asset.checked_sha256()?.to_ascii_lowercase();
    if dir.exists() {
        std::fs::remove_dir_all(dir).with_context(|| format!("could not clear {}", dir.display()))?;
    }
    std::fs::create_dir_all(dir)?;
    let archive = dir.join(&asset.name);
    let resp = client()?.get(&asset.browser_download_url).send().await?.error_for_status()?;
    let mut file = tokio::fs::File::create(&archive).await?;
    let (mut hash, mut done) = (Sha256::new(), 0u64);
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = tokio::time::timeout(STALL, stream.next())
        .await
        .context("the download stalled")?
    {
        let chunk = chunk?;
        done += chunk.len() as u64;
        ensure!(done <= asset.size, "{} is larger than GitHub lists it", asset.name);
        hash.update(&chunk);
        file.write_all(&chunk).await?;
        on_progress(done, asset.size);
    }
    file.flush().await?;
    drop(file);
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        let _ = std::fs::remove_file(&archive);
        bail!("{} is damaged (SHA-256 {got}, expected {want})", asset.name);
    }
    let out = dir.join("unpacked");
    let from = archive.clone();
    tokio::task::spawn_blocking(move || unpack(&from, &out)).await?
}

fn unpack(archive: &Path, out: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(out)?;
    if archive.extension().is_some_and(|e| e == "zip") {
        zip::ZipArchive::new(std::fs::File::open(archive)?)?.extract(out)?;
    } else {
        let status = std::process::Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(out)
            .status()
            .context("could not run tar")?;
        ensure!(status.success(), "tar could not unpack {}", archive.display());
    }
    std::fs::remove_file(archive)?;
    let root = std::fs::read_dir(out)?
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|p| p.join("qemu").is_dir() && p.join("guest").is_dir())
        .context("the release archive does not hold qemu and guest folders")?;
    Ok(root)
}

/// Whether the reims-vgpu made of the QEMU in `qemu` (the folder holding `bin`) and the kexts
/// in `kexts` offers macOS a low-latency H.264 encoder. Both halves must have it. It came
/// for NVIDIA GPUs first, and for AMD and Intel later, which this does not tell apart.
pub fn has_low_latency_encoder(qemu: &Path, kexts: &Path) -> bool {
    let guest = kexts.join("RgfxGate.kext").join("Contents").join("MacOS").join("RgfxGate");
    if !file_contains(&guest, GUEST_MARKER).unwrap_or(false) {
        return false;
    }
    let exe = if cfg!(windows) { "qemu-system-x86_64.exe" } else { "qemu-system-x86_64" };
    file_contains(&qemu.join("bin").join(exe), HOST_MARKER).unwrap_or(false)
}

fn file_contains(path: &Path, needle: &[u8]) -> std::io::Result<bool> {
    const BLOCK: usize = 1 << 20;
    let mut file = std::fs::File::open(path)?;
    let mut buf: Vec<u8> = Vec::with_capacity(BLOCK + needle.len());
    loop {
        let n = file.by_ref().take(BLOCK as u64).read_to_end(&mut buf)?;
        if buf.windows(needle.len()).any(|w| w == needle) {
            return Ok(true);
        }
        if n == 0 {
            return Ok(false);
        }
        // A match may span two blocks.
        let keep = buf.len().min(needle.len() - 1);
        buf.drain(..buf.len() - keep);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool, at: &str, asset: &str) -> Release {
        Release {
            tag_name: tag.into(),
            target_commitish: "a".repeat(40),
            draft: false,
            prerelease,
            published_at: Some(at.into()),
            assets: vec![Asset {
                name: asset.into(),
                size: 10,
                digest: Some(format!("sha256:{}", "0".repeat(64))),
                browser_download_url: format!("{DOWNLOADS}{tag}/{asset}"),
            }],
        }
    }

    #[test]
    fn tries_the_newest_weekly_release_then_the_newest_nightly() {
        let zip = "reims-vgpu-x-windows-x86_64.zip";
        let mut draft = release("draft", false, "2026-12-30T00:00:00Z", zip);
        draft.draft = true;
        let releases = vec![
                release("weekly-old", false, "2026-12-07T08:00:00Z", zip),
                release("nightly-old", true, "2026-12-16T08:00:00Z", zip),
                release("nightly-new", true, "2026-12-17T08:00:00Z", zip),
                release("weekly-new", false, "2026-12-14T08:00:00Z", zip),
                release("mac-only", true, "2026-12-18T08:00:00Z", "reims-vgpu-x-macos-arm64.tar.gz"),
                draft,
            ];
        for (nightly, want) in [(false, ["weekly-new", "nightly-new"]), (true, ["nightly-new", "weekly-new"])] {
            let got = newest_of_each_kind(releases.clone(), "-windows-x86_64.zip", nightly);
            let tags: Vec<_> = got.iter().map(|r| r.tag_name.as_str()).collect();
            assert_eq!(tags, want);
        }
    }

    #[test]
    fn refuses_assets_without_a_hash_or_from_elsewhere() {
        let good = release("t", true, "x", "reims-vgpu-x-windows-x86_64.zip").assets.remove(0);
        assert!(good.checked_sha256().is_ok());
        assert!(Asset { digest: None, ..good.clone() }.checked_sha256().is_err());
        assert!(Asset { digest: Some("sha256:12".into()), ..good.clone() }.checked_sha256().is_err());
        assert!(Asset { name: "../x.zip".into(), ..good.clone() }.checked_sha256().is_err());
        assert!(
            Asset { browser_download_url: "https://example.com/x.zip".into(), ..good }.checked_sha256().is_err()
        );
    }

    #[test]
    fn finds_text_across_block_boundaries() {
        let path = std::env::temp_dir().join(format!("wsm-reims-marker-{}", std::process::id()));
        for at in [0, (1 << 20) - 5, 1 << 20, (2 << 20) + 7] {
            let mut data = vec![0u8; at];
            data.extend_from_slice(GUEST_MARKER);
            std::fs::write(&path, &data).unwrap();
            assert!(file_contains(&path, GUEST_MARKER).unwrap(), "at {at}");
            assert!(!file_contains(&path, HOST_MARKER).unwrap());
        }
        let _ = std::fs::remove_file(&path);
    }

    /// `REIMS_BUNDLE=<unpacked release> cargo test -p wsm-integration reims_bundle -- --ignored`.
    #[test]
    #[ignore = "needs an unpacked reims-vgpu release"]
    fn reims_bundle_has_the_encoder() {
        let root = PathBuf::from(std::env::var_os("REIMS_BUNDLE").expect("REIMS_BUNDLE"));
        let want = std::env::var("REIMS_EXPECT").as_deref() != Ok("no");
        assert_eq!(has_low_latency_encoder(&root.join("qemu"), &root.join("guest").join("prebuilt")), want);
    }

    /// Live: the release GitHub offers now.
    #[tokio::test]
    #[ignore = "network"]
    async fn finds_a_release_on_github() {
        let (release, asset) = find(false).await.unwrap();
        println!("{} {} {:?}", release.tag_name, asset.name, asset.digest);
        asset.checked_sha256().unwrap();
    }
}
