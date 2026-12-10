//! Linux (freedesktop.org) launchers for macOS apps: `.desktop` entries plus hicolor PNG
//! icons pulled from the guest, with `StartupWMClass` matching the app id / `WM_CLASS` the
//! Linux viewer sets on each seamless app window so docks group the window with its launcher.
//!
//! Pure Rust and platform independent (the PNG encoder uses stored deflate blocks), so the
//! file layout is unit tested on every host.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::agent::{AgentClient, InstalledGuestApp};
use crate::shortcuts::ShortcutSyncReport;

/// Icon edge requested from the agent for launchers.
pub const LAUNCHER_ICON_SIZE: u32 = 128;

/// Host app id for a seamless app window (`None` = the full desktop viewer). Same scheme as
/// the Windows AppUserModelID: `Orchard.macOS.App.<alphanumerics>` / `Orchard.macOS.Desktop`.
/// Used as the Wayland `app_id`, the X11 `WM_CLASS` class, the `.desktop` file id, the icon
/// name, and `StartupWMClass`.
pub fn host_app_id(app: Option<&str>) -> String {
    match app {
        Some(name) => {
            let clean: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            if clean.is_empty() {
                "Orchard.macOS.App".to_string()
            } else {
                format!("Orchard.macOS.App.{clean}")
            }
        }
        None => "Orchard.macOS.Desktop".to_string(),
    }
}

/// `(applications dir, icons root)` under `$XDG_DATA_HOME` (default `~/.local/share`).
pub fn default_xdg_dirs() -> (PathBuf, PathBuf) {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| directories::BaseDirs::new().map(|b| b.home_dir().join(".local").join("share")))
        .unwrap_or_else(|| PathBuf::from(".local/share"));
    (data.join("applications"), data.join("icons"))
}

