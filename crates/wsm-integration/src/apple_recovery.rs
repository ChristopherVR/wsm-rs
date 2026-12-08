use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use futures::StreamExt;
use reqwest::header::{COOKIE, HeaderMap, HeaderValue, USER_AGENT};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

const OS_RECOVERY_BASE_URL: &str = "http://osrecovery.apple.com/";
const OS_RECOVERY_PAYLOAD_URL: &str =
    "http://osrecovery.apple.com/InstallationPayload/RecoveryImage";
const APPLE_USER_AGENT: &str = "InternetRecovery/1.0";

/// Supported official macOS releases resolvable directly from Apple's recovery servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MacOsRelease {
    Tahoe,
    Sequoia,
    Sonoma,
    Ventura,
    Monterey,
}

impl MacOsRelease {
    pub fn parse(name: &str) -> Result<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "tahoe" | "26" => Ok(Self::Tahoe),
            "sequoia" | "15" => Ok(Self::Sequoia),
            "sonoma" | "14" => Ok(Self::Sonoma),
            "ventura" | "13" => Ok(Self::Ventura),
            "monterey" | "12" => Ok(Self::Monterey),
            other => bail!(
                "unsupported macOS release '{other}'. Choose one of: tahoe, sequoia, sonoma, ventura, monterey"
            ),
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Tahoe => "macOS 26 Tahoe",
            Self::Sequoia => "macOS 15 Sequoia",
            Self::Sonoma => "macOS 14 Sonoma",
            Self::Ventura => "macOS 13 Ventura",
            Self::Monterey => "macOS 12 Monterey",
        }
    }

    /// Official Apple Board ID and MLB values for Apple's public `osrecovery.apple.com` endpoint.
    pub fn recovery_identifiers(self) -> (&'static str, &'static str) {
        match self {
            Self::Tahoe => ("Mac-CFF7D910A743CAAF", "00000000000000000"),
            Self::Sequoia => ("Mac-7BA5B2D9E42DDD94", "00000000000000000"),
            Self::Sonoma => ("Mac-827FAC58A8FDFA22", "00000000000000000"),
            Self::Ventura => ("Mac-4B682C642B45593E", "00000000000000000"),
            Self::Monterey => ("Mac-E43C1C25D4880AD6", "00000000000000000"),
        }
    }
}

/// Resolved Apple CDN URLs and hashes for a macOS Recovery BaseSystem image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryImageManifest {
    pub release: MacOsRelease,
    pub board_id: String,
    pub image_url: String,
    pub image_hash: String,
    pub chunklist_url: String,
    pub chunklist_hash: String,
    pub asset_token: String,
    pub chunklist_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadedRecoveryAssets {
    pub dmg_path: PathBuf,
    pub chunklist_path: PathBuf,
    pub dmg_bytes: u64,
    pub manifest: RecoveryImageManifest,
}

/// Resolve an official macOS `BaseSystem.dmg` and `.chunklist` manifest directly from
/// Apple's `osrecovery.apple.com` servers (same protocol used by `macrecovery.py`).
pub async fn resolve_apple_recovery_image(release: MacOsRelease) -> Result<RecoveryImageManifest> {
    let (board_id, mlb) = release.recovery_identifiers();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;

    // Step 1: Acquire recovery session cookie
    let init_resp = client
        .get(OS_RECOVERY_BASE_URL)
        .header(USER_AGENT, APPLE_USER_AGENT)
        .send()
        .await
        .context("failed to contact osrecovery.apple.com")?;

    let session_cookie = init_resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|raw| {
            raw.split(';')
                .next()
                .filter(|kv| kv.starts_with("session="))
                .map(String::from)
        })
        .context("osrecovery.apple.com did not return a recovery session cookie")?;

    // Step 2: Request RecoveryImage payload manifest
    let cid = generate_hex_token(16);
    let k = generate_hex_token(64);
    let fg = generate_hex_token(64);

    let body = format!(
        "cid={cid}\nsn={mlb}\nbid={board_id}\nk={k}\nfg={fg}\nos=default\n"
    );

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(APPLE_USER_AGENT));
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&session_cookie).context("invalid session cookie header")?,
    );
    headers.insert(
        reqwest::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain"),
    );

    let payload_resp = client
        .post(OS_RECOVERY_PAYLOAD_URL)
        .headers(headers)
        .body(body)
        .send()
        .await
        .context("failed to query Apple RecoveryImage endpoint")?;

    if !payload_resp.status().is_success() {
        bail!(
            "Apple RecoveryImage request failed with HTTP {}",
            payload_resp.status()
        );
    }

    let text = payload_resp.text().await?;
    parse_recovery_manifest(release, board_id, &text)
}

