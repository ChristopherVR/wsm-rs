//! Official macOS Recovery (`BaseSystem.dmg`) resolution and verified download.
//!
//! Trust model:
//! - The recovery session and `InstallationPayload/RecoveryImage` API are queried over HTTPS
//!   (`osrecovery.apple.com` serves a valid certificate). Plain HTTP is used only as a fallback
//!   when the HTTPS request fails; integrity does not depend on that transport (see below).
//! - The image and chunklist live on `oscdn.apple.com`, which does not serve a certificate valid
//!   for that host name, so they are fetched over plain HTTP. Integrity is instead anchored on
//!   `BaseSystem.chunklist`: its RSA-2048 PKCS#1 v1.5 / SHA-256 signature is verified against
//!   Apple's chunklist public keys, and every chunk of the image is SHA-256 verified while it
//!   streams. A tampered, truncated, or oversized image fails hard and never lands under its
//!   final name.
//! - The `AH` / `CH` values in the API response are not plain SHA-256 digests of the files
//!   (checked against live data), so they are recorded but not used for verification.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use num_bigint::BigUint;
use reqwest::header::{COOKIE, HeaderMap, HeaderValue, USER_AGENT};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

const OS_RECOVERY_HOST: &str = "osrecovery.apple.com";
const OS_RECOVERY_PAYLOAD_PATH: &str = "InstallationPayload/RecoveryImage";
const APPLE_USER_AGENT: &str = "InternetRecovery/1.0";

/// TCP/TLS connect limit for every request.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Whole-request limit for the small API exchanges (never used for the image download).
const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Abort a transfer when no bytes arrive for this long. Slow but steady links never trip it.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Download attempts in a row that bring nothing new, and in all, before giving up.
const ATTEMPTS: u32 = 5;
const MAX_ATTEMPTS: u32 = 20;
/// The wait after the first of them. It doubles each time.
const RETRY_PAUSE: Duration = Duration::from_secs(1);

/// Chunklist header magic: the ASCII bytes `CNKL` read as a little-endian u32.
const CHUNKLIST_MAGIC: u32 = 0x4C4B_4E43;
const CHUNKLIST_HEADER_SIZE: usize = 36;
const CHUNKLIST_ENTRY_SIZE: usize = 36;
const CHUNKLIST_SIGNATURE_SIZE: usize = 256;
/// Real chunklists are a few KiB; refuse anything absurd before allocating for it.
const CHUNKLIST_MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_CHUNK_SIZE: u32 = 256 * 1024 * 1024;
const MAX_IMAGE_SIZE: u64 = 64 * 1024 * 1024 * 1024;

/// Supported official macOS releases resolvable directly from Apple's recovery servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MacOsRelease {
    Tahoe,
    Sequoia,
    Sonoma,
    Ventura,
    Monterey,
}

/// macOS 27 and later run only on Apple silicon (arm64), which cannot be virtualized on a
/// Windows or Linux PC. Orchard runs an x86_64 Mac, so macOS 26 Tahoe is the newest release it
/// installs. An experimental conversion of a working macOS 26 runtime exists (`wsm macos27`).
pub const APPLE_SILICON_ONLY: &str = "macOS 27 and later run only on Apple silicon Macs, so they cannot be \
installed directly under Orchard, which emulates an Intel (x86_64) Mac on Windows and Linux PCs. Use \
`--macos tahoe`. An experimental conversion of a working macOS 26 runtime exists: see `wsm macos27` \
(https://christophervr.github.io/wsm-rs/install/macos-27/).";

/// Release names and numbers that need Apple silicon.
pub fn is_apple_silicon_only(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase().replace([' ', '-', '_'], "");
    let n = n.strip_prefix("macos").unwrap_or(&n);
    if n == "goldengate" {
        return true;
    }
    n.split('.').next().and_then(|m| m.parse::<u32>().ok()).is_some_and(|m| (27..100).contains(&m))
}

impl MacOsRelease {
    pub fn parse(name: &str) -> Result<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "tahoe" | "26" => Ok(Self::Tahoe),
            "sequoia" | "15" => Ok(Self::Sequoia),
            "sonoma" | "14" => Ok(Self::Sonoma),
            "ventura" | "13" => Ok(Self::Ventura),
            "monterey" | "12" => Ok(Self::Monterey),
            v if is_apple_silicon_only(v) => bail!("{APPLE_SILICON_ONLY}"),
            other => bail!(
                "unsupported macOS release '{other}'. Choose one of: tahoe, sequoia, sonoma, ventura, monterey"
            ),
        }
    }

    /// The lowercase name `parse` accepts (`tahoe`, `sequoia`, ...).
    pub fn slug(self) -> &'static str {
        match self {
            Self::Tahoe => "tahoe",
            Self::Sequoia => "sequoia",
            Self::Sonoma => "sonoma",
            Self::Ventura => "ventura",
            Self::Monterey => "monterey",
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

    /// The `os` value of the recovery request. For Tahoe's board ID, `default` answers with
    /// macOS 15 Sequoia's Recovery (15.4.1 in December 2026, seen in a live install) and only
    /// `latest` gives macOS 26, as in OpenCore's `macrecovery.py -os latest` instructions.
    pub fn recovery_os(self) -> &'static str {
        match self {
            Self::Tahoe => "latest",
            _ => "default",
        }
    }
}

/// Resolved Apple CDN URLs and hashes for a macOS Recovery BaseSystem image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryImageManifest {
    pub release: MacOsRelease,
    pub board_id: String,
    pub image_url: String,
    /// Opaque `AH` value from Apple. Not a plain SHA-256 of the image; not used for verification.
    pub image_hash: String,
    pub chunklist_url: String,
    /// Opaque `CH` value from Apple. Not a plain SHA-256 of the chunklist; not used for verification.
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

// ---------------------------------------------------------------------------------------------
// Chunklist parsing and verification
// ---------------------------------------------------------------------------------------------

/// One entry of a chunklist: the length of a contiguous image chunk and its SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkEntry {
    pub size: u32,
    pub sha256: [u8; 32],
}

/// A structurally validated Apple chunklist (`CNKL`, file version 1, SHA-256 chunks). Recovery
/// images carry an RSA-2048 signature (signature method 1); full installers
/// (`InstallAssistant.pkg.integrityDataV1`) end in a plain SHA-256 of the file instead (method
/// 2), which only proves integrity, so they are trusted through HTTPS to Apple's CDN and the
/// package's own Apple signature.
#[derive(Debug, Clone)]
pub struct Chunklist {
    chunks: Vec<ChunkEntry>,
    total_size: u64,
    /// SHA-256 over the file bytes preceding the signature (what Apple signs).
    signed_digest: [u8; 32],
    /// Raw signature bytes as stored in the file (little-endian integer); zero for method 2.
    signature_le: [u8; CHUNKLIST_SIGNATURE_SIZE],
    /// Whether the file carries an RSA signature (method 1).
    rsa_signed: bool,
}

impl Chunklist {
    /// Parse and structurally validate a chunklist. Does not check the signature; call
    /// [`Chunklist::verify_apple_signature`] for that.
    pub fn parse(raw: &[u8]) -> Result<Self> {
        ensure!(
            raw.len() >= CHUNKLIST_HEADER_SIZE,
            "chunklist too short ({} bytes)",
            raw.len()
        );
        ensure!(raw.len() <= CHUNKLIST_MAX_BYTES, "chunklist too large ({} bytes)", raw.len());
        let u32_at = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap_or([0; 4]));
        let u64_at = |o: usize| u64::from_le_bytes(raw[o..o + 8].try_into().unwrap_or([0; 8]));

        let magic = u32_at(0);
        ensure!(magic == CHUNKLIST_MAGIC, "not a chunklist (magic {magic:#010x})");
        let header_size = u32_at(4) as usize;
        ensure!(
            header_size == CHUNKLIST_HEADER_SIZE,
            "unsupported chunklist header size {header_size}"
        );
        let (file_version, chunk_method, sig_method) = (raw[8], raw[9], raw[10]);
        ensure!(
            file_version == 1 && chunk_method == 1 && (sig_method == 1 || sig_method == 2),
            "unsupported chunklist format (version {file_version}, chunk method {chunk_method}, signature method {sig_method})"
        );
        let chunk_count = u64_at(12);
        let chunk_offset = u64_at(20);
        let sig_offset = u64_at(28);

