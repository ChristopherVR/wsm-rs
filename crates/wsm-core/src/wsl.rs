//! Orchard's own WSL distribution (Windows, WSL2 backend).
//!
//! QEMU used to run in the user's default WSL distribution, with the macOS disk on the Windows
//! drive. WSL reaches Windows drives (`/mnt/c`) through a file-sharing protocol that is several
//! times slower than its own ext4 disk (about 160x for small random reads, 5x for writes, as
//! measured on a Ryzen 9800X3D with an NVMe drive), and distributions ship old QEMUs (Ubuntu
//! 22.04: 6.2). `wsm wsl install` creates a small Alpine Linux distribution named `Orchard`
//! with a current QEMU, whose disk file lives in Orchard's data folder; the macOS disk and the
//! recovery image go on its ext4 file system.
//!
//! Files inside it are named with Windows UNC paths (`\\wsl.localhost\Orchard\var\lib\orchard\
//! images\macos.qcow2`), so Windows code that only reads sizes or copies files keeps working,
//! and [`linux_path`] turns them back into Linux paths for QEMU.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// The distribution's name.
pub const DISTRO: &str = "Orchard";

/// Where Orchard keeps its fast files inside the distribution.
pub const STORE_LINUX: &str = "/var/lib/orchard";

/// `<data>/wsl/Orchard`: the distribution's disk file (`ext4.vhdx`) and its ready marker.
pub fn install_dir() -> PathBuf {
    crate::default_data_dir().join("wsl").join(DISTRO)
}

/// Written once the distribution has QEMU and the tools Orchard needs.
pub fn ready_marker() -> PathBuf {
    install_dir().join("orchard-ready")
}

/// The distribution Orchard runs QEMU in: `WSM_WSL_DISTRO` when set (empty means the default
/// distribution), else `Orchard` when it is installed and ready, else the default distribution.
/// Decided once per process, and again after [`refresh`].
pub fn distro() -> Option<String> {
    if let Some(d) = CHOSEN.read().ok().and_then(|c| c.clone()) {
        return d;
    }
    let d = detect();
    if let Ok(mut c) = CHOSEN.write() {
        *c = Some(d.clone());
    }
    d
}

static CHOSEN: RwLock<Option<Option<String>>> = RwLock::new(None);

/// Decide again (after the distribution was installed or removed by this process).
pub fn refresh() {
    if let Ok(mut c) = CHOSEN.write() {
        *c = None;
    }
}

fn detect() -> Option<String> {
    if let Ok(v) = std::env::var("WSM_WSL_DISTRO") {
        let v = v.trim().to_string();
        return (!v.is_empty()).then_some(v);
    }
    if !cfg!(windows) || !ready_marker().is_file() {
        return None;
    }
    installed_distros().iter().any(|d| d.eq_ignore_ascii_case(DISTRO)).then(|| DISTRO.to_string())
}

/// Registered WSL distributions (`wsl --list --quiet`).
pub fn installed_distros() -> Vec<String> {
    let Ok(out) = std::process::Command::new("wsl.exe")
        .args(["--list", "--quiet"])
        .env("WSL_UTF8", "1")
        .output()
    else {
        return Vec::new();
    };
    parse_distro_list(&out.stdout)
}

/// `wsl --list --quiet` prints UTF-16 unless `WSL_UTF8=1` is honoured (older WSL): accept both.
pub fn parse_distro_list(raw: &[u8]) -> Vec<String> {
    let text = if raw.len() >= 2 && raw.iter().skip(1).step_by(2).filter(|&&b| b == 0).count() * 2 >= raw.len() / 2 {
        let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };
    text.lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0').to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Arguments that select the distribution, to put first on a `wsl` command line.
pub fn select_args() -> Vec<String> {
    distro().map(|d| vec!["-d".to_string(), d]).unwrap_or_default()
}

/// Which distribution the QEMU serving QMP at `socket` (a WSL path) runs in, as recorded by
/// wsmd when it started it. `<data>/run/<socket file name>.distro` holds the name, or nothing
/// for the default distribution.
fn qmp_record(socket: &str) -> PathBuf {
    let name = socket.rsplit('/').next().unwrap_or(socket);
    crate::default_data_dir().join("run").join(format!("{name}.distro"))
}

/// Record the distribution a QEMU serving QMP at `socket` was started in.
pub fn record_qmp_distro(socket: &str, distro: Option<&str>) {
    let path = qmp_record(socket);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, distro.unwrap_or(""));
}

