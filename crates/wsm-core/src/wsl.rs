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
        let units: Vec<u16> = raw.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect();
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

/// Shell script (run as root) that makes `/dev/kvm` exist and exits 0 when it does. WSL kernels
/// from 6.18 build KVM as modules and load neither `kvm_amd` nor `kvm_intel` at boot, so
/// `/dev/kvm` is missing until one is loaded, though nested virtualization works.
pub const LOAD_KVM_SCRIPT: &str =
    "[ -e /dev/kvm ] || modprobe kvm_amd 2>/dev/null || modprobe kvm_intel 2>/dev/null; [ -e /dev/kvm ]";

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

/// The hidden first argument `wsm` and `wsmd` answer before anything else: `<RELAY_ARG> <port>`
/// copies stdin and stdout to a TCP connection to `127.0.0.1:<port>` (see [`guest_forwards`]).
pub const RELAY_ARG: &str = "__orchard-tcp-relay";

/// QEMU `-netdev user` options that carry macOS's connections to `10.0.2.2:<port>` (QEMU's
/// address for the host) to wsmd's loopback listeners on Windows.
///
/// QEMU runs inside WSL, where `10.0.2.2` is WSL's own loopback. In WSL's default NAT
/// networking that is not Windows' loopback, where the host bridge listens (file drops,
/// `wsm install`, host drives), so those connections were refused. For each one, QEMU instead
/// starts `exe` (a Windows program, through WSL interop) as a relay to that port. The bridge
/// stays on loopback, and this works the same in NAT and mirrored networking.
pub fn guest_forwards(exe: &Path, ports: &[u16]) -> String {
    let exe = format!("'{}'", linux_path(exe).replace('\'', r"'\''"));
    ports
        .iter()
        // QEMU option values double a literal comma.
        .map(|p| format!(",guestfwd=tcp:10.0.2.2:{p}-cmd:{}", format!("{exe} {RELAY_ARG} {p}").replace(',', ",,")))
        .collect()
}

/// The port of a `<RELAY_ARG> <port>` command line, if this process was started as a relay.
pub fn relay_port(mut args: impl Iterator<Item = String>) -> Option<u16> {
    let _program = args.next();
    if args.next()? != RELAY_ARG {
        return None;
    }
    args.next()?.parse().ok()
}

/// Relay stdin and stdout to `127.0.0.1:port` until the host side closes the connection.
/// Data is written through as it arrives: the standard stdout buffers up to each newline, which
/// would hold back HTTP bodies.
pub fn run_tcp_relay(port: u16) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let to_host = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))?;
    let _ = to_host.set_nodelay(true);
    let mut up = to_host.try_clone()?;
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n @ 1..) = stdin.read(&mut buf) {
            if up.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = up.shutdown(std::net::Shutdown::Write);
    });
    let mut down = to_host;
    let mut stdout = std::io::stdout().lock();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = down.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        stdout.write_all(&buf[..n])?;
        stdout.flush()?;
    }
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
    fn guest_forwards_start_the_relay_through_interop() {
        let f = guest_forwards(Path::new(r"D:\Orchard, Inc\wsm.exe"), &[47905, 47906]);
        assert_eq!(
            f,
            ",guestfwd=tcp:10.0.2.2:47905-cmd:'/mnt/d/Orchard,, Inc/wsm.exe' __orchard-tcp-relay 47905\
             ,guestfwd=tcp:10.0.2.2:47906-cmd:'/mnt/d/Orchard,, Inc/wsm.exe' __orchard-tcp-relay 47906"
        );
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>().into_iter();
        assert_eq!(relay_port(args(&["wsm.exe", RELAY_ARG, "47905"])), Some(47905));
        assert_eq!(relay_port(args(&["wsm.exe", "status"])), None);
        assert_eq!(relay_port(args(&["wsm.exe", RELAY_ARG, "x"])), None);
    }

    #[test]
    fn distro_list_in_utf16_and_utf8() {
        let utf16: Vec<u8> = "\u{feff}Ubuntu\r\nOrchard\r\n".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(parse_distro_list(&utf16), ["Ubuntu", "Orchard"]);
        assert_eq!(parse_distro_list(b"Ubuntu\nOrchard\n\n"), ["Ubuntu", "Orchard"]);
        assert!(parse_distro_list(b"").is_empty());
    }
}