        ensure!(chunk_count > 0, "chunklist lists no chunks");
        ensure!(
            chunk_offset >= CHUNKLIST_HEADER_SIZE as u64,
            "chunklist chunk table overlaps its header"
        );
        let chunks_end = chunk_count
            .checked_mul(CHUNKLIST_ENTRY_SIZE as u64)
            .and_then(|n| n.checked_add(chunk_offset))
            .context("chunklist chunk table size overflows")?;
        ensure!(
            chunks_end <= sig_offset,
            "chunklist chunk table (ends at {chunks_end}) overlaps signature (at {sig_offset})"
        );
        let sig_size = if sig_method == 1 { CHUNKLIST_SIGNATURE_SIZE } else { 32 };
        ensure!(
            sig_offset.checked_add(sig_size as u64) == Some(raw.len() as u64),
            "chunklist signature offset {sig_offset} does not leave exactly {sig_size} signature bytes at the end of a {}-byte file",
            raw.len()
        );

        let mut chunks = Vec::with_capacity(chunk_count as usize);
        let mut total_size = 0u64;
        for i in 0..chunk_count as usize {
            let off = chunk_offset as usize + i * CHUNKLIST_ENTRY_SIZE;
            let size = u32_at(off);
            ensure!(
                size > 0 && size <= MAX_CHUNK_SIZE,
                "chunklist entry {i} has invalid size {size}"
            );
            let mut sha256 = [0u8; 32];
            sha256.copy_from_slice(&raw[off + 4..off + CHUNKLIST_ENTRY_SIZE]);
            total_size += u64::from(size);
            chunks.push(ChunkEntry { size, sha256 });
        }
        ensure!(
            total_size <= MAX_IMAGE_SIZE,
            "chunklist describes an implausibly large image ({total_size} bytes)"
        );

        let sig_offset = sig_offset as usize;
        let signed_digest: [u8; 32] = Sha256::digest(&raw[..sig_offset]).into();
        let mut signature_le = [0u8; CHUNKLIST_SIGNATURE_SIZE];
        if sig_method == 1 {
            signature_le.copy_from_slice(&raw[sig_offset..]);
        } else {
            ensure!(
                raw[sig_offset..] == signed_digest,
                "chunklist digest does not match its contents"
            );
        }

        Ok(Self {
            chunks,
            total_size,
            signed_digest,
            signature_le,
            rsa_signed: sig_method == 1,
        })
    }

    pub fn chunks(&self) -> &[ChunkEntry] {
        &self.chunks
    }

    /// Exact byte length of the image this chunklist describes.
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    /// Verify the chunklist's RSA signature against Apple's chunklist public keys.
    pub fn verify_apple_signature(&self) -> Result<()> {
        if !self.rsa_signed {
            bail!("this chunklist carries no Apple signature, only a digest");
        }
        if APPLE_CHUNKLIST_KEYS
            .iter()
            .any(|n| rsa_pkcs1_sha256_verify_le(n, &self.signature_le, &self.signed_digest))
        {
            Ok(())
        } else {
            bail!(
                "BaseSystem.chunklist signature is not valid for any known Apple chunklist key; refusing to trust it"
            )
        }
    }

    /// Incremental verifier for the image this chunklist describes.
    pub fn verifier(&self) -> ChunkVerifier<'_> {
        ChunkVerifier {
            chunks: &self.chunks,
            total_size: self.total_size,
            index: 0,
            in_chunk: 0,
            verified: 0,
            hasher: Sha256::new(),
        }
    }
}

/// Streams image bytes through per-chunk SHA-256 checks. Any mismatch, or data beyond the
/// listed size, is an error; [`ChunkVerifier::finish`] fails if the image is short.
pub struct ChunkVerifier<'a> {
    chunks: &'a [ChunkEntry],
    total_size: u64,
    index: usize,
    in_chunk: u64,
    verified: u64,
    hasher: Sha256,
}

impl ChunkVerifier<'_> {
    pub fn update(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let Some(chunk) = self.chunks.get(self.index) else {
                bail!(
                    "image is larger than the {} bytes listed in its chunklist",
                    self.total_size
                );
            };
            let need = u64::from(chunk.size) - self.in_chunk;
            let take = need.min(data.len() as u64) as usize;
            self.hasher.update(&data[..take]);
            self.in_chunk += take as u64;
            data = &data[take..];
            if self.in_chunk == u64::from(chunk.size) {
                let digest: [u8; 32] = self.hasher.finalize_reset().into();
                if digest != chunk.sha256 {
                    bail!(
                        "image chunk {} of {} (offset {}, {} bytes) failed SHA-256 verification",
                        self.index + 1,
                        self.chunks.len(),
                        self.verified,
                        chunk.size
                    );
                }
                self.verified += u64::from(chunk.size);
                self.index += 1;
                self.in_chunk = 0;
            }
        }
        Ok(())
    }

    /// Bytes covered by fully verified chunks so far.
    pub fn verified_bytes(&self) -> u64 {
        self.verified
    }

    /// Number of fully verified chunks so far.
    pub fn verified_chunks(&self) -> usize {
        self.index
    }

    pub fn finish(&self) -> Result<()> {
        ensure!(
            self.index == self.chunks.len() && self.in_chunk == 0,
            "image is truncated: {} of {} bytes verified",
            self.verified,
            self.total_size
        );
        Ok(())
    }
}

/// Apple chunklist RSA-2048 public key moduli (exponent 65537), little-endian, as published in
/// acidanthera/OpenCorePkg `Library/OcAppleKeysLib/OcAppleKeysLib.c` (`mPkDb1`, `mPkDb2`).
/// Key 1 was confirmed by verifying a live macOS 15 Sequoia `BaseSystem.chunklist` signature.
const APPLE_CHUNKLIST_KEYS: [&[u8; 256]; 2] =
    [&APPLE_CHUNKLIST_KEY_1_N_LE, &APPLE_CHUNKLIST_KEY_2_N_LE];

