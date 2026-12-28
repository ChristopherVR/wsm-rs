//! Create and maintain Orchard's WSL distribution (see `wsm_core::wsl`).
//!
//! The base is Alpine Linux's minimal root file system (about 3 MB), checked against the
//! SHA-256 Alpine publishes next to it; QEMU and its modules come from Alpine's package
//! repositories, whose packages `apk` verifies with Alpine's signing keys.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use wsm_core::locale::{FormatMessage, render};
use wsm_core::wsl::{self, DISTRO, STORE_LINUX};

const ALPINE_RELEASES: &str = "https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/x86_64/";

/// Alpine packages: QEMU with the modules Orchard's command line loads (GTK window through
/// WSLg, PulseAudio through WSLg, USB passthrough), `bash` for the USB and KVM helpers and
/// `socat` for the QMP relay.
pub const PACKAGES: &[&str] = &[
    "qemu-system-x86_64",
    "qemu-img",
    "qemu-ui-gtk",
    "qemu-audio-pa",
    "qemu-hw-usb-host",
    "qemu-hw-display-virtio-vga",
    "bash",
    "socat",
];

/// QEMU devices Orchard's command line uses; checked after the packages are installed.
pub const REQUIRED_DEVICES: &[&str] = &[
    "isa-applesmc",
    "ich9-ahci",
    "ide-hd",
    "vmxnet3",
    "qemu-xhci",
    "usb-kbd",
    "usb-tablet",
    "usb-storage",
    "usb-host",
    "vmware-svga",
];

/// The minirootfs entry of Alpine's `latest-releases.yaml`: (file name, SHA-256 hex).
pub fn parse_latest_releases(yaml: &str) -> Option<(String, String)> {
    for entry in yaml.split("\n-") {
        let field = |key: &str| {
            entry.lines().find_map(|l| {
                let l = l.trim();
                l.strip_prefix(key)
                    .and_then(|r| r.strip_prefix(':'))
                    .map(|v| v.trim().trim_matches('"').to_string())
            })
        };
        if field("flavor").as_deref() != Some("alpine-minirootfs") {
            continue;
        }
        let file = field("file")?;
        let sha = field("sha256")?.to_ascii_lowercase();
        let safe = file.ends_with(".tar.gz")
            && file.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c));
        if safe && sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some((file, sha));
        }
    }
    None
}

/// What `wsm wsl status` reports.
#[derive(Debug, Clone)]
pub struct Status {
    pub registered: bool,
    pub ready: bool,
    pub in_use: bool,
    pub qemu_version: Option<String>,
    pub install_dir: PathBuf,
}

pub fn status() -> Status {
    let registered = wsl::installed_distros().iter().any(|d| d.eq_ignore_ascii_case(DISTRO));
    let ready = wsl::ready_marker().is_file();
    Status {
        registered,
        ready,
        in_use: wsl::distro().as_deref() == Some(DISTRO),
        qemu_version: std::fs::read_to_string(wsl::ready_marker()).ok().map(|s| s.trim().to_string()),
        install_dir: wsl::install_dir(),
    }
}

fn run(cmd: &mut Command, failure: &str) -> Result<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.env("WSL_UTF8", "1").output().with_context(|| failure.to_owned())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace('\0', "");
    if !out.status.success() {
        let err = format!("{}{}", text(&out.stdout), text(&out.stderr));
        let tail: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).rev().take(6).collect();
        bail!("{failure}: {}", tail.into_iter().rev().collect::<Vec<_>>().join(" / "));
    }
    Ok(text(&out.stdout))
}

fn in_distro(script: &str, failure: &str) -> Result<String> {
    run(Command::new("wsl.exe").args(["-d", DISTRO, "-u", "root", "-e", "sh", "-c", script]), failure)
}

/// Create (or finish creating) the distribution. `log` receives progress lines.
pub async fn install(log: impl Fn(&str)) -> Result<()> {
    install_with(log, render).await
}

