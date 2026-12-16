//! The prebuilt orchard-agent placed on a freshly installed macOS.
//!
//! A new macOS has no compiler, so `scripts/orchard-agent.swift` cannot be built there. The
//! release workflow builds it for x86_64 on a GitHub macOS runner and publishes it as the
//! release asset [`AGENT_ASSET_NAME`] with its SHA-256 in `SHA256SUMS.txt`. `wsm install-os`
//! fetches the asset of its own version and checks the hash. `WSM_AGENT_BINARY` names a local
//! binary instead (development builds).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

/// Release asset name of the prebuilt agent.
pub const AGENT_ASSET_NAME: &str = "orchard-agent-macos-x86_64";
/// Where releases are published.
pub const RELEASES_BASE: &str = "https://github.com/ChristopherVR/wsm-rs/releases/download";
/// Environment variable naming a local agent binary to use instead of the release asset.
pub const AGENT_BINARY_ENV: &str = "WSM_AGENT_BINARY";
/// Release asset name of the prebuilt Orchard Audio plug-in (a Mach-O bundle executable).
pub const AUDIO_ASSET_NAME: &str = "orchard-audio-macos-x86_64";
/// Environment variable naming a local Orchard Audio plug-in binary.
pub const AUDIO_BINARY_ENV: &str = "WSM_AUDIO_BINARY";

/// Download URL of release asset `name` for `version` (`0.1.5` or `v0.1.5`).
pub fn release_asset_url(version: &str, name: &str) -> String {
    let v = version.trim_start_matches('v');
    format!("{RELEASES_BASE}/v{v}/{name}")
}

/// The SHA-256 (lower-case hex) listed for `name` in a `sha256sum` style file.
pub fn parse_sha256sums(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether `data` is a Mach-O executable that runs on x86_64 (thin x86_64, or universal with
/// an x86_64 slice).
pub fn is_x86_64_macho(data: &[u8]) -> bool {
    const CPU_X86_64: u32 = 0x0100_0007;
    if data.len() < 8 {
        return false;
    }
    let le = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap_or_default());
    let be = |o: usize| u32::from_be_bytes(data[o..o + 4].try_into().unwrap_or_default());
    match le(0) {
        0xFEED_FACF => le(4) == CPU_X86_64,
        _ if be(0) == 0xCAFE_BABE => {
            let n = be(4) as usize;
            (0..n.min(16)).any(|i| {
                let o = 8 + i * 20;
                data.len() >= o + 4 && be(o) == CPU_X86_64
            })
        }
        _ => false,
    }
}

/// A verified agent binary.
#[derive(Debug, Clone)]
pub struct AgentBinary {
    pub bytes: Vec<u8>,
    pub sha256: String,
    /// `release v0.1.5` or the local path.
    pub origin: String,
}

/// Why no agent binary is available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentUnavailable {
    /// This version has no release (development build) or the release has no agent asset.
    NotPublished(String),
    /// Network or server problem.
    Unreachable(String),
}

impl std::fmt::Display for AgentUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentUnavailable::NotPublished(s) | AgentUnavailable::Unreachable(s) => f.write_str(s),
        }
    }
}

/// Use the local binary named by [`AGENT_BINARY_ENV`], if set.
pub fn agent_from_env() -> Result<Option<AgentBinary>> {
    binary_from_env(AGENT_BINARY_ENV)
}

/// Use the local binary named by environment variable `var`, if set.
pub fn binary_from_env(var: &str) -> Result<Option<AgentBinary>> {
    let Some(path) = std::env::var_os(var) else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    let bytes = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    if !is_x86_64_macho(&bytes) {
        bail!("{} is not an x86_64 macOS binary", path.display());
    }
    Ok(Some(AgentBinary {
        sha256: sha256_hex(&bytes),
        bytes,
        origin: path.display().to_string(),
    }))
}

/// Cached copy for `version` under `cache_dir`, if its hash still matches.
fn cached(cache_dir: &Path, version: &str, name: &str, want: &str) -> Option<Vec<u8>> {
    let bytes = std::fs::read(cache_dir.join(version).join(name)).ok()?;
    (sha256_hex(&bytes) == want).then_some(bytes)
}

/// Fetch the agent published with `version`, checked against the release's `SHA256SUMS.txt`
/// and cached in `cache_dir/<version>/`.
pub async fn fetch_release_agent(
    version: &str,
    cache_dir: &Path,
) -> std::result::Result<AgentBinary, AgentUnavailable> {
    fetch_release_binary(version, cache_dir, AGENT_ASSET_NAME).await
}

