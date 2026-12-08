use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use wsm_proto::MacAppInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApplePackageKind {
    AppBundle,
    DmgDiskImage,
    PkgInstaller,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageInspection {
    pub path: String,
    pub kind: ApplePackageKind,
    pub size_bytes: u64,
    pub valid_signature: bool,
    pub details: String,
    pub app_info: Option<MacAppInfo>,
}

/// Inspect a `.dmg`, `.pkg`, or `.app` bundle on the host before dispatching to macOS.
pub fn inspect_apple_package(path: &Path) -> Result<PackageInspection> {
    let meta = std::fs::metadata(path)
        .with_context(|| format!("cannot access package '{}'", path.display()))?;

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if meta.is_dir() && ext == "app" {
        let info = parse_app_bundle(path)?;
        return Ok(PackageInspection {
            path: path.display().to_string(),
            kind: ApplePackageKind::AppBundle,
            size_bytes: 0,
            valid_signature: true,
            details: format!("macOS Application Bundle ({} {})", info.bundle_id, info.version),
            app_info: Some(info),
        });
    }

    let size_bytes = meta.len();
    let mut file = File::open(path)?;

    if ext == "pkg" {
        let mut magic = [0u8; 4];
        let valid = file.read_exact(&mut magic).is_ok() && &magic == b"xar!";
        return Ok(PackageInspection {
            path: path.display().to_string(),
            kind: ApplePackageKind::PkgInstaller,
            size_bytes,
            valid_signature: valid,
            details: if valid {
                "Valid Apple XAR .pkg installer archive".into()
            } else {
                "File has .pkg extension but missing 'xar!' header".into()
            },
            app_info: None,
        });
    }

    if ext == "dmg" {
        // UDIF .dmg files end with a 512-byte 'koly' trailer.
        let valid = if size_bytes >= 512 {
            file.seek(SeekFrom::End(-512)).is_ok() && {
                let mut trailer = [0u8; 4];
                file.read_exact(&mut trailer).is_ok() && &trailer == b"koly"
            }
        } else {
            false
        };
        return Ok(PackageInspection {
            path: path.display().to_string(),
            kind: ApplePackageKind::DmgDiskImage,
            size_bytes,
            valid_signature: valid,
            details: if valid {
                "Valid Apple UDIF .dmg disk image (koly trailer verified)".into()
            } else {
                "Raw or unverified .dmg disk image (missing koly trailer)".into()
            },
            app_info: None,
        });
    }

    Ok(PackageInspection {
        path: path.display().to_string(),
        kind: ApplePackageKind::Unknown,
        size_bytes,
        valid_signature: false,
        details: "Unrecognized Apple package format".into(),
        app_info: None,
    })
}

/// Parse a macOS `.app` bundle's `Contents/Info.plist` (XML or binary plist) and extract its icon.
pub fn parse_app_bundle(app_dir: &Path) -> Result<MacAppInfo> {
    let info_plist_path = app_dir.join("Contents").join("Info.plist");
    if !info_plist_path.is_file() {
        bail!(
            "missing Contents/Info.plist inside app bundle '{}'",
            app_dir.display()
        );
    }

    let value = plist::Value::from_file(&info_plist_path)
        .with_context(|| format!("failed to parse {}", info_plist_path.display()))?;
    let dict = value
        .as_dictionary()
        .context("Info.plist root is not a dictionary")?;

    let get_str = |key: &str| -> Option<String> {
        dict.get(key).and_then(|v| v.as_string()).map(String::from)
    };

    let bundle_id = get_str("CFBundleIdentifier").unwrap_or_else(|| "unknown.bundle".into());
    let name = get_str("CFBundleName")
        .or_else(|| {
            app_dir
                .file_stem()
                .and_then(|s| s.to_str())
                .map(String::from)
        })
        .unwrap_or_else(|| bundle_id.clone());
    let display_name = get_str("CFBundleDisplayName");
    let version = get_str("CFBundleShortVersionString")
        .or_else(|| get_str("CFBundleVersion"))
        .unwrap_or_else(|| "1.0".into());
    let executable = get_str("CFBundleExecutable");
    let is_background_only = dict
        .get("LSUIElement")
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);

    // Extract document extensions from CFBundleDocumentTypes
    let mut document_extensions = Vec::new();
    if let Some(doc_types) = dict.get("CFBundleDocumentTypes").and_then(|v| v.as_array()) {
        for item in doc_types {
            if let Some(exts) = item
                .as_dictionary()
                .and_then(|d| d.get("CFBundleTypeExtensions"))
                .and_then(|v| v.as_array())
            {
                for ext in exts {
                    if let Some(s) = ext.as_string() {
                        document_extensions.push(s.to_string());
                    }
                }
            }
        }
    }

    // Attempt to extract PNG icon from Resources/<CFBundleIconFile>.icns
    let icon_png = get_str("CFBundleIconFile").and_then(|icon_name| {
        let mut fname = icon_name;
        if !fname.ends_with(".icns") {
            fname.push_str(".icns");
        }
        let icns_path = app_dir.join("Contents").join("Resources").join(fname);
        let bytes = std::fs::read(icns_path).ok()?;
        extract_png_from_icns(&bytes)
    });

    Ok(MacAppInfo {
        bundle_id,
        name,
        display_name,
        version,
        bundle_path: app_dir.display().to_string(),
        executable,
        icon_png,
        document_extensions,
        is_background_only,
    })
}