/// `wsl` with the distribution that runs the QEMU serving QMP at `socket`. With no record the
/// VM was started by an older wsmd, which always used the default distribution.
pub fn qmp_command(socket: &str) -> std::process::Command {
    let mut c = std::process::Command::new("wsl");
    if let Ok(d) = std::fs::read_to_string(qmp_record(socket))
        && !d.trim().is_empty()
    {
        c.args(["-d", d.trim()]);
    }
    c
}

/// `wsl` with the distribution selected.
pub fn command() -> std::process::Command {
    let mut c = std::process::Command::new("wsl");
    c.args(select_args());
    c
}

/// The Windows path of the fast store, when Orchard's distribution is in use.
pub fn store_dir() -> Option<PathBuf> {
    (distro().as_deref() == Some(DISTRO)).then(|| unc_path(DISTRO, STORE_LINUX))
}

/// `\\wsl.localhost\<distro>\<linux path>`.
pub fn unc_path(distro: &str, linux: &str) -> PathBuf {
    PathBuf::from(format!(r"\\wsl.localhost\{distro}{}", linux.replace('/', r"\")))
}

/// The Linux path of `path` inside the distribution QEMU runs in: `\\wsl.localhost\<d>\x` and
/// `\\wsl$\<d>\x` become `/x`, `C:\x` becomes `/mnt/c/x`; anything else is returned with `/`
/// separators.
pub fn linux_path(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let s = s.strip_prefix("//?/UNC/").map(|r| format!("//{r}")).unwrap_or(s);
    let s = s.strip_prefix("//?/").map(str::to_string).unwrap_or(s);
    for host in ["//wsl.localhost/", "//wsl$/"] {
        if let Some(rest) = strip_prefix_ignore_case(&s, host) {
            return match rest.find('/') {
                Some(i) => rest[i..].to_string(),
                None => "/".to_string(),
            };
        }
    }
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        let drive = (b[0] as char).to_ascii_lowercase();
        return format!("/mnt/{drive}/{}", s[2..].trim_start_matches('/'));
    }
    s
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix)).then(|| &s[prefix.len()..])
}

/// Whether `path` is inside a WSL distribution (a `\\wsl.localhost\` or `\\wsl$\` path).
pub fn is_in_distro(path: &Path) -> bool {
    let s = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    let s = s.strip_prefix("//?/unc/").map(|r| format!("//{r}")).unwrap_or(s);
    s.starts_with("//wsl.localhost/") || s.starts_with("//wsl$/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_map_into_the_distribution() {
        assert_eq!(linux_path(Path::new(r"\\wsl.localhost\Orchard\var\lib\orchard\images\macos.qcow2")), "/var/lib/orchard/images/macos.qcow2");
        assert_eq!(linux_path(Path::new(r"\\wsl$\Orchard\var\lib\x.img")), "/var/lib/x.img");
        assert_eq!(linux_path(Path::new(r"\\?\UNC\wsl.localhost\Orchard\a")), "/a");
        assert_eq!(linux_path(Path::new(r"\\WSL.LOCALHOST\Orchard")), "/");
        assert_eq!(linux_path(Path::new(r"C:\Users\me\data,x\OVMF.fd")), "/mnt/c/Users/me/data,x/OVMF.fd");
        assert_eq!(linux_path(Path::new(r"\\?\D:\x")), "/mnt/d/x");
        assert_eq!(linux_path(Path::new("/usr/share/OVMF.fd")), "/usr/share/OVMF.fd");
        assert_eq!(unc_path(DISTRO, "/var/lib/orchard"), PathBuf::from(r"\\wsl.localhost\Orchard\var\lib\orchard"));
        assert!(is_in_distro(Path::new(r"\\wsl.localhost\Orchard\x")));
        assert!(is_in_distro(Path::new(r"\\?\UNC\wsl$\Orchard\x")));
        assert!(!is_in_distro(Path::new(r"C:\x")));
    }

    #[test]
    fn distro_list_in_utf16_and_utf8() {
        let utf16: Vec<u8> = "\u{feff}Ubuntu\r\nOrchard\r\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(parse_distro_list(&utf16), ["Ubuntu", "Orchard"]);
        assert_eq!(parse_distro_list(b"Ubuntu\nOrchard\n\n"), ["Ubuntu", "Orchard"]);
        assert!(parse_distro_list(b"").is_empty());
    }
}