/// Fetch the x86_64 macOS binary `name` published with `version`, checked against the
/// release's `SHA256SUMS.txt` and cached in `cache_dir/<version>/`.
pub async fn fetch_release_binary(
    version: &str,
    cache_dir: &Path,
    name: &str,
) -> std::result::Result<AgentBinary, AgentUnavailable> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("orchard-wsm/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| AgentUnavailable::Unreachable(e.to_string()))?;
    let get = |url: String| {
        let client = client.clone();
        async move {
            let resp = client
                .get(&url)
                .send()
                .await
                .map_err(|e| AgentUnavailable::Unreachable(format!("{url}: {e}")))?;
            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Err(AgentUnavailable::NotPublished(format!(
                    "{url} does not exist (a development build, or a release made before this asset)"
                )));
            }
            let resp = resp
                .error_for_status()
                .map_err(|e| AgentUnavailable::Unreachable(e.to_string()))?;
            resp.bytes()
                .await
                .map(|b| b.to_vec())
                .map_err(|e| AgentUnavailable::Unreachable(format!("{url}: {e}")))
        }
    };
    let sums = get(release_asset_url(version, "SHA256SUMS.txt")).await?;
    let sums = String::from_utf8_lossy(&sums);
    let want = parse_sha256sums(&sums, name).ok_or_else(|| {
        AgentUnavailable::NotPublished(format!("release v{version} lists no {name}"))
    })?;
    let bytes = match cached(cache_dir, version, name, &want) {
        Some(b) => b,
        None => {
            let b = get(release_asset_url(version, name)).await?;
            let got = sha256_hex(&b);
            if got != want {
                return Err(AgentUnavailable::Unreachable(format!(
                    "{name} failed its SHA-256 check (got {got}, release lists {want})"
                )));
            }
            let dir = cache_dir.join(version);
            if std::fs::create_dir_all(&dir).is_ok() {
                let _ = std::fs::write(dir.join(name), &b);
            }
            b
        }
    };
    if !is_x86_64_macho(&bytes) {
        return Err(AgentUnavailable::NotPublished(format!(
            "{name} of v{version} is not an x86_64 macOS binary"
        )));
    }
    Ok(AgentBinary {
        bytes,
        sha256: want,
        origin: format!("release v{version}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_release_urls() {
        assert_eq!(
            release_asset_url("0.1.5", AGENT_ASSET_NAME),
            "https://github.com/ChristopherVR/wsm-rs/releases/download/v0.1.5/orchard-agent-macos-x86_64"
        );
        assert_eq!(
            release_asset_url("v0.1.5", "SHA256SUMS.txt"),
            format!("{RELEASES_BASE}/v0.1.5/SHA256SUMS.txt")
        );
    }

    #[test]
    fn finds_the_agent_hash_in_sha256sums() {
        let h = "a".repeat(64);
        let text = format!(
            "{} orchard-windows-x64.zip\n{}  orchard-agent-macos-x86_64\n{} *other\n",
            "b".repeat(64),
            h.to_uppercase(),
            "c".repeat(64)
        );
        assert_eq!(parse_sha256sums(&text, AGENT_ASSET_NAME), Some(h));
        assert_eq!(parse_sha256sums(&text, "other"), Some("c".repeat(64)));
        assert_eq!(parse_sha256sums(&text, "missing"), None);
        assert_eq!(
            parse_sha256sums("xyz orchard-agent-macos-x86_64", AGENT_ASSET_NAME),
            None
        );
    }

    #[test]
    fn hashes() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn recognises_x86_64_mach_o() {
        let thin = [0xCF, 0xFA, 0xED, 0xFE, 0x07, 0x00, 0x00, 0x01, 0, 0];
        assert!(is_x86_64_macho(&thin));
        let arm = [0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0x00, 0x00, 0x01];
        assert!(!is_x86_64_macho(&arm));
        let mut fat = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 2];
        fat.extend_from_slice(&[0x01, 0x00, 0x00, 0x0C]); // arm64 slice
        fat.extend_from_slice(&[0u8; 16]);
        fat.extend_from_slice(&[0x01, 0x00, 0x00, 0x07]); // x86_64 slice
        fat.extend_from_slice(&[0u8; 16]);
        assert!(is_x86_64_macho(&fat));
        assert!(!is_x86_64_macho(b"#!/bin/sh\n"));
        assert!(!is_x86_64_macho(&[]));
    }
}