pub async fn install_with(log: impl Fn(&str), msg: FormatMessage) -> Result<()> {
    ensure!(cfg!(windows), "{}", msg("Orchard's WSL distribution is only used on Windows hosts", &[]));
    let dir = wsl::install_dir();
    std::fs::create_dir_all(&dir).with_context(|| msg("could not create the folder {}", &[&dir.display()]))?;
    let registered = wsl::installed_distros().iter().any(|d| d.eq_ignore_ascii_case(DISTRO));
    if registered && !dir.join("ext4.vhdx").is_file() {
        bail!(
            "{}", msg("a WSL distribution named {} already exists outside {}. Rename it or remove it first.", &[&DISTRO, &dir.display()])
        );
    }
    if !registered {
        log(&msg("Downloading Alpine Linux (minimal root file system)...", &[]));
        let tar = download_rootfs(&dir, msg).await?;
        log(&msg("Creating the {} WSL distribution in {}...", &[&DISTRO, &dir.display()]));
        let r = run(
            Command::new("wsl.exe").arg("--import").arg(DISTRO).arg(&dir).arg(&tar).args(["--version", "2"]),
            &msg("could not create the WSL distribution", &[]),
        );
        let _ = std::fs::remove_file(&tar);
        r?;
        // Space freed inside (a deleted macOS disk) goes back to Windows. Needs WSL 2.0.
        let _ = run(
            Command::new("wsl.exe").args(["--manage", DISTRO, "--set-sparse", "true", "--allow-unsafe"]),
            "make the disk sparse",
        );
    }
    log(&msg("Installing QEMU from Alpine's packages...", &[]));
    let script = format!(
        "set -e; apk add --no-cache -q {pk} >/dev/null; mkdir -p {STORE_LINUX}/images {STORE_LINUX}/recovery; chmod 755 {STORE_LINUX}; qemu-system-x86_64 --version | head -1",
        pk = PACKAGES.join(" ")
    );
    let version = in_distro(&script, &msg("could not install QEMU in the WSL distribution", &[]))?;
    let version = version.lines().last().unwrap_or_default().trim().to_string();
    let devices = in_distro("qemu-system-x86_64 -device help 2>&1", &msg("could not list QEMU devices", &[]))?;
    let missing: Vec<&str> = REQUIRED_DEVICES
        .iter()
        .copied()
        .filter(|d| !devices.contains(&format!("name \"{d}\"")))
        .collect();
    ensure!(
        missing.is_empty(),
        "{}", msg("QEMU in the WSL distribution lacks the following devices: {}", &[&missing.join(", ")])
    );
    std::fs::write(wsl::ready_marker(), format!("{version}\n"))?;
    wsl::refresh();
    log(&msg("Ready: {}", &[&version]));
    Ok(())
}

async fn download_rootfs(dir: &Path, msg: FormatMessage) -> Result<PathBuf> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(600))
        .build()?;
    let yaml = client
        .get(format!("{ALPINE_RELEASES}latest-releases.yaml"))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await
        .with_context(|| msg("could not read Alpine's release list", &[]))?;
    let (file, sha) = parse_latest_releases(&yaml).with_context(|| msg("Alpine's release list has no minimal root file system", &[]))?;
    let gz = client
        .get(format!("{ALPINE_RELEASES}{file}"))
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await
        .with_context(|| msg("could not download {}", &[&file]))?;
    ensure!(gz.len() < 64 << 20, "{}", msg("{} is unexpectedly large", &[&file]));
    let got = Sha256::digest(&gz).iter().map(|b| format!("{b:02x}")).collect::<String>();
    ensure!(
        got == sha,
        "{}", msg("{} does not match Alpine's SHA-256 (got {}, expected {})", &[&file, &got, &sha])
    );
    // `wsl --import` takes a plain tar on every WSL version.
    let mut tar = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&gz[..]), &mut tar)
        .with_context(|| msg("{} is not a valid gzip file", &[&file]))?;
    let path = dir.join("rootfs.tar");
    std::fs::write(&path, tar)?;
    Ok(path)
}