const APPLE_CHUNKLIST_KEY_1_N_LE: [u8; 256] = [
    0xcf, 0xfd, 0x3e, 0x6b, 0xfe, 0x66, 0xec, 0x75, 0xf4, 0x4b, 0x7e, 0x2e, 0x0e, 0xd2, 0x63, 0x98,
    0x08, 0xa9, 0x8d, 0x10, 0xac, 0x37, 0x8e, 0x55, 0x1c, 0xaa, 0x0e, 0x1c, 0x1d, 0x85, 0xef, 0x6c,
    0xd5, 0x1c, 0x75, 0x8c, 0x75, 0x18, 0x16, 0xbf, 0x59, 0x9f, 0xbe, 0xda, 0xef, 0x4d, 0x6b, 0x0c,
    0xeb, 0xa3, 0x10, 0x24, 0x73, 0x57, 0xcd, 0xe1, 0x05, 0x69, 0x6d, 0x2e, 0xf6, 0xa3, 0x6f, 0xe8,
    0x54, 0x0a, 0x01, 0x0e, 0x96, 0x31, 0x1c, 0x7e, 0x1f, 0x19, 0x71, 0xe8, 0x34, 0xc3, 0xa2, 0x37,
    0xef, 0xf5, 0xff, 0xcc, 0x12, 0x62, 0xfd, 0xa4, 0xb3, 0x99, 0xee, 0x9a, 0x29, 0xcc, 0xcb, 0xfc,
    0x1e, 0x76, 0x71, 0x65, 0x3f, 0x3f, 0x2f, 0x61, 0x08, 0xda, 0xac, 0xa3, 0x37, 0x2d, 0x46, 0x5a,
    0xc5, 0x18, 0xd1, 0x54, 0x56, 0xa3, 0x15, 0xfc, 0x55, 0x5f, 0x41, 0x7d, 0xf0, 0x09, 0x59, 0x74,
    0x75, 0x5f, 0x51, 0x50, 0xe6, 0x67, 0xed, 0xa8, 0x82, 0x31, 0x62, 0xe0, 0x8c, 0xf8, 0x31, 0xf7,
    0xaf, 0x58, 0x31, 0xcf, 0x3f, 0x0d, 0x92, 0xca, 0xba, 0xd0, 0x76, 0xc1, 0x3f, 0x74, 0xed, 0x92,
    0x4c, 0xc8, 0xa3, 0xde, 0xcc, 0xd1, 0x18, 0x63, 0x91, 0x20, 0xd1, 0xcb, 0x2e, 0x85, 0xb0, 0x6b,
    0xdb, 0x15, 0x5a, 0xe2, 0xda, 0x14, 0x40, 0x06, 0x44, 0xb6, 0x36, 0x35, 0xcd, 0x9a, 0xf8, 0x96,
    0xc1, 0x72, 0xdf, 0x2b, 0x4e, 0xd9, 0x61, 0xfe, 0x1f, 0x46, 0x7b, 0xea, 0xf0, 0xeb, 0x0b, 0xce,
    0xed, 0xa1, 0xdf, 0x17, 0x7d, 0x51, 0x12, 0xca, 0x29, 0x9e, 0x9e, 0xc8, 0x6f, 0x5e, 0x85, 0xd4,
    0x79, 0x21, 0x3f, 0xb1, 0xf9, 0xdd, 0x5b, 0x93, 0x8c, 0x57, 0xde, 0x9a, 0x52, 0xff, 0x62, 0xa7,
    0xe1, 0x43, 0x1e, 0xa9, 0x25, 0x0e, 0xe1, 0x29, 0x43, 0x38, 0xcd, 0xd9, 0xca, 0x48, 0xe7, 0xc3,
];
const APPLE_CHUNKLIST_KEY_2_N_LE: [u8; 256] = [
    0xe5, 0x0a, 0xc2, 0x88, 0x2d, 0x44, 0xb7, 0xe3, 0x3b, 0x67, 0xc5, 0x1d, 0xac, 0x63, 0x93, 0x29,
    0xda, 0x03, 0x63, 0xbd, 0xea, 0xb5, 0x17, 0x9f, 0xf8, 0x8e, 0x46, 0x0e, 0xe7, 0x03, 0xd6, 0xce,
    0x30, 0x38, 0x3b, 0x25, 0x0d, 0xe0, 0xe2, 0xff, 0x39, 0x38, 0x68, 0x11, 0x51, 0x2a, 0x1a, 0x3b,
    0x75, 0x31, 0x29, 0x4f, 0x9c, 0x51, 0x2d, 0x28, 0xff, 0x56, 0xe5, 0xcd, 0xeb, 0x98, 0x93, 0x42,
    0xb3, 0xa1, 0xa8, 0x66, 0xb4, 0x13, 0x82, 0xa6, 0x2f, 0xb1, 0x7d, 0x5d, 0x3e, 0x97, 0x45, 0x4a,
    0xe1, 0x9e, 0xb3, 0xc8, 0xfa, 0x42, 0xf1, 0x03, 0x1d, 0xa2, 0x1e, 0xec, 0x8d, 0x33, 0xbc, 0xe7,
    0x8c, 0x4e, 0x3c, 0x55, 0xef, 0xf8, 0xa5, 0x96, 0x3a, 0x3c, 0xda, 0xb7, 0x2f, 0x47, 0x50, 0x61,
    0x30, 0xfc, 0x19, 0x78, 0x03, 0xdb, 0x6c, 0xa5, 0xa0, 0xfd, 0xc5, 0x94, 0x82, 0xec, 0x0a, 0x3f,
    0x40, 0x83, 0x64, 0xe3, 0x4f, 0xae, 0x9f, 0xd6, 0xd5, 0xeb, 0xf6, 0x33, 0x35, 0x7e, 0x3e, 0x7a,
    0x3b, 0xa4, 0x91, 0xd3, 0x34, 0xa6, 0x26, 0x04, 0xb9, 0xcb, 0xf3, 0x82, 0x63, 0xbf, 0xf4, 0x75,
    0x51, 0x68, 0xdb, 0x6d, 0xfb, 0xba, 0x86, 0x69, 0xb7, 0xdb, 0x72, 0x80, 0x21, 0x8c, 0x4e, 0xac,
    0x56, 0x1c, 0xbf, 0x2f, 0x93, 0x2e, 0xad, 0x6b, 0x41, 0x15, 0x95, 0x73, 0xd7, 0xff, 0x75, 0xb1,
    0x9d, 0x65, 0x19, 0x5f, 0x0a, 0x41, 0xdc, 0x32, 0xed, 0x6f, 0x6d, 0x55, 0x51, 0x71, 0x6b, 0x6f,
    0x74, 0x4a, 0xcd, 0x2d, 0x3e, 0xe6, 0x4f, 0xde, 0x29, 0x74, 0x25, 0x94, 0x5e, 0xd2, 0xff, 0x45,
    0x2b, 0x8c, 0xc7, 0x2b, 0xc5, 0xd4, 0xc9, 0x87, 0xd0, 0xd1, 0xdc, 0x0a, 0xfc, 0x54, 0x3e, 0x28,
    0xf7, 0xa4, 0x90, 0x46, 0x8f, 0x43, 0x41, 0x22, 0x58, 0xf9, 0x11, 0x06, 0x82, 0x53, 0xc0, 0xb6,
];

/// ASN.1 DigestInfo prefix for SHA-256 (RFC 8017, section 9.2).
const SHA256_DIGEST_INFO: [u8; 19] = [
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05,
    0x00, 0x04, 0x20,
];

/// RSASSA-PKCS1-v1_5 verification with SHA-256 and e = 65537. Modulus and signature are
/// little-endian (Apple chunklist / OpenCore layout). Compares the full encoded message.
fn rsa_pkcs1_sha256_verify_le(n_le: &[u8; 256], sig_le: &[u8; 256], digest: &[u8; 32]) -> bool {
    let n = BigUint::from_bytes_le(n_le);
    let s = BigUint::from_bytes_le(sig_le);
    if s >= n {
        return false;
    }
    let m = s.modpow(&BigUint::from(65_537u32), &n).to_bytes_be();
    if m.len() > 256 {
        return false;
    }
    let mut em = [0u8; 256];
    em[256 - m.len()..].copy_from_slice(&m);

    let mut expected = [0xffu8; 256];
    expected[0] = 0x00;
    expected[1] = 0x01;
    let t_start = 256 - SHA256_DIGEST_INFO.len() - digest.len();
    expected[t_start - 1] = 0x00;
    expected[t_start..t_start + SHA256_DIGEST_INFO.len()].copy_from_slice(&SHA256_DIGEST_INFO);
    expected[256 - digest.len()..].copy_from_slice(digest);
    em == expected
}

// ---------------------------------------------------------------------------------------------
// Apple recovery API
// ---------------------------------------------------------------------------------------------

/// Resolve an official macOS `BaseSystem.dmg` and `.chunklist` manifest directly from
/// Apple's `osrecovery.apple.com` servers (same protocol used by `macrecovery.py`).
pub async fn resolve_apple_recovery_image(release: MacOsRelease) -> Result<RecoveryImageManifest> {
    match resolve_with_scheme(release, "https").await {
        Ok(manifest) => Ok(manifest),
        Err(https_err) => {
            tracing::warn!(
                "HTTPS query to {OS_RECOVERY_HOST} failed ({https_err:#}); retrying over HTTP. \
                 The downloaded image is still verified against Apple's signed chunklist."
            );
            resolve_with_scheme(release, "http")
                .await
                .with_context(|| format!("HTTPS attempt also failed: {https_err:#}"))
        }
    }
}

async fn resolve_with_scheme(release: MacOsRelease, scheme: &str) -> Result<RecoveryImageManifest> {
    let (board_id, mlb) = release.recovery_identifiers();
    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(API_REQUEST_TIMEOUT)
        .build()?;

    // Step 1: Acquire recovery session cookie
    let init_resp = client
        .get(format!("{scheme}://{OS_RECOVERY_HOST}/"))
        .header(USER_AGENT, APPLE_USER_AGENT)
        .send()
        .await
        .with_context(|| format!("failed to contact {scheme}://{OS_RECOVERY_HOST}"))?;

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
        "cid={cid}\nsn={mlb}\nbid={board_id}\nk={k}\nfg={fg}\nos={}\n",
        release.recovery_os()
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
        .post(format!("{scheme}://{OS_RECOVERY_HOST}/{OS_RECOVERY_PAYLOAD_PATH}"))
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

// ---------------------------------------------------------------------------------------------
// Verified download
// ---------------------------------------------------------------------------------------------

/// Whether the chunklist signature must verify against Apple's keys. Only tests may skip it,
/// because synthetic chunklists cannot carry an Apple signature.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SignaturePolicy {
    RequireApple,
    #[cfg(test)]
    SkipForTests,
}