/// Convert a BGRA buffer (as returned by `AgentClient::get_app_icon_bgra`) to RGBA.
pub fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    bgra.chunks_exact(4)
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &d in data {
        a = (a + d as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// Encode a `w x h` RGBA image as PNG (zlib with stored blocks: larger than optimal, but
/// dependency free and correct).
pub fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    if w == 0 || h == 0 || rgba.len() != w as usize * h as usize * 4 {
        bail!("invalid RGBA buffer for a {w}x{h} PNG");
    }
    let stride = w as usize * 4;
    let mut raw = Vec::with_capacity((stride + 1) * h as usize);
    for row in rgba.chunks_exact(stride) {
        raw.push(0); // filter: None
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    while let Some(c) = chunks.next() {
        z.push(chunks.peek().is_none() as u8);
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        png.extend_from_slice(&body);
        png.extend_from_slice(&crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    Ok(png)
}

/// Quote one argument of a desktop-entry `Exec` key.
fn exec_arg(s: &str) -> String {
    let needs_quotes = s.is_empty()
        || s.chars().any(|c| c.is_whitespace() || "\"'\\><~|&;$*?#()`".contains(c));
    let escaped = s
        .replace('\\', "\\\\\\\\")
        .replace('"', "\\\"")
        .replace('`', "\\`")
        .replace('$', "\\$")
        .replace('%', "%%");
    if needs_quotes { format!("\"{escaped}\"") } else { escaped }
}

/// Strip characters that would break a single-line desktop-entry value.
fn entry_value(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

/// Files written for one launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxLauncher {
    pub app_id: String,
    pub desktop_file: PathBuf,
    pub icon_file: Option<PathBuf>,
}

/// Write `<apps_dir>/<app_id>.desktop` and (when an icon is given) the hicolor PNG
/// `<icons_root>/hicolor/<s>x<s>/apps/<app_id>.png`. `app` is what `wsm run` receives.
pub fn install_linux_launcher(
    app: &str,
    display_name: &str,
    icon_bgra: Option<(u32, &[u8])>,
    wsm_exe: &Path,
    apps_dir: &Path,
    icons_root: &Path,
) -> Result<LinuxLauncher> {
    let app_id = host_app_id(Some(app));
    std::fs::create_dir_all(apps_dir)
        .with_context(|| format!("creating {}", apps_dir.display()))?;

    let icon_file = match icon_bgra {
        Some((size, bgra)) if bgra.len() == size as usize * size as usize * 4 => {
            let dir = icons_root
                .join("hicolor")
                .join(format!("{size}x{size}"))
                .join("apps");
            std::fs::create_dir_all(&dir)?;
            let path = dir.join(format!("{app_id}.png"));
            std::fs::write(&path, encode_png_rgba(size, size, &bgra_to_rgba(bgra))?)?;
            Some(path)
        }
        _ => None,
    };

    let name = entry_value(display_name);
    let icon_key = if icon_file.is_some() {
        app_id.clone()
    } else {
        "application-x-executable".to_string()
    };
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.5\n\
         Name={name} (macOS)\n\
         GenericName={name}\n\
         Comment=Run the macOS app {name} seamlessly via Orchard\n\
         Exec={exe} run {arg} %U\n\
         TryExec={try_exec}\n\
         Icon={icon_key}\n\
         Terminal=false\n\
         StartupNotify=true\n\
         StartupWMClass={app_id}\n\
         Categories=Utility;\n\
         Keywords=macOS;Orchard;{name};\n\
         X-Orchard-App={app_value}\n",
        exe = exec_arg(&wsm_exe.display().to_string()),
        arg = exec_arg(app),
        try_exec = entry_value(&wsm_exe.display().to_string()),
        app_value = entry_value(app),
    );
    let desktop_file = apps_dir.join(format!("{app_id}.desktop"));
    std::fs::write(&desktop_file, content)
        .with_context(|| format!("writing {}", desktop_file.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&desktop_file, std::fs::Permissions::from_mode(0o755));
    }
    Ok(LinuxLauncher {
        app_id,
        desktop_file,
        icon_file,
    })
}

/// Refresh desktop and icon caches (best effort; missing tools are fine).
pub fn refresh_desktop_caches(apps_dir: &Path, icons_root: &Path) {
    if cfg!(target_os = "linux") {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(apps_dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let _ = std::process::Command::new("gtk-update-icon-cache")
            .args(["-f", "-t", "-q"])
            .arg(icons_root.join("hicolor"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// `wsm apps --sync-shortcuts` on Linux: one launcher (with the real app icon from the agent)
/// per installed guest app.
pub fn sync_linux_launchers(
    apps: &[InstalledGuestApp],
    agent: &AgentClient,
    wsm_exe: &Path,
) -> Result<ShortcutSyncReport> {
    let (apps_dir, icons_root) = default_xdg_dirs();
    let mut entries = Vec::new();
    for app in apps {
        let icon = agent.get_app_icon_bgra(&app.name, LAUNCHER_ICON_SIZE);
        let display = if app.display_name.is_empty() { &app.name } else { &app.display_name };
        let l = install_linux_launcher(
            &app.name,
            display,
            icon.as_ref().map(|(s, px)| (*s, px.as_slice())),
            wsm_exe,
            &apps_dir,
            &icons_root,
        )?;
        entries.push(l.desktop_file);
    }
    refresh_desktop_caches(&apps_dir, &icons_root);
    Ok(ShortcutSyncReport {
        target_dir: apps_dir,
        created_or_updated: entries.len(),
        skipped_background_apps: 0,
        entries,
    })
}

/// `wsm shortcut <app>` on Linux: install the launcher and optionally copy it to the desktop
/// folder (`$XDG_DESKTOP_DIR` / `~/Desktop`).
pub fn create_linux_app_shortcut(
    app: &str,
    include_desktop: bool,
    agent: &AgentClient,
    wsm_exe: &Path,
) -> Result<Vec<PathBuf>> {
    let (apps_dir, icons_root) = default_xdg_dirs();
    let icon = agent.get_app_icon_bgra(app, LAUNCHER_ICON_SIZE);
    let l = install_linux_launcher(
        app,
        app,
        icon.as_ref().map(|(s, px)| (*s, px.as_slice())),
        wsm_exe,
        &apps_dir,
        &icons_root,
    )?;
    let mut out = vec![l.desktop_file.clone()];
    if include_desktop {
        if let Some(desk) = directories::UserDirs::new().and_then(|u| u.desktop_dir().map(Path::to_path_buf)) {
            if desk.is_dir() {
                let dst = desk.join(format!("{}.desktop", l.app_id));
                std::fs::copy(&l.desktop_file, &dst)?;
                out.push(dst);
            }
        }
    }
    refresh_desktop_caches(&apps_dir, &icons_root);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_match_the_windows_scheme() {
        assert_eq!(host_app_id(Some("Safari")), "Orchard.macOS.App.Safari");
        assert_eq!(host_app_id(Some("Visual Studio Code")), "Orchard.macOS.App.VisualStudioCode");
        assert_eq!(host_app_id(None), "Orchard.macOS.Desktop");
    }

    #[test]
    fn png_has_valid_structure_and_checksums() {
        let rgba: Vec<u8> = (0..4 * 4 * 4).map(|i| i as u8).collect();
        let png = encode_png_rgba(4, 4, &rgba).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        // Walk the chunks, verifying every CRC, and decode the stored IDAT payload.
        let mut pos = 8;
        let mut idat = Vec::new();
        let mut kinds = Vec::new();
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let body = &png[pos + 4..pos + 8 + len];
            let crc = u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            assert_eq!(crc, crc32(body));
            kinds.push(String::from_utf8_lossy(&body[..4]).to_string());
            if &body[..4] == b"IDAT" {
                idat.extend_from_slice(&body[4..]);
            }
            pos += 12 + len;
        }
        assert_eq!(kinds, ["IHDR", "IDAT", "IEND"]);
        let len = u16::from_le_bytes([idat[3], idat[4]]) as usize;
        let raw = &idat[7..7 + len];
        assert_eq!(raw.len(), 4 * (1 + 16));
        assert_eq!(&raw[1..17], &rgba[..16]);
        assert_eq!(&adler32(raw).to_be_bytes()[..], &idat[7 + len..]);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn launcher_files_carry_exec_icon_and_wm_class() {
        let root = std::env::temp_dir().join(format!("orchard-launcher-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bgra = [10u8, 20, 30, 255].repeat(2 * 2);
        let l = install_linux_launcher(
            "Visual Studio Code",
            "Visual Studio Code",
            Some((2, &bgra)),
            Path::new("/opt/orchard/bin/wsm"),
            &root.join("applications"),
            &root.join("icons"),
        )
        .unwrap();
        let text = std::fs::read_to_string(&l.desktop_file).unwrap();
        assert!(l.desktop_file.ends_with("Orchard.macOS.App.VisualStudioCode.desktop"));
        assert!(text.contains("Exec=/opt/orchard/bin/wsm run \"Visual Studio Code\" %U\n"), "{text}");
        assert!(text.contains("StartupWMClass=Orchard.macOS.App.VisualStudioCode\n"));
        assert!(text.contains("Icon=Orchard.macOS.App.VisualStudioCode\n"));
        let icon = l.icon_file.unwrap();
        assert!(icon.ends_with("hicolor/2x2/apps/Orchard.macOS.App.VisualStudioCode.png"));
        assert_eq!(&std::fs::read(&icon).unwrap()[..4], b"\x89PNG");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exec_arguments_are_escaped() {
        assert_eq!(exec_arg("Safari"), "Safari");
        assert_eq!(exec_arg("A $B"), "\"A \\$B\"");
        assert_eq!(exec_arg("50%"), "50%%");
    }
}