/// Download `BaseSystem.dmg` and `BaseSystem.chunklist` into `dest_dir` with progress callback.
pub async fn download_recovery_assets<F>(
    manifest: &RecoveryImageManifest,
    dest_dir: &Path,
    mut on_progress: F,
) -> Result<DownloadedRecoveryAssets>
where
    F: FnMut(u64, Option<u64>),
{
    tokio::fs::create_dir_all(dest_dir).await?;
    let dmg_path = dest_dir.join("BaseSystem.dmg");
    let chunklist_path = dest_dir.join("BaseSystem.chunklist");

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()?;

    let image_cookie = format!("AssetToken={}", manifest.asset_token);
    let chunklist_token = if manifest.chunklist_token.is_empty() {
        &manifest.asset_token
    } else {
        &manifest.chunklist_token
    };
    let chunklist_cookie = format!("AssetToken={chunklist_token}");

    // Download chunklist first (small file) using Apple's CT (chunklist token)
    let cl_bytes = client
        .get(&manifest.chunklist_url)
        .header(USER_AGENT, APPLE_USER_AGENT)
        .header(COOKIE, &chunklist_cookie)
        .send()
        .await
        .context("failed to download BaseSystem.chunklist")?
        .error_for_status()?
        .bytes()
        .await?;
    tokio::fs::write(&chunklist_path, &cl_bytes).await?;

    // Stream BaseSystem.dmg to disk using Apple's AT (asset token)
    let resp = client
        .get(&manifest.image_url)
        .header(USER_AGENT, APPLE_USER_AGENT)
        .header(COOKIE, &image_cookie)
        .send()
        .await
        .context("failed to download BaseSystem.dmg")?
        .error_for_status()?;

    let total_size = resp.content_length();
    let mut file = tokio::fs::File::create(&dmg_path).await?;
    let mut stream = resp.bytes_stream();
    let mut downloaded = 0u64;

    while let Some(chunk) = stream.next().await {
        let data = chunk?;
        file.write_all(&data).await?;
        downloaded += data.len() as u64;
        on_progress(downloaded, total_size);
    }
    file.flush().await?;

    Ok(DownloadedRecoveryAssets {
        dmg_path,
        chunklist_path,
        dmg_bytes: downloaded,
        manifest: manifest.clone(),
    })
}

pub fn parse_recovery_manifest(
    release: MacOsRelease,
    board_id: &str,
    raw: &str,
) -> Result<RecoveryImageManifest> {
    let mut image_url = None;
    let mut image_hash = None;
    let mut chunklist_url = None;
    let mut chunklist_hash = None;
    let mut asset_token = None;
    let mut chunklist_token = None;

    for line in raw.lines() {
        if let Some((key, val)) = line.split_once(':') {
            let key = key.trim();
            let val = val.trim().to_string();
            match key {
                "AU" => image_url = Some(val),
                "AH" => image_hash = Some(val),
                "CU" => chunklist_url = Some(val),
                "CH" => chunklist_hash = Some(val),
                "AT" => asset_token = Some(val),
                "CT" => chunklist_token = Some(val),
                _ => {}
            }
        }
    }

    Ok(RecoveryImageManifest {
        release,
        board_id: board_id.to_string(),
        image_url: image_url.context("missing AU (image URL) in Apple recovery response")?,
        image_hash: image_hash.unwrap_or_default(),
        chunklist_url: chunklist_url
            .context("missing CU (chunklist URL) in Apple recovery response")?,
        chunklist_hash: chunklist_hash.unwrap_or_default(),
        asset_token: asset_token.unwrap_or_default(),
        chunklist_token: chunklist_token.unwrap_or_default(),
    })
}

fn generate_hex_token(len: usize) -> String {
    let mut out = String::with_capacity(len);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0xCAFE_BABE_1234_5678);
    let mut state = (seed as u64) ^ 0x9E37_79B9_7F4A_7C15;
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push(HEX[(state as usize) & 0xF] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_apple_recovery_response_fields() {
        let sample = "\
AT: token123
AU: http://oscdn.apple.com/content/downloads/BaseSystem.dmg
AH: deadbeef
CU: http://oscdn.apple.com/content/downloads/BaseSystem.chunklist
CH: cafebabe
";
        let manifest =
            parse_recovery_manifest(MacOsRelease::Sequoia, "Mac-7BA5B2D9E42DDD94", sample).unwrap();
        assert_eq!(manifest.asset_token, "token123");
        assert!(manifest.image_url.ends_with("BaseSystem.dmg"));
        assert!(manifest.chunklist_url.ends_with("BaseSystem.chunklist"));
    }
}