/// Check a previously downloaded `BaseSystem.dmg` in `dir` against its signed
/// `BaseSystem.chunklist`. Returns `Ok(true)` only if both exist, the chunklist carries a valid
/// Apple signature, and every chunk of the image matches. Images left by older Orchard
/// versions (no chunklist next to them) are reported as unverified (`Ok(false)`).
/// File next to a cached `BaseSystem.dmg` naming the release it boots.
const RECOVERY_RELEASE_FILE: &str = "release.txt";

/// The release of the Recovery cached in `dir`, `None` when it was not recorded (a cache from
/// before the record existed) or cannot be read.
pub fn cached_recovery_release(dir: &std::path::Path) -> Option<MacOsRelease> {
    let text = std::fs::read_to_string(dir.join(RECOVERY_RELEASE_FILE)).ok()?;
    MacOsRelease::parse(&text).ok()
}

/// Record which release the Recovery in `dir` boots, after it was downloaded.
pub fn record_recovery_release(dir: &std::path::Path, release: MacOsRelease) -> Result<()> {
    std::fs::write(dir.join(RECOVERY_RELEASE_FILE), release.slug())?;
    Ok(())
}

pub fn verify_cached_recovery(dir: &std::path::Path) -> Result<bool> {
    use std::io::Read;
    let dmg = dir.join("BaseSystem.dmg");
    let list = dir.join("BaseSystem.chunklist");
    if !dmg.is_file() || !list.is_file() {
        return Ok(false);
    }
    let chunklist = match Chunklist::parse(&std::fs::read(&list)?) {
        Ok(c) => c,
        Err(_) => return Ok(false),
    };
    if chunklist.verify_apple_signature().is_err() {
        return Ok(false);
    }
    let mut verifier = chunklist.verifier();
    let mut file = std::fs::File::open(&dmg)?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if verifier.update(&buf[..n]).is_err() {
            return Ok(false);
        }
    }
    Ok(verifier.finish().is_ok())
}

/// Download `BaseSystem.dmg` and `BaseSystem.chunklist` into `dest_dir` with progress callback.
///
/// The chunklist signature is verified first, then the image is streamed into
/// `BaseSystem.dmg.part` with every chunk SHA-256 checked as it arrives, fsynced, and only then
/// renamed to `BaseSystem.dmg`. Apple's servers often end the transfer early: an interrupted
/// `.part` is resumed from its last verified chunk (HTTP Range), a few times here and then on the
/// next run; unverifiable leftovers are discarded. `on_progress` receives
/// `(bytes_on_disk, Some(total_image_size))`, and fewer bytes again after an interruption.
pub async fn download_recovery_assets<F>(
    manifest: &RecoveryImageManifest,
    dest_dir: &Path,
    on_progress: F,
) -> Result<DownloadedRecoveryAssets>
where
    F: FnMut(u64, Option<u64>),
{
    download_retrying(
        manifest,
        dest_dir,
        SignaturePolicy::RequireApple,
        STALL_TIMEOUT,
        RETRY_PAUSE,
        on_progress,
    )
    .await
}

/// A download that broke off for a reason that can pass, with `verified` bytes of the image done.
#[derive(Debug, thiserror::Error)]
#[error("{what}")]
struct Interrupted {
    what: String,
    verified: u64,
}

async fn download_retrying<F>(
    manifest: &RecoveryImageManifest,
    dest_dir: &Path,
    policy: SignaturePolicy,
    stall_timeout: Duration,
    first_pause: Duration,
    mut on_progress: F,
) -> Result<DownloadedRecoveryAssets>
where
    F: FnMut(u64, Option<u64>),
{
    let (mut in_all, mut in_a_row, mut best) = (0, 0, 0);
    loop {
        let err = match download_inner(manifest, dest_dir, policy, stall_timeout, &mut on_progress).await {
            Ok(assets) => return Ok(assets),
            Err(e) => e,
        };
        let Some(verified) = err.downcast_ref::<Interrupted>().map(|i| i.verified) else {
            return Err(err);
        };
        in_all += 1;
        in_a_row = if verified > best { 1 } else { in_a_row + 1 };
        best = best.max(verified);
        if in_a_row >= ATTEMPTS || in_all >= MAX_ATTEMPTS {
            return Err(err);
        }
        tracing::info!("{err:#}; trying again from byte {verified}");
        tokio::time::sleep(first_pause * (1 << (in_a_row - 1))).await;
    }
}

/// Request `what`. No connection and a server that is busy or broken can pass.
async fn request(request: reqwest::RequestBuilder, what: &str, verified: u64) -> Result<reqwest::Response> {
    use reqwest::StatusCode;
    let what = format!("failed to download {what}");
    match request.send().await.and_then(|r| r.error_for_status()) {
        Ok(response) => Ok(response),
        Err(e) => match e.status() {
            Some(s) if !s.is_server_error() && ![StatusCode::REQUEST_TIMEOUT, StatusCode::TOO_MANY_REQUESTS].contains(&s) => {
                Err(e).context(what)
            }
            _ => Err(e).context(Interrupted { what, verified }),
        },
    }
}