/// Copy `$1` to `$2`. The copy is on the drive before it gets its name, and the name before the
/// script ends: `wsm wsl move-disk --delete-original` deletes the only other copy right after.
const COPY: &str = "set -e; mkdir -p \"$(dirname \"$2\")\"; cp --sparse=always \"$1\" \"$2.part\" 2>/dev/null || cp \"$1\" \"$2.part\"; sync; mv \"$2.part\" \"$2\"; sync";

/// Copy `src` (any Windows path) into the distribution's store as `rel` (`images/macos.qcow2`)
/// with Linux `cp`, and return its Windows path. Copies over WSL's file sharing at most once.
pub fn copy_into_store(src: &Path, rel: &str) -> Result<PathBuf> {
    copy_into_store_with(src, rel, render)
}

pub fn copy_into_store_with(src: &Path, rel: &str, msg: FormatMessage) -> Result<PathBuf> {
    ensure!(!rel.contains("..") && !rel.starts_with('/'), "{}", msg("invalid storage path: {}", &[&rel]));
    let dest = format!("{STORE_LINUX}/{rel}");
    run(
        Command::new("wsl.exe")
            .args(["-d", DISTRO, "-u", "root", "-e", "sh", "-c", COPY, "orchard-copy"])
            .arg(wsl::linux_path(src))
            .arg(&dest),
        &msg("could not copy the file to the WSL distribution", &[]),
    )?;
    Ok(wsl::unc_path(DISTRO, &dest))
}

/// Remove the distribution and everything in it (its macOS disks too).
pub fn uninstall() -> Result<()> {
    uninstall_with(render)
}

pub fn uninstall_with(msg: FormatMessage) -> Result<()> {
    run(
        Command::new("wsl.exe").args(["--unregister", DISTRO]),
        &msg("could not remove the WSL distribution", &[]),
    )?;
    let _ = std::fs::remove_file(wsl::ready_marker());
    wsl::refresh();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_store_errors_keep_the_callers_path() {
        let source = Path::new("macos.qcow2");
        let rel = "../images/test-{}.qcow2";
        let err = copy_into_store_with(source, rel, |_, values| render("Path [{}]", values));
        assert_eq!(err.unwrap_err().to_string(), format!("Path [{rel}]"));
        let err = copy_into_store(source, rel);
        assert_eq!(err.unwrap_err().to_string(), format!("invalid storage path: {rel}"));
    }

    #[test]
    fn a_copy_is_on_the_drive_before_it_counts() {
        let steps: Vec<&str> = COPY.split("; ").collect();
        assert_eq!(steps[steps.len() - 3..], ["sync", "mv \"$2.part\" \"$2\"", "sync"]);
        assert_eq!(steps[0], "set -e", "a failed copy or sync must not reach the mv");
    }

    #[cfg(unix)]
    #[test]
    fn the_copy_script_copies() {
        let dir = std::env::temp_dir().join(format!("wsm-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (src, dst) = (dir.join("a b.qcow2"), dir.join("images").join("macos.qcow2"));
        let copy = || Command::new("sh").args(["-c", COPY, "orchard-copy"]).arg(&src).arg(&dst).status().unwrap();
        assert!(!copy().success() && !dst.exists());
        std::fs::write(&src, b"disk").unwrap();
        assert!(copy().success());
        assert_eq!(std::fs::read(&dst).unwrap(), b"disk");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finds_the_minirootfs_in_alpines_release_list() {
        let yaml = "---\n-\n  title: \"Standard\"\n  flavor: alpine-standard\n  file: alpine-standard-3.23.0-x86_64.iso\n  sha256: 00\n\
-\n  title: \"Mini root filesystem\"\n  branch: v3.23\n  arch: x86_64\n  version: 3.23.0\n  flavor: alpine-minirootfs\n  file: alpine-minirootfs-3.23.0-x86_64.tar.gz\n  \
sha256: 9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08\n  size: 3500000\n";
        let (file, sha) = parse_latest_releases(yaml).unwrap();
        assert_eq!(file, "alpine-minirootfs-3.23.0-x86_64.tar.gz");
        assert_eq!(sha, "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08");
        assert!(parse_latest_releases("-\n  flavor: alpine-minirootfs\n  file: ../x.tar.gz\n  sha256: 00\n").is_none());
    }
}
