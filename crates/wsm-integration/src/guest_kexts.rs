//! reims-vgpu's macOS drivers for its own GPU device (`reims-graphics-pci`): the kexts an
//! x86-64 guest's OpenCore image loads, as reims-vgpu describes them in `set.toml` beside the
//! bundles (`guest/prebuilt` in its tree, `guest` in Orchard's copy of its runtime).
//!
//! `set.toml` lists one `[[kext]]` per OpenCore `Kernel > Add` entry, in load order, with
//! OpenCore's own keys and the SHA-256 of each executable. Orchard reads the set, checks each
//! executable against its hash, and puts the bundles into `EFI/OC/Kexts` with an entry each.
//! One of them (RgfxGate) installs the Metal driver bundle inside macOS, so nothing else is
//! needed in the guest.
//!
//! Since 2026-12-23 the set also holds drivers for reims-vgpu's virtual Wi-Fi card, which
//! Orchard's VM does not have. They are left out, as reims-vgpu's own tool leaves them out of a VM
//! without that card.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use plist::{Dictionary, Value};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The file describing the set, beside the bundles.
pub const SET_FILE: &str = "set.toml";
/// The only `format` of [`SET_FILE`] Orchard reads.
const SET_FORMAT: u32 = 1;
/// Largest file Orchard copies out of a bundle; the real ones are a few MiB at most.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct SetFile {
    format: u32,
    #[serde(default)]
    kext: Vec<KextEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct KextEntry {
    bundle_path: String,
    executable_path: String,
    plist_path: String,
    #[serde(default = "default_arch")]
    arch: String,
    #[serde(default)]
    min_kernel: String,
    #[serde(default)]
    max_kernel: String,
    #[serde(default)]
    comment: String,
    #[serde(rename = "sha256")]
    sha256: String,
}

fn default_arch() -> String {
    "x86_64".into()
}

/// Whether the kext in `bundle` drives a device Orchard's VM has: all but reims-vgpu's Wi-Fi
/// drivers (`ReimsWlan.kext`, `ReimsWlan15.kext`, `ReimsWlanAwdl.kext`, ...).
fn is_for_orchard(bundle: &str) -> bool {
    !bundle.to_ascii_lowercase().starts_with("reimswlan")
}

/// One kext of the set, with every file of its bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestKext {
    /// `Graft.kext`.
    pub bundle: String,
    /// `Contents/MacOS/Graft`.
    pub executable: String,
    /// `Contents/Info.plist`.
    pub plist: String,
    pub arch: String,
    pub min_kernel: String,
    pub max_kernel: String,
    pub comment: String,
    /// Paths inside the bundle (forward slashes) and their bytes.
    pub files: Vec<(String, Vec<u8>)>,
}

impl GuestKext {
    /// The OpenCore `Kernel > Add` entry that loads it.
    pub fn add_entry(&self) -> Value {
        let mut d = Dictionary::new();
        d.insert("Arch".into(), Value::String(self.arch.clone()));
        d.insert("BundlePath".into(), Value::String(self.bundle.clone()));
        d.insert(
            "Comment".into(),
            Value::String(format!("reims-vgpu: {}", self.comment)),
        );
        d.insert("Enabled".into(), Value::Boolean(true));
        d.insert("ExecutablePath".into(), Value::String(self.executable.clone()));
        d.insert("MaxKernel".into(), Value::String(self.max_kernel.clone()));
        d.insert("MinKernel".into(), Value::String(self.min_kernel.clone()));
        d.insert("PlistPath".into(), Value::String(self.plist.clone()));
        Value::Dictionary(d)
    }

    /// The bundle's files as paths in the EFI System Partition.
    pub fn esp_files(&self) -> impl Iterator<Item = (String, Vec<u8>)> + '_ {
        self.files
            .iter()
            .map(|(p, b)| (format!("EFI/OC/Kexts/{}/{p}", self.bundle), b.clone()))
    }
}