async fn download_inner<F>(
    manifest: &RecoveryImageManifest,
    dest_dir: &Path,
    policy: SignaturePolicy,
    stall_timeout: Duration,
    mut on_progress: F,
) -> Result<DownloadedRecoveryAssets>
where
    F: FnMut(u64, Option<u64>),
{
    tokio::fs::create_dir_all(dest_dir).await?;
    let dmg_path = dest_dir.join("BaseSystem.dmg");
    let chunklist_path = dest_dir.join("BaseSystem.chunklist");
    let dmg_part = dest_dir.join("BaseSystem.dmg.part");
    let chunklist_part = dest_dir.join("BaseSystem.chunklist.part");

    // No whole-request timeout: a ~1 GB image on a slow link must not be cut off. Stalls are
    // detected per read instead.
    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .build()?;

    let image_cookie = format!("AssetToken={}", manifest.asset_token);
    let chunklist_token = if manifest.chunklist_token.is_empty() {
        &manifest.asset_token
    } else {
        &manifest.chunklist_token
    };
    let chunklist_cookie = format!("AssetToken={chunklist_token}");

    // 1. Chunklist (small) using Apple's CT (chunklist token); verify before trusting it.
    let cl_req = client
        .get(&manifest.chunklist_url)
        .header(USER_AGENT, APPLE_USER_AGENT)
        .header(COOKIE, &chunklist_cookie);
    let cl_resp = request(cl_req, "BaseSystem.chunklist", 0).await?;
    let cl_bytes = read_body_capped(cl_resp, CHUNKLIST_MAX_BYTES, stall_timeout)
        .await
        .context(Interrupted { what: "failed to download BaseSystem.chunklist".into(), verified: 0 })?;
    let chunklist = Chunklist::parse(&cl_bytes).context("invalid BaseSystem.chunklist")?;
    if policy == SignaturePolicy::RequireApple {
        chunklist.verify_apple_signature()?;
    }
    let total = chunklist.total_size();

    // 2. Resume or discard any previous partial image.
    let (start_chunks, start_bytes) = verify_existing_prefix(&dmg_part, &chunklist).await?;
    let mut verifier = chunklist.verifier();
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&dmg_part)
        .await
        .with_context(|| format!("failed to open {}", dmg_part.display()))?;
    file.set_len(start_bytes).await?;
    file.seek(std::io::SeekFrom::Start(start_bytes)).await?;
    verifier.skip_verified_prefix(start_chunks, start_bytes);
    on_progress(start_bytes, Some(total));

    if start_bytes < total {
        // 3. Stream the rest of BaseSystem.dmg using Apple's AT (asset token).
        let mut req = client
            .get(&manifest.image_url)
            .header(USER_AGENT, APPLE_USER_AGENT)
            .header(COOKIE, &image_cookie);
        if start_bytes > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={start_bytes}-"));
        }
        let resp = request(req, "BaseSystem.dmg", start_bytes).await?;

        let mut offset = start_bytes;
        if offset > 0 && !range_honored(&resp, offset) {
            // Server ignored the Range request: start over from byte zero.
            tracing::info!("server did not honor resume; restarting BaseSystem.dmg download");
            file.set_len(0).await?;
            file.seek(std::io::SeekFrom::Start(0)).await?;
            verifier = chunklist.verifier();
            offset = 0;
            on_progress(0, Some(total));
        }
        if let Some(len) = resp.content_length() {
            ensure!(
                len == total - offset,
                "BaseSystem.dmg size mismatch: server sends {len} bytes, chunklist expects {}",
                total - offset
            );
        }

        let mut stream = resp.bytes_stream();
        let received = loop {
            let interrupted = |what: String| Interrupted { what, verified: verifier.verified_bytes() };
            let data = match tokio::time::timeout(stall_timeout, stream.next()).await {
                Err(_) => {
                    let secs = stall_timeout.as_secs();
                    break Err(interrupted(format!("BaseSystem.dmg download stalled: no data for {secs}s at byte {offset}")).into());
                }
                Ok(None) if offset < total => {
                    break Err(interrupted(format!("BaseSystem.dmg download ended at byte {offset} of {total}")).into());
                }
                Ok(None) => break Ok(()),
                Ok(Some(chunk)) => match chunk {
                    Ok(data) => data,
                    Err(e) => {
                        let what = format!("BaseSystem.dmg download interrupted at byte {offset}");
                        break Err(anyhow::Error::new(e).context(interrupted(what)));
                    }
                },
            };
            // Verify before writing so a bad chunk never reaches disk past the verified prefix
            // by more than one network buffer; the .part is never renamed on failure anyway.
            verifier.update(&data)?;
            file.write_all(&data).await?;
            offset += data.len() as u64;
            on_progress(offset, Some(total));
        };
        // The next attempt goes on from what is in the file.
        file.flush().await?;
        received?;
    }

    verifier.finish()?;
    file.flush().await?;
    file.sync_all().await?;
    drop(file);

    // 4. Commit: chunklist first, then the image, so a present BaseSystem.dmg always means a
    //    complete, verified pair.
    write_file_synced(&chunklist_part, &cl_bytes).await?;
    tokio::fs::rename(&chunklist_part, &chunklist_path)
        .await
        .with_context(|| format!("failed to move chunklist into {}", chunklist_path.display()))?;
    tokio::fs::rename(&dmg_part, &dmg_path)
        .await
        .with_context(|| format!("failed to move image into {}", dmg_path.display()))?;
    sync_dir(dest_dir);

    Ok(DownloadedRecoveryAssets {
        dmg_path,
        chunklist_path,
        dmg_bytes: total,
        manifest: manifest.clone(),
    })
}

impl ChunkVerifier<'_> {
    /// Mark the first `chunks` chunks (`bytes` long) as already verified (resume support).
    fn skip_verified_prefix(&mut self, chunks: usize, bytes: u64) {
        self.index = chunks;
        self.in_chunk = 0;
        self.verified = bytes;
        self.hasher = Sha256::new();
    }
}

/// True when a ranged response really continues at `offset`.
fn range_honored(resp: &reqwest::Response, offset: u64) -> bool {
    resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
        && resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("bytes "))
            .and_then(|v| v.split('-').next())
            .and_then(|v| v.trim().parse::<u64>().ok())
            == Some(offset)
}

/// Verify the whole chunks already present in a leftover `.part` file. Returns the number of
/// leading chunks and bytes that match; everything after that is discarded by the caller.
async fn verify_existing_prefix(part: &Path, chunklist: &Chunklist) -> Result<(usize, u64)> {
    if !tokio::fs::try_exists(part).await.unwrap_or(false) {
        return Ok((0, 0));
    }
    let part = part.to_path_buf();
    let chunks = chunklist.chunks().to_vec();
    // Hashing up to a gigabyte is CPU and disk bound: keep it off the async workers.
    tokio::task::spawn_blocking(move || -> Result<(usize, u64)> {
        use std::io::Read;
        let mut f = match std::fs::File::open(&part) {
            Ok(f) => f,
            Err(_) => return Ok((0, 0)),
        };
        let mut buf = Vec::new();
        let mut good = (0usize, 0u64);
        for c in &chunks {
            buf.resize(c.size as usize, 0);
            if f.read_exact(&mut buf).is_err() {
                break;
            }
            let digest: [u8; 32] = Sha256::digest(&buf).into();
            if digest != c.sha256 {
                break;
            }
            good = (good.0 + 1, good.1 + u64::from(c.size));
        }
        Ok(good)
    })
    .await
    .context("partial download verification task failed")?
}

pub(crate) async fn read_body_capped(
    resp: reqwest::Response,
    cap: usize,
    stall_timeout: Duration,
) -> Result<Vec<u8>> {
    if let Some(len) = resp.content_length() {
        ensure!(len as usize <= cap, "response too large ({len} bytes)");
    }
    let mut out = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = tokio::time::timeout(stall_timeout, stream.next())
        .await
        .map_err(|_| anyhow::anyhow!("download stalled for {}s", stall_timeout.as_secs()))?
    {
        let data = chunk?;
        ensure!(out.len() + data.len() <= cap, "response exceeds {cap} bytes");
        out.extend_from_slice(&data);
    }
    Ok(out)
}

async fn write_file_synced(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = tokio::fs::File::create(path)
        .await
        .with_context(|| format!("failed to create {}", path.display()))?;
    f.write_all(data).await?;
    f.flush().await?;
    f.sync_all().await?;
    Ok(())
}

/// Persist the renames on POSIX filesystems (directory entry fsync). No-op elsewhere.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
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
mod apple_silicon_tests {
    use super::*;