/// Extract the highest-resolution embedded PNG image from an Apple `.icns` container.
pub fn extract_png_from_icns(icns_bytes: &[u8]) -> Option<Vec<u8>> {
    if icns_bytes.len() < 8 || &icns_bytes[0..4] != b"icns" {
        return None;
    }

    // Preference order: 1024px (ic10) -> 512px (ic09) -> 256px (ic08) -> 128px (ic07) -> smaller PNG chunks
    const PRIORITY: [&[u8; 4]; 7] = [
        b"ic10", b"ic09", b"ic08", b"ic07", b"icp6", b"icp5", b"icp4",
    ];
    const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    let mut best: Option<(usize, Vec<u8>)> = None;
    let mut offset = 8usize;
    while offset + 8 <= icns_bytes.len() {
        let tag = &icns_bytes[offset..offset + 4];
        let chunk_len = u32::from_be_bytes([
            icns_bytes[offset + 4],
            icns_bytes[offset + 5],
            icns_bytes[offset + 6],
            icns_bytes[offset + 7],
        ]) as usize;
        if chunk_len < 8 || offset + chunk_len > icns_bytes.len() {
            break;
        }
        let payload = &icns_bytes[offset + 8..offset + chunk_len];
        if payload.len() >= 8 && payload[..8] == PNG_SIG {
            let rank = PRIORITY
                .iter()
                .position(|p| p.as_slice() == tag)
                .unwrap_or(PRIORITY.len());
            let should_replace = best.as_ref().map(|(r, _)| rank < *r).unwrap_or(true);
            if should_replace {
                best = Some((rank, payload.to_vec()));
            }
        }
        offset += chunk_len;
    }

    best.map(|(_, png)| png)
}

/// Wrap raw PNG bytes into a valid Windows `.ico` container (supported by Vista+ / Win10 / Win11).
pub fn wrap_png_as_ico(png_bytes: &[u8]) -> Vec<u8> {
    let mut ico = Vec::with_capacity(22 + png_bytes.len());
    // ICONDIR (6 bytes)
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    ico.extend_from_slice(&1u16.to_le_bytes()); // count = 1
    // ICONDIRENTRY (16 bytes)
    ico.push(0); // width (0 = 256px)
    ico.push(0); // height (0 = 256px)
    ico.push(0); // color palette
    ico.push(0); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // color planes
    ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
    ico.extend_from_slice(&(png_bytes.len() as u32).to_le_bytes()); // image size
    ico.extend_from_slice(&22u32.to_le_bytes()); // offset to PNG data
    ico.extend_from_slice(png_bytes);
    ico
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_png_from_icns_and_wraps_ico() {
        let fake_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
        let chunk_len = (8 + fake_png.len()) as u32;
        let total_len = 8 + chunk_len;
        let mut icns = Vec::new();
        icns.extend_from_slice(b"icns");
        icns.extend_from_slice(&total_len.to_be_bytes());
        icns.extend_from_slice(b"ic08");
        icns.extend_from_slice(&chunk_len.to_be_bytes());
        icns.extend_from_slice(&fake_png);

        let extracted = extract_png_from_icns(&icns).unwrap();
        assert_eq!(extracted, fake_png);

        let ico = wrap_png_as_ico(&extracted);
        assert_eq!(&ico[0..6], &[0, 0, 1, 0, 1, 0]);
        assert_eq!(&ico[22..], fake_png.as_slice());
    }
}