/// Read the kexts for Orchard's VM from the set in `dir` ([`SET_FILE`] and the bundles beside it). Every executable must match
/// its SHA-256, and every path must stay inside `dir`.
pub fn read_set(dir: &Path) -> Result<Vec<GuestKext>> {
    let set_path = dir.join(SET_FILE);
    let text = std::fs::read_to_string(&set_path)
        .with_context(|| format!("failed to read {}", set_path.display()))?;
    let set: SetFile =
        toml::from_str(&text).with_context(|| format!("{} is not a kext set", set_path.display()))?;
    if set.format != SET_FORMAT {
        bail!(
            "{} has format {}, and this Orchard reads format {SET_FORMAT}: update Orchard",
            set_path.display(),
            set.format
        );
    }
    let kexts: Vec<_> = set.kext.iter().filter(|k| is_for_orchard(&k.bundle_path)).collect();
    if kexts.is_empty() {
        bail!("{} lists no kexts", set_path.display());
    }
    kexts.into_iter().map(|k| read_kext(dir, k)).collect()
}

fn read_kext(dir: &Path, k: &KextEntry) -> Result<GuestKext> {
    for p in [&k.bundle_path, &k.executable_path, &k.plist_path] {
        if !is_plain_relative(p) {
            bail!("the kext set names an unsafe path: {p}");
        }
    }
    let bundle_dir = dir.join(&k.bundle_path);
    let mut files = Vec::new();
    collect_files(&bundle_dir, &bundle_dir, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let exe = files
        .iter()
        .find(|(p, _)| *p == k.executable_path)
        .with_context(|| format!("{} has no {}", bundle_dir.display(), k.executable_path))?;
    let got: String = Sha256::digest(&exe.1).iter().map(|b| format!("{b:02x}")).collect();
    if !got.eq_ignore_ascii_case(&k.sha256) {
        bail!(
            "{}/{} does not match the kext set (SHA-256 {got}, expected {})",
            k.bundle_path,
            k.executable_path,
            k.sha256
        );
    }
    if !files.iter().any(|(p, _)| *p == k.plist_path) {
        bail!("{} has no {}", bundle_dir.display(), k.plist_path);
    }
    Ok(GuestKext {
        bundle: k.bundle_path.clone(),
        executable: k.executable_path.clone(),
        plist: k.plist_path.clone(),
        arch: k.arch.clone(),
        min_kernel: k.min_kernel.clone(),
        max_kernel: k.max_kernel.clone(),
        comment: k.comment.clone(),
        files,
    })
}

/// A relative path of plain names: no root, drive, `..` or `.`.
fn is_plain_relative(p: &str) -> bool {
    !p.is_empty()
        && !p.contains('\\')
        && !p.contains(':')
        && p.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    let entries =
        std::fs::read_dir(dir).with_context(|| format!("failed to read {}", dir.display()))?;
    for e in entries {
        let e = e?;
        let ty = e.file_type()?;
        let path: PathBuf = e.path();
        if ty.is_symlink() {
            bail!("{} is a link; the kext set holds plain files", path.display());
        }
        if ty.is_dir() {
            collect_files(root, &path, out)?;
            continue;
        }
        if e.metadata()?.len() > MAX_FILE_BYTES {
            bail!("{} is too large for a kext", path.display());
        }
        let rel = path
            .strip_prefix(root)
            .context("kext file outside its bundle")?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let bytes = std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
        out.push((rel, bytes));
    }
    Ok(())
}

/// Copy the set in `from` (as [`read_set`] checks it) into `to`, replacing what is there.
pub fn copy_set(from: &Path, to: &Path) -> Result<Vec<GuestKext>> {
    let kexts = read_set(from)?;
    if to.exists() {
        std::fs::remove_dir_all(to).with_context(|| format!("failed to clear {}", to.display()))?;
    }
    for k in &kexts {
        for (rel, bytes) in &k.files {
            let dst = to.join(&k.bundle).join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dst, bytes).with_context(|| format!("failed to write {}", dst.display()))?;
        }
    }
    std::fs::copy(from.join(SET_FILE), to.join(SET_FILE))?;
    Ok(kexts)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Writes a one-kext set into a new directory and returns it.
    pub(crate) fn fake_set(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wsm-kexts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = b"fake kext binary";
        let sum: String = Sha256::digest(exe).iter().map(|b| format!("{b:02x}")).collect();
        std::fs::create_dir_all(dir.join("Graft.kext/Contents/MacOS")).unwrap();
        std::fs::write(dir.join("Graft.kext/Contents/MacOS/Graft"), exe).unwrap();
        std::fs::write(dir.join("Graft.kext/Contents/Info.plist"), b"<plist/>").unwrap();
        std::fs::write(
            dir.join(SET_FILE),
            format!(
                "format = 1\n[[kext]]\nBundlePath = \"Graft.kext\"\nExecutablePath = \"Contents/MacOS/Graft\"\n\
                 PlistPath = \"Contents/Info.plist\"\nArch = \"x86_64\"\nMinKernel = \"20.0.0\"\nMaxKernel = \"\"\n\
                 Comment = \"Binds\"\nsha256 = \"{sum}\"\n"
            ),
        )
        .unwrap();
        dir
    }

    #[test]
    fn reads_and_copies_a_set() {
        let dir = fake_set("read");
        let set = read_set(&dir).unwrap();
        assert_eq!(set.len(), 1);
        assert_eq!(set[0].bundle, "Graft.kext");
        assert_eq!(set[0].min_kernel, "20.0.0");
        let names: Vec<_> = set[0].esp_files().map(|(p, _)| p).collect();
        assert_eq!(
            names,
            [
                "EFI/OC/Kexts/Graft.kext/Contents/Info.plist",
                "EFI/OC/Kexts/Graft.kext/Contents/MacOS/Graft"
            ]
        );
        let entry = set[0].add_entry();
        let d = entry.as_dictionary().unwrap();
        assert_eq!(d.get("Enabled"), Some(&Value::Boolean(true)));
        assert_eq!(d.get("BundlePath").and_then(Value::as_string), Some("Graft.kext"));

        let copy = dir.with_extension("copy");
        copy_set(&dir, &copy).unwrap();
        assert_eq!(read_set(&copy).unwrap(), set);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&copy);
    }

    #[test]
    fn leaves_out_the_wifi_drivers() {
        let dir = fake_set("wifi");
        let set = std::fs::read_to_string(dir.join(SET_FILE)).unwrap();
        let entry = set.split_once("[[kext]]").unwrap().1;
        let mut with_wifi = set.clone();
        for name in ["ReimsWlanAwdl.kext", "ReimsWlan.kext", "ReimsWlan15.kext"] {
            with_wifi += &format!("[[kext]]{}", entry.replace("Graft.kext", name));
        }
        std::fs::write(dir.join(SET_FILE), with_wifi).unwrap();
        // Their bundles are not even there: Orchard does not read them.
        let copy = dir.with_extension("copy");
        for kexts in [read_set(&dir).unwrap(), copy_set(&dir, &copy).unwrap(), read_set(&copy).unwrap()] {
            assert_eq!(kexts.iter().map(|k| k.bundle.as_str()).collect::<Vec<_>>(), ["Graft.kext"]);
        }
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&copy);
    }

    #[test]
    fn refuses_a_changed_kext_and_unsafe_paths() {
        let dir = fake_set("bad");
        std::fs::write(dir.join("Graft.kext/Contents/MacOS/Graft"), b"other").unwrap();
        let err = read_set(&dir).unwrap_err().to_string();
        assert!(err.contains("does not match"), "{err}");
        assert!(!is_plain_relative("../x.kext"));
        assert!(!is_plain_relative("C:/x"));
        assert!(!is_plain_relative("/abs"));
        assert!(is_plain_relative("Contents/MacOS/Graft"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