    #[test]
    fn macos_27_and_later_are_rejected_with_an_explanation() {
        for v in ["27", "27.1", "macOS 27", "Golden Gate", "golden-gate", "28"] {
            assert!(is_apple_silicon_only(v), "{v}");
            let err = MacOsRelease::parse(v).unwrap_err().to_string();
            assert!(err.contains("Apple silicon"), "{v}: {err}");
            assert!(err.contains("cannot be installed directly"), "{v}: {err}");
            assert!(err.contains("wsm macos27"), "{v}: {err}");
        }
        for v in ["26", "26.1", "tahoe", "15", "sequoia"] {
            assert!(!is_apple_silicon_only(v), "{v}");
        }
        assert!(MacOsRelease::parse("26").is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tahoe_asks_for_the_latest_recovery() {
        assert_eq!(MacOsRelease::Tahoe.recovery_os(), "latest");
        for r in [MacOsRelease::Sequoia, MacOsRelease::Sonoma, MacOsRelease::Ventura, MacOsRelease::Monterey] {
            assert_eq!(r.recovery_os(), "default");
        }
    }

    #[test]
    fn cached_recovery_remembers_its_release() {
        let dir = std::env::temp_dir().join(format!("wsm-recovery-release-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(cached_recovery_release(&dir), None, "an old cache has no record");
        for r in [MacOsRelease::Tahoe, MacOsRelease::Sequoia, MacOsRelease::Monterey] {
            assert_eq!(MacOsRelease::parse(r.slug()).unwrap(), r);
            record_recovery_release(&dir, r).unwrap();
            assert_eq!(cached_recovery_release(&dir), Some(r));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

const REAL_SEQUOIA_CHUNKLIST_HEX: &str = "\
    434e4b4c240000000101010055000000000000002400000000000000180c0000000000000000a00074a0c339fe14f08f\
    314332a6a5dd4f5306a625f515e2f63a0ffe096af0df464b0000a0009e6be407612e3e0b4c22d4626d23ffd9c3475010\
    129f9d5066cd74b12054aec70000a00069f66e6de4c35504872054c5b52cf742076234852f1b37fa82b30ec2339355b2\
    0000a000e17fd697d042baa23d4073542ec8b0b61d07f0a1926b6c8d4bf5d76042e83e340000a00034213b579be98eee\
    cbcb56fdf2b76d8511058e727d82cb504008989ba2386f570000a00073b0586cc10b7fe4db4d97b03b9f7166f57be49f\
    1cc7492ce8645c15896592000000a0008438508060eae64c1f958f77e50e81e49389638bb0304ab441ca1d4fd4bb8dfb\
    0000a00095bac242722b6b36a28bc26e574cb901320089951bd03f6770f0b43415705c780000a0001b345a521603601e\
    14fd9458fb198553ef31feda6f5b6882cba7c334c82593100000a00035df3ea9e8ace6442f2dad0ad1bf8eb3b1771bb6\
    385cac37c47555c2e94f91f00000a0005922fa658989b94336d5cb2e6910c53d0e8d1bf1d0d3a8e5208977cf1b9b0005\
    0000a0004244cb825f982f5b3de3f0df88c8426a5feecc6517f4e3d754ef75e85b935c440000a0008360310393ca2d9e\
    55b1b730a913734ebf257728777f06a1f7097a4ed4b20a420000a0005b6148fd0c7bf12c5e7ec8405568713b92670bdb\
    d3637135873e292957a99bf60000a0000b74d2b811632dd7ae86a0aafca45ea7c985710a7426757f377e744ddf9e7d16\
    0000a000435d082fe23843cdf0dd399631318597d428eff7bf886ab498ab59a69c1fa8b40000a0007390fd889c14e5b3\
    4286bda11be71c1752e0988b8797f0a30e00a6f99122b34b0000a000f3e23a5f026f9c63c320552d39564f0f4e127ea3\
    68f1d548cd216e8a58495da90000a000c592bd490affb73115b59fa64d1c07cfa04706693f6171b4c9517026d5036dba\
    0000a0005923b36f88fab40e16afcfad4500d4a9b7d6f7810691a5d0d1f98ab5df9c2ad00000a00082f0a8d68006b3a3\
    853435fb62ee5969e9720e48fdcd75d988e7cb3a411fc7740000a000406fabd130b4d6ee32aaa6b3642caa5279b15228\
    db6b9c365bafecd0613c385d0000a00098935993fefc27a6fb9e45a39d487fd69a6aedf6790c3fd371d8f415934eb1b3\
    0000a000f109d9ea27a7508e300519a7d980b8c4d6733b764747d9f68509ce8d692f566c0000a0008d5a66e62f085f99\
    4995b234bb9e871a9d51374a276f35c7e196b6fc28a9493a0000a000cefb4b60889a9998109c640f904395ef31379561\
    a0162007b847382f790f92120000a000e1a3d750b6f78fed97872b897bc57e771d95a45a26a66473efe8d9b1bb963a29\
    0000a000b843256cc6e0aa883e6ebf4a9b1a84de6da87c8f9c720b2cf9d1b705cd432db90000a000a6cf615b9c95f9c1\
    adf4e46b0ceb91f9eeb3a4c7ee6d9f359ce1689a5afde9940000a0009479505fad256a61b738c947f2f71465233b24bd\
    2285b5a9eb8c8b3c205bbc250000a0001121797adfa4771684f279277af07fb4773389bcff4d03c080589de4041377a2\
    0000a0006bec4485070d09efc12cb799659f7a7578f12b6dad5f6def6ac713a693dcb23d0000a000b9fad1fea5fda200\
    593ae688ae9ca1253ea8962373b88e7bad9626572b8c70380000a0005a6b2757605983608652bd9a2f1dec75637c139a\
    20c476ee8f0249c4fa8e76950000a00015fe6dd18acd4f8aa7fad0ab0bf49a566c7f5b64be36b23f419e89a014723ee4\
    0000a000e6c7db4fbb1e8a12898a830cf629dd18aec48633b0125a47b7393a609416d8760000a0007d1a03a883820026\
    fd2ff0ab374db777f7edd861bd59d696469e7412f1d96f790000a000d78d337ec61a0b1b3f783f6833a96c284f512bae\
    dab293e77e0d1d991abdb61e0000a00068a36fe58a1669114399e710a07574211d09b493b6fb673ea80dd12bc6f54c52\
    0000a0001381709260ef885b101921c8c076e2af3b38c0b2a64c21024c857bc3281216ca0000a000f201f0b493fb1bb9\
    c6af7620342aaa17e73aabcf76172c77d7db3a4d8b89c0690000a0007a3fd8b52e650b8616240f30604c63064945797b\
    0abeefd2a689140bd66d62f10000a000a41c1ac1de484efaf2d90bcc9f07e76059fc262ffa4ac735932bb0af17411264\
    0000a00085d9e23e52ebcccfd5ae9dbae7ad3c76f823aee0ea0cb32da850bb5f89468b290000a000251dc9460c357ede\
    e1c0daad9b3d6f936f5815321b79084610736065ba1d58460000a0009a4c7f8a052e6f399e85e5080f0bcd6f4215796a\
    40102d294213fb0431022a3a0000a000c80c6e0cc6377710fda4ad82c6f8294793803efa67a296e84a4a64000095b5ba\
    0000a000701d0b6ce7ce3a86eb9ea1a8ed0f090e6188ce06a5a7cfa6e1dc7b7f886e0b660000a000c61ebff1026d716d\
    7d02f469778c9d07ffd1c09c5d9ea2ba37538d9648711be20000a0009d27356ac6bbcc928b1cec368a5a0c2505f7daf0\
    b69d933db6591261f22601120000a000145ee1bb5e7841fdbfb4af6f7d9916f598e16abd30bb831b1e410a5452968fe8\
    0000a000b8243de6b52f71c35a50325f98dd29b92a7c9362c74e129e16cf2a5028b676df0000a00036262dd5d81f7966\
    ee841a181b62db7071673fc0e37399914256799fff23c3be0000a000a7551a827fe75a1ced2eefb43d3887e5eaacce18\
    f98b029216da58e58e28b2f60000a0008ae10013cdb01c550c8d367704f425fa9306b624208a9daecb38ba5b1175e70f\
    0000a0007f70ea4a462d038ca36453380fc861d802b48aceba8eb760f4431fbe3106c4190000a00010a3e1f07ca4e881\
    e33246bc1b326cb9ad19801975f8088ced9ea22630fa19e80000a000898d94cbff363b6b3805d5858c059efd0b1ec07c\
    3d45c4b19b0637ef519598080000a000ded58552a2ce172490edadfae33d3005f4c01ac1ccb7ef416b1ffb994e3f76bd\
    0000a0008d76eb9e7c8c2d26e382f9837135422f9efe845cc760c78fdb5cdfa88f6ef2620000a0002f8c422e6e0412d7\
    a2234cdb48c48d6a15c49fd619f472d3987e2e1fdd9eb6800000a000b8145c9c3b6cf6d14963ebb63dea07628d99b4d4\
    2bef6d342611308d3b45c9100000a0003887767b62471f0a4225b7f4371ff1df6033392648f2dac89fcdd9c893b4c695\
    0000a000b8fd701ce7e92f5b5d9733be807be263784e30bda579201490f73feaae1946490000a0007e11b9ee5568df75\
    597b38b6937a83d3192d8c93bf3362dddfe890cbb5d69d0c0000a000038055cfe485df22fd58294707f850b592754cc7\
    42bad7de7b8875fc250dd1a70000a0007cf2d37dda62850208cbc35ef7caaf406176eb0636b40d12fd1812bfd71e900a\
    0000a000961eb7e0c48a4332551ffca0faaded4d75c8c13b71e6569977f0f4aba73acd7f0000a0006ae97c08dc47669f\
    a5459692bf953eb830e29ffc70076e454546f3e4ffc041120000a0009b9fb466ade26a7d5ba2061fc800000fcfe5f1b1\
    dd3bb6b24270dfc60cc195dc0000a000254167274d231434c97b81e84c437f2f17db9b68e7a3449a2a7b282a462dd61d\
    0000a000db69cad38f33d462ae32281e4476db6c91e9ab2761cb2d939b3dd7b7ae9c1e8c0000a00087e11d9efe0fe141\
    5c1533d820aa8e0fdf567f670cf976b7d665fb57995b36a20000a00088f0e20cae33eb52663bba1387e8fbb7014de754\
    9ea5d6d80fdf4550b36abfc20000a0008ca0ed09551e0a53d5533eb07b4ef52d5b3dd48aaad8fe98a57b4cb436436a2f\
    0000a0008eb86ab59ee5c736931a23eef88ff1d74616d8dc5bc3ca1afea275093ad470f60000a0007faf70b194d3e3f6\
    141d179c4c631372d1abcd046a32939670c8b5a2dbdf2b220000a0008d3864a977dcbb9e54a432ca4582f849cae76dce\
    893c3f4eebb697e2ad7d2b870000a0006faf36caf2c644ce7b45c92fd0184a25c04a823b1816a8bb3e6d26d0e4377e2f\
    0000a0005d2398ef6dd60f50835a4922cec4b69156399e21c2dcc51a8d7518f15c9341930000a000b28b577247f98493\
    828e27931873a0e246035db03afe1272142ebceb5288039b0000a0004d42b50e094306d1fedbdcd0f842cd10626977e7\
    d28b7df19b2d4e8ad3a93f380000a000ca3f7ea768497a4d6010015c8c4d4833ce2f7c507f0dfa63a507614ba89d7303\
    0000a0008d1cef96f5cd74474e95b383f743484d619e96161580b67ab95121eae759b9925e9e350067ba81b1cf154892\
    dc7f5d874d7d891abadc44f6edff481d8238a08a6d78328d76ab54c812a06c8bf606302732a27a95c2ca241092809285\
    1889e3290338558523ba3666c5ffe8011b94256364a219b854bd44d0443d1ebac2df6e938ed04e232999ec9cdfba7ffd\
    cafcfa917929a9c6c29fdd7a55704997e59a8f6d72e1204b6f1ad9829042286f07bd39532c048fa29ecd63195b773379\
    40c6779a2bec117c5f304297b0d76e77609ee3f949336a03caefbfc3151a3f37ea85ec0ff113cf83e36edcae4334a1ef\
    7f6e12f0e4667d5472f34645aa707e39c433fc58e1b1eae06ab165f4e3f6505409ef3498ad4cc3dd12657364ca57a800\
    96505aaf33df2efcddcb93ce2a656bb0fe2373f137aafe9171ed09e38628992558cdf0c7a8a30771\
";

    fn hex_decode(s: &str) -> Vec<u8> {
        let s: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        s.chunks(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect()
    }

    /// Build a synthetic chunklist for `image` split into `chunk_size` pieces, with a dummy
    /// (zero) signature.
    fn build_chunklist(image: &[u8], chunk_size: usize) -> Vec<u8> {
        let chunks: Vec<&[u8]> = image.chunks(chunk_size).collect();
        let count = chunks.len() as u64;
        let chunk_offset = CHUNKLIST_HEADER_SIZE as u64;
        let sig_offset = chunk_offset + count * CHUNKLIST_ENTRY_SIZE as u64;
        let mut out = Vec::new();
        out.extend_from_slice(&CHUNKLIST_MAGIC.to_le_bytes());
        out.extend_from_slice(&(CHUNKLIST_HEADER_SIZE as u32).to_le_bytes());
        out.extend_from_slice(&[1, 1, 1, 0]);
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&chunk_offset.to_le_bytes());
        out.extend_from_slice(&sig_offset.to_le_bytes());
        for c in &chunks {
            out.extend_from_slice(&(c.len() as u32).to_le_bytes());
            out.extend_from_slice(&Sha256::digest(c));
        }
        out.extend_from_slice(&[0u8; CHUNKLIST_SIGNATURE_SIZE]);
        out
    }

    fn sample_image(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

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

    #[test]
    fn parses_synthetic_chunklist() {
        let image = sample_image(10_000);
        let cl = Chunklist::parse(&build_chunklist(&image, 4096)).unwrap();
        assert_eq!(cl.chunks().len(), 3);
        assert_eq!(cl.total_size(), 10_000);
        assert_eq!(cl.chunks()[2].size, 10_000 - 8192);
        // A zero signature is never valid.
        assert!(cl.verify_apple_signature().is_err());
    }

    #[test]
    fn rejects_malformed_chunklists() {
        let good = build_chunklist(&sample_image(10_000), 4096);
        let mutate = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut v = good.clone();
            f(&mut v);
            Chunklist::parse(&v)
        };
        assert!(mutate(&|v| v[0] = b'X').is_err(), "bad magic");
        assert!(mutate(&|v| v[4] = 40).is_err(), "bad header size");
        assert!(mutate(&|v| v[8] = 2).is_err(), "bad version");
        assert!(mutate(&|v| v[12..20].copy_from_slice(&0u64.to_le_bytes())).is_err(), "zero chunks");
        assert!(mutate(&|v| v[12..20].copy_from_slice(&4u64.to_le_bytes())).is_err(), "count overlaps signature");
        assert!(mutate(&|v| v[12..20].copy_from_slice(&u64::MAX.to_le_bytes())).is_err(), "count overflow");
        assert!(mutate(&|v| v[28..36].copy_from_slice(&10u64.to_le_bytes())).is_err(), "sig offset in header");
        assert!(mutate(&|v| v.push(0)).is_err(), "trailing byte");
        assert!(mutate(&|v| { v.pop(); }).is_err(), "short signature");
        assert!(mutate(&|v| v[36..40].copy_from_slice(&0u32.to_le_bytes())).is_err(), "zero-size chunk");
        assert!(Chunklist::parse(&good[..20]).is_err(), "truncated header");
    }

    #[test]
    fn verifies_real_apple_chunklist_signature() {
        let raw = hex_decode(REAL_SEQUOIA_CHUNKLIST_HEX);
        let cl = Chunklist::parse(&raw).unwrap();
        assert_eq!(cl.chunks().len(), 85);
        cl.verify_apple_signature().unwrap();

        // Any modification of the signed region or the signature must be rejected.
        let mut tampered = raw.clone();
        tampered[40] ^= 1; // first chunk hash
        Chunklist::parse(&tampered).unwrap().verify_apple_signature().unwrap_err();
        let mut tampered = raw.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        Chunklist::parse(&tampered).unwrap().verify_apple_signature().unwrap_err();
    }

    #[test]
    fn chunk_verifier_accepts_exact_image_in_any_split() {
        let image = sample_image(10_000);
        let cl = Chunklist::parse(&build_chunklist(&image, 4096)).unwrap();
        for step in [1usize, 7, 4096, 5000, 10_000] {
            let mut v = cl.verifier();
            for piece in image.chunks(step) {
                v.update(piece).unwrap();
            }
            v.finish().unwrap();
            assert_eq!(v.verified_bytes(), 10_000);
            assert_eq!(v.verified_chunks(), 3);
        }
    }

    #[test]
    fn chunk_verifier_rejects_tampered_short_and_long_images() {
        let image = sample_image(10_000);
        let cl = Chunklist::parse(&build_chunklist(&image, 4096)).unwrap();

        let mut bad = image.clone();
        bad[5000] ^= 0x80;
        let mut v = cl.verifier();
        let err = v.update(&bad).unwrap_err().to_string();
        assert!(err.contains("chunk 2 of 3"), "{err}");

        let mut v = cl.verifier();
        v.update(&image[..9_999]).unwrap();
        assert!(v.finish().is_err(), "truncated image must fail");

        let mut v = cl.verifier();
        v.update(&image).unwrap();
        assert!(v.update(&[0]).is_err(), "trailing data must fail");
    }

    /// Minimal HTTP/1.1 server: serves `chunklist` for paths ending in `.chunklist` and `image`
    /// otherwise (honoring `Range: bytes=N-` when `ranges` is set). Counts image requests.
    async fn serve(
        chunklist: Vec<u8>,
        image: Vec<u8>,
        ranges: bool,
    ) -> (String, Arc<AtomicUsize>, Arc<parking_lot::Mutex<Vec<String>>>) {
        serve_with(chunklist, image, ranges, Fault::None).await
    }

    /// What goes wrong with the image.
    #[derive(Clone, Copy)]
    enum Fault {
        None,
        /// The first answer breaks off after this many bytes.
        CutOnce(usize),
        /// No answer goes past this byte of the image.
        CutAt(usize),
        /// The first answer has this status, and with `true` every other too.
        Status(&'static str, bool),
    }

    async fn serve_with(
        chunklist: Vec<u8>,
        image: Vec<u8>,
        ranges: bool,
        fault: Fault,
    ) -> (String, Arc<AtomicUsize>, Arc<parking_lot::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let image_hits = Arc::new(AtomicUsize::new(0));
        let ranges_seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let (hits, seen) = (image_hits.clone(), ranges_seen.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let (chunklist, image, hits, seen) =
                    (chunklist.clone(), image.clone(), hits.clone(), seen.clone());
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => req.extend_from_slice(&buf[..n]),
                        }
                    }
                    let req = String::from_utf8_lossy(&req).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let range_start = req
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(String::from))
                        .and_then(|r| r.trim_end_matches('-').parse::<usize>().ok());
                    let mut sent = usize::MAX;
                    let (status, extra, body) = if path.ends_with(".chunklist") {
                        ("200 OK", String::new(), chunklist)
                    } else {
                        let first = hits.fetch_add(1, Ordering::SeqCst) == 0;
                        match fault {
                            Fault::CutOnce(n) if first => sent = n,
                            Fault::CutAt(end) => sent = end - range_start.unwrap_or(0),
                            Fault::Status(status, always) if first || always => {
                                let _ = sock.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
                                return;
                            }
                            _ => {}
                        }
                        if let Some(start) = range_start {
                            seen.lock().push(format!("{start}"));
                        }
                        match range_start {
                            Some(start) if ranges && start < image.len() => (
                                "206 Partial Content",
                                format!(
                                    "Content-Range: bytes {start}-{}/{}\r\n",
                                    image.len() - 1,
                                    image.len()
                                ),
                                image[start..].to_vec(),
                            ),
                            _ => ("200 OK", String::new(), image),
                        }
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body[..sent.min(body.len())]).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (base, image_hits, ranges_seen)
    }

    fn test_manifest(base: &str) -> RecoveryImageManifest {
        RecoveryImageManifest {
            release: MacOsRelease::Sequoia,
            board_id: "Mac-7BA5B2D9E42DDD94".into(),
            image_url: format!("{base}/BaseSystem.dmg"),
            image_hash: String::new(),
            chunklist_url: format!("{base}/BaseSystem.chunklist"),
            chunklist_hash: String::new(),
            asset_token: "at".into(),
            chunklist_token: "ct".into(),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wsm-recovery-test-{tag}-{}-{}",
            std::process::id(),
            generate_hex_token(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn run(base: &str, dir: &Path, progress: &mut Vec<(u64, Option<u64>)>) -> Result<DownloadedRecoveryAssets> {
        download_retrying(
            &test_manifest(base),
            dir,
            SignaturePolicy::SkipForTests,
            Duration::from_secs(10),
            Duration::from_millis(1),
            |d, t| progress.push((d, t)),
        )
        .await
    }

    #[tokio::test]
    async fn downloads_verifies_and_renames_atomically() {
        let image = sample_image(50_000);
        let (base, _, _) = serve(build_chunklist(&image, 8192), image.clone(), false).await;
        let dir = temp_dir("ok");
        let mut progress = Vec::new();
        let assets = run(&base, &dir, &mut progress).await.unwrap();
        assert_eq!(std::fs::read(&assets.dmg_path).unwrap(), image);
        assert_eq!(assets.dmg_bytes, 50_000);
        assert!(assets.chunklist_path.is_file());
        assert!(!dir.join("BaseSystem.dmg.part").exists());
        assert!(!dir.join("BaseSystem.chunklist.part").exists());
        assert_eq!(progress.last(), Some(&(50_000, Some(50_000))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tampered_image_never_reaches_final_name() {
        let image = sample_image(50_000);
        let mut served = image.clone();
        served[30_000] ^= 1;
        let (base, hits, _) = serve(build_chunklist(&image, 8192), served, false).await;
        let dir = temp_dir("tamper");
        let err = run(&base, &dir, &mut Vec::new()).await.unwrap_err();
        assert!(format!("{err:#}").contains("SHA-256"), "{err:#}");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "wrong data is not asked for again");
        assert!(!dir.join("BaseSystem.dmg").exists());
        assert!(!dir.join("BaseSystem.chunklist").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wrong_length_image_is_rejected() {
        let image = sample_image(50_000);
        let cl = build_chunklist(&image, 8192);
        for served in [image[..40_000].to_vec(), [image.clone(), vec![0u8; 10]].concat()] {
            let (base, _, _) = serve(cl.clone(), served, false).await;
            let dir = temp_dir("len");
            let err = run(&base, &dir, &mut Vec::new()).await.unwrap_err();
            assert!(format!("{err:#}").contains("size mismatch"), "{err:#}");
            assert!(!dir.join("BaseSystem.dmg").exists());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn resumes_from_verified_prefix_and_discards_bad_tail() {
        let image = sample_image(50_000);
        let (base, hits, ranges) = serve(build_chunklist(&image, 8192), image.clone(), true).await;
        let dir = temp_dir("resume");
        // Two good chunks plus a corrupted partial third chunk left behind by a prior run.
        let mut stale = image[..20_000].to_vec();
        stale[18_000] ^= 0xff;
        std::fs::write(dir.join("BaseSystem.dmg.part"), &stale).unwrap();
        let mut progress = Vec::new();
        let assets = run(&base, &dir, &mut progress).await.unwrap();
        assert_eq!(std::fs::read(&assets.dmg_path).unwrap(), image);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(ranges.lock().as_slice(), ["16384".to_string()]);
        assert_eq!(progress.first(), Some(&(16_384, Some(50_000))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_interrupted_download_goes_on_from_the_last_whole_chunk() {
        let image = sample_image(50_000);
        let dir = temp_dir("cut-once");
        let (base, hits, ranges) =
            serve_with(build_chunklist(&image, 8192), image.clone(), true, Fault::CutOnce(20_000)).await;
        let assets = run(&base, &dir, &mut Vec::new()).await.unwrap();
        assert_eq!(std::fs::read(&assets.dmg_path).unwrap(), image);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert_eq!(ranges.lock().as_slice(), ["16384".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);

        let dir = temp_dir("busy");
        let (base, hits, _) =
            serve_with(build_chunklist(&image, 8192), image.clone(), true, Fault::Status("503 Busy", false)).await;
        run(&base, &dir, &mut Vec::new()).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_download_that_never_gets_further_ends() {
        let image = sample_image(50_000);
        let dir = temp_dir("cut-at");
        let (base, hits, _) =
            serve_with(build_chunklist(&image, 8192), image.clone(), true, Fault::CutAt(20_000)).await;
        let err = run(&base, &dir, &mut Vec::new()).await.unwrap_err();
        assert!(format!("{err:#}").contains("interrupted at byte"), "{err:#}");
        assert_eq!(hits.load(Ordering::SeqCst), ATTEMPTS as usize);
        let part = std::fs::read(dir.join("BaseSystem.dmg.part")).unwrap();
        assert!(part.len() >= 16_384 && part[..] == image[..part.len()], "the next run goes on from here");
        let _ = std::fs::remove_dir_all(&dir);

        let dir = temp_dir("refused");
        let (base, hits, _) =
            serve_with(build_chunklist(&image, 8192), image.clone(), true, Fault::Status("403 Forbidden", true)).await;
        assert!(run(&base, &dir, &mut Vec::new()).await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stale_part_discarded_when_server_ignores_range() {
        let image = sample_image(50_000);
        let (base, _, _) = serve(build_chunklist(&image, 8192), image.clone(), false).await;
        let dir = temp_dir("norange");
        std::fs::write(dir.join("BaseSystem.dmg.part"), &image[..30_000]).unwrap();
        let assets = run(&base, &dir, &mut Vec::new()).await.unwrap();
        assert_eq!(std::fs::read(&assets.dmg_path).unwrap(), image);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn garbage_part_is_discarded() {
        let image = sample_image(50_000);
        let (base, _, ranges) = serve(build_chunklist(&image, 8192), image.clone(), true).await;
        let dir = temp_dir("garbage");
        std::fs::write(dir.join("BaseSystem.dmg.part"), vec![0xAAu8; 70_000]).unwrap();
        let assets = run(&base, &dir, &mut Vec::new()).await.unwrap();
        assert_eq!(std::fs::read(&assets.dmg_path).unwrap(), image);
        assert!(ranges.lock().is_empty(), "no Range request for an unverifiable .part");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
