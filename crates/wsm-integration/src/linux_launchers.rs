//! Linux (freedesktop.org) launchers for macOS apps: `.desktop` entries plus hicolor PNG
//! icons pulled from the guest, with `StartupWMClass` matching the app id / `WM_CLASS` the
//! Linux viewer sets on each seamless app window so docks group the window with its launcher.
//!
//! Pure Rust and platform independent (the PNG encoder uses stored deflate blocks), so the
//! file layout is unit tested on every host.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::agent::{AgentClient, InstalledGuestApp, visible_icon};
use crate::shortcuts::{ShortcutSyncReport, app_user_model_id, hashed_id, is_orchard_app_id, launcher_goes_with};
use wsm_core::config::write_file_atomically;

/// Icon edge requested from the agent for launchers.
pub const LAUNCHER_ICON_SIZE: u32 = 128;

/// Host app id for a seamless app window (`None` = the full desktop viewer). Same scheme as
/// the Windows AppUserModelID: `Orchard.macOS.App.<alphanumerics>` / `Orchard.macOS.Desktop`.
/// Used as the Wayland `app_id`, the X11 `WM_CLASS` class, the `.desktop` file id, the icon
/// name, and `StartupWMClass`.
pub fn host_app_id(app: Option<&str>) -> String {
    match app {
        Some(name) => app_user_model_id(name),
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
    bgra.as_chunks::<4>().0.iter()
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

/// The instance a launcher opens its app in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LauncherInstance {
    /// What tells it from the others: `macOS` for the built-in one, else its name or config file.
    pub key: String,
    /// The name after the app's: `Safari (macOS)`.
    pub label: String,
    /// The arguments that select it, before `run`.
    pub select: Vec<String>,
}

impl LauncherInstance {
    /// The built-in instance.
    pub const DEFAULT: &'static str = "macOS";

    /// The `.desktop` file id and icon name for `app`. Each instance has files of its own, as
    /// several can have the same app; the built-in one keeps the names of earlier versions.
    fn file_id(&self, app: &str) -> String {
        let id = host_app_id(Some(app));
        if self.key == Self::DEFAULT {
            return id;
        }
        let plain = self.key.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        format!("{id}.{}", if plain { self.key.clone() } else { hashed_id(&self.key) })
    }
}

/// Files written for one launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxLauncher {
    pub app_id: String,
    pub desktop_file: PathBuf,
    pub icon_file: Option<PathBuf>,
}

/// Write `<apps_dir>/<id>.desktop` and (when an icon is given) the hicolor PNG
/// `<icons_root>/hicolor/<s>x<s>/apps/<id>.png`, where `<id>` is the app id, followed by the
/// instance unless it is the built-in one. `app` is what `wsm run` receives.
pub fn install_linux_launcher(
    app: &str,
    display_name: &str,
    icon_bgra: Option<(u32, &[u8])>,
    wsm_exe: &Path,
    instance: &LauncherInstance,
    apps_dir: &Path,
    icons_root: &Path,
) -> Result<LinuxLauncher> {
    let app_id = host_app_id(Some(app));
    let file_id = instance.file_id(app);
    std::fs::create_dir_all(apps_dir)
        .with_context(|| format!("creating {}", apps_dir.display()))?;

    let icon_file = match icon_bgra {
        Some((size, bgra)) if visible_icon(size, bgra) => {
            let dir = icons_root
                .join("hicolor")
                .join(format!("{size}x{size}"))
                .join("apps");
            let path = dir.join(format!("{file_id}.png"));
            write_file_atomically(&path, &encode_png_rgba(size, size, &bgra_to_rgba(bgra))?)?;
            Some(path)
        }
        _ => None,
    };

    let name = entry_value(display_name);
    let icon_key = if icon_file.is_some() {
        file_id.clone()
    } else {
        "application-x-executable".to_string()
    };
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.5\n\
         Name={name} ({label})\n\
         GenericName={name}\n\
         Comment=Run the macOS app {name} seamlessly via Orchard\n\
         Exec={exe} {select}run {arg} %U\n\
         TryExec={try_exec}\n\
         Icon={icon_key}\n\
         Terminal=false\n\
         StartupNotify=true\n\
         StartupWMClass={app_id}\n\
         Categories=Utility;\n\
         Keywords=macOS;Orchard;{name};\n\
         X-Orchard-App={app_value}\n",
        exe = exec_arg(&wsm_exe.display().to_string()),
        label = entry_value(&instance.label),
        select = instance.select.iter().map(|a| exec_arg(&entry_value(a)) + " ").collect::<String>(),
        arg = exec_arg(app),
        try_exec = entry_value(&wsm_exe.display().to_string()),
        app_value = entry_value(app),
    );
    let desktop_file = apps_dir.join(format!("{file_id}.desktop"));
    write_file_atomically(&desktop_file, content.as_bytes())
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

/// Marks an entry `wsm apps --sync-shortcuts` wrote, with the instance whose later sync may remove
/// it again.
const SYNCED: &str = "X-Orchard-Sync=";

/// The instance whose sync wrote the entry `text`.
fn synced_by(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.strip_prefix(SYNCED))
}

/// The file names and contents of the `.desktop` entries in `dir` that Orchard wrote.
fn orchard_entries(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".desktop")?;
            let text = std::fs::read_to_string(e.path()).ok()?;
            let ours = (is_orchard_app_id(stem) && text.lines().any(|l| l.starts_with("X-Orchard-App=")))
                || (stem.starts_with("wsm-") && text.contains("seamlessly via WSM-RS"));
            ours.then_some((name, text))
        })
        .collect()
}

/// Remove the hicolor icons of the app ids `remove` accepts.
fn remove_icons(icons_root: &Path, remove: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for size in std::fs::read_dir(icons_root.join("hicolor")).into_iter().flatten().flatten() {
        for icon in std::fs::read_dir(size.path().join("apps")).into_iter().flatten().flatten() {
            let path = icon.path();
            let ours = path.extension().is_some_and(|x| x == "png")
                && path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| is_orchard_app_id(s) && remove(s));
            if ours && std::fs::remove_file(&path).is_ok() {
                removed.push(path);
            }
        }
    }
    removed
}

/// Remove the launchers an earlier sync of `instance` wrote for apps that are not in `keep` (the
/// entries of this sync), with their icons and desktop copies. Launchers made by `wsm shortcut` stay.
pub fn remove_stale_linux_launchers(
    instance: &str,
    keep: &[PathBuf],
    apps_dir: &Path,
    icons_root: &Path,
    desktop_dir: Option<&Path>,
) -> usize {
    let mut removed = 0;
    for (name, text) in orchard_entries(apps_dir) {
        let path = apps_dir.join(&name);
        if synced_by(&text) != Some(instance) || keep.contains(&path) || std::fs::remove_file(&path).is_err() {
            continue;
        }
        removed += 1;
        let id = name.trim_end_matches(".desktop");
        remove_icons(icons_root, |s| s == id);
        if let Some(desk) = desktop_dir
            && orchard_entries(desk).iter().any(|(n, _)| n == &name)
        {
            let _ = std::fs::remove_file(desk.join(&name));
        }
    }
    removed
}

/// For `wsm self uninstall`: remove the launchers and icons Orchard wrote for the install in
/// `install_dir`. Returns what was removed.
pub fn remove_linux_launchers(
    install_dir: &Path,
    apps_dir: &Path,
    icons_root: &Path,
    desktop_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    for dir in std::iter::once(apps_dir).chain(desktop_dir) {
        for (name, text) in orchard_entries(dir) {
            let line = |key: &str| text.lines().find_map(|l| l.strip_prefix(key));
            let exe = line("TryExec=")
                .or_else(|| line("Exec=")?.split(" run ").next())
                .unwrap_or_default()
                .trim_matches('"');
            let path = dir.join(&name);
            if launcher_goes_with(exe, install_dir) && std::fs::remove_file(&path).is_ok() {
                // The fallback launchers keep their icon in a folder of their own.
                if let Some(icon) = line("Icon=").map(Path::new)
                    && icon.starts_with(apps_dir.join("icons"))
                    && std::fs::remove_file(icon).is_ok()
                {
                    removed.push(icon.to_path_buf());
                }
                removed.push(path);
            } else {
                kept.push(name.trim_end_matches(".desktop").to_string());
            }
        }
    }
    removed.extend(remove_icons(icons_root, |id| !kept.iter().any(|k| k == id)));
    removed
}

/// The folder `wsm shortcut --desktop` copies launchers into.
pub fn desktop_folder() -> Option<PathBuf> {
    directories::UserDirs::new().and_then(|u| u.desktop_dir().map(Path::to_path_buf))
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
    instance: &LauncherInstance,
) -> Result<ShortcutSyncReport> {
    let (apps_dir, icons_root) = default_xdg_dirs();
    let key = entry_value(&instance.key);
    let mut entries = Vec::new();
    for app in apps {
        let icon = agent.get_app_icon_bgra(&app.name, LAUNCHER_ICON_SIZE);
        let display = if app.display_name.is_empty() { &app.name } else { &app.display_name };
        let l = install_linux_launcher(
            &app.name,
            display,
            icon.as_ref().map(|(s, px)| (*s, px.as_slice())),
            wsm_exe,
            instance,
            &apps_dir,
            &icons_root,
        )?;
        let text = std::fs::read_to_string(&l.desktop_file)?;
        write_file_atomically(&l.desktop_file, format!("{text}{SYNCED}{key}\n").as_bytes())?;
        entries.push(l.desktop_file);
    }
    remove_stale_linux_launchers(&key, &entries, &apps_dir, &icons_root, desktop_folder().as_deref());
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
    instance: &LauncherInstance,
) -> Result<Vec<PathBuf>> {
    let (apps_dir, icons_root) = default_xdg_dirs();
    let icon = agent.get_app_icon_bgra(app, LAUNCHER_ICON_SIZE);
    let l = install_linux_launcher(
        app,
        app,
        icon.as_ref().map(|(s, px)| (*s, px.as_slice())),
        wsm_exe,
        instance,
        &apps_dir,
        &icons_root,
    )?;
    let mut out = vec![l.desktop_file.clone()];
    if include_desktop
        && let Some(desk) = desktop_folder()
            && desk.is_dir() {
                let dst = desk.join(format!("{}.desktop", instance.file_id(app)));
                std::fs::copy(&l.desktop_file, &dst)?;
                out.push(dst);
            }
    refresh_desktop_caches(&apps_dir, &icons_root);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(key: &str, select: &[&str]) -> LauncherInstance {
        LauncherInstance {
            key: key.into(),
            label: key.into(),
            select: select.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn app_ids_match_the_windows_scheme() {
        assert_eq!(host_app_id(Some("Safari")), "Orchard.macOS.App.Safari");
        assert_eq!(host_app_id(Some("Visual Studio Code")), "Orchard.macOS.App.VisualStudioCode");
        assert_ne!(host_app_id(Some("メモ")), host_app_id(Some("時計")));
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
            &instance("macOS", &[]),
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
    fn each_instance_has_a_launcher_that_opens_it() {
        let root = std::env::temp_dir().join(format!("orchard-instances-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bgra = [10u8, 20, 30, 255].repeat(2 * 2);
        let (apps, icons) = (root.join("applications"), root.join("icons"));
        let install = |i: &LauncherInstance| {
            install_linux_launcher("Safari", "Safari", Some((2, &bgra)), Path::new("/bin/wsm"), i, &apps, &icons).unwrap()
        };
        let first = install(&instance("macOS", &[]));
        let lab = install(&instance("lab", &["--instance", "lab"]));
        let own = install(&instance("/my vm/wsm.toml", &["--config", "/my vm/wsm.toml"]));
        let text = |l: &LinuxLauncher| std::fs::read_to_string(&l.desktop_file).unwrap();
        assert!(text(&first).contains("Exec=/bin/wsm run Safari %U\n"), "{}", text(&first));
        assert!(text(&lab).contains("Exec=/bin/wsm --instance lab run Safari %U\n"), "{}", text(&lab));
        assert!(text(&lab).contains("Name=Safari (lab)\n") && text(&lab).contains("Icon=Orchard.macOS.App.Safari.lab\n"));
        // The class of the app's windows, which is the same in every instance.
        assert!(text(&lab).contains("StartupWMClass=Orchard.macOS.App.Safari\n"));
        assert!(text(&own).contains("Exec=/bin/wsm --config \"/my vm/wsm.toml\" run Safari %U\n"), "{}", text(&own));
        assert_ne!(own.desktop_file, first.desktop_file);
        // Removing one instance's launcher leaves the other's launcher and icon.
        let marked = text(&lab) + SYNCED + "lab\n";
        std::fs::write(&lab.desktop_file, marked).unwrap();
        assert_eq!(remove_stale_linux_launchers("lab", &[], &apps, &icons, None), 1);
        assert!(!lab.desktop_file.exists() && !lab.icon_file.unwrap().exists());
        assert!(first.desktop_file.exists() && first.icon_file.unwrap().exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn removal_touches_only_orchard_launchers() {
        let root = std::env::temp_dir().join(format!("orchard-remove-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (apps, icons, bin) = (root.join("applications"), root.join("icons"), root.join("bin"));
        std::fs::create_dir_all(&bin).unwrap();
        let bgra = [10u8, 20, 30, 255].repeat(2 * 2);
        let install = |app: &str, exe: &Path| {
            install_linux_launcher(app, app, Some((2, &bgra)), exe, &instance("macOS", &[]), &apps, &icons).unwrap()
        };
        let synced = |l: &LinuxLauncher, by: &str| {
            let text = std::fs::read_to_string(&l.desktop_file).unwrap();
            std::fs::write(&l.desktop_file, format!("{text}{SYNCED}{by}\n")).unwrap();
        };
        let kept = install("Safari", &bin.join("wsm"));
        let gone = install("Gone", &bin.join("wsm"));
        let manual = install("Manual", &bin.join("wsm"));
        let work = install("Work", &bin.join("wsm"));
        synced(&kept, "macOS");
        synced(&gone, "macOS");
        synced(&work, "work");
        // The user's own files, one of them with a name like ours but no Orchard key.
        let foreign = apps.join("Orchard.macOS.App.Mine.desktop");
        std::fs::write(&foreign, "[Desktop Entry]\nExec=mine\n").unwrap();

        let keep = [kept.desktop_file.clone()];
        assert_eq!(remove_stale_linux_launchers("macOS", &keep, &apps, &icons, None), 1);
        assert!(work.desktop_file.exists(), "another instance's");
        assert!(!gone.desktop_file.exists() && !gone.icon_file.unwrap().exists());
        assert!(kept.desktop_file.exists() && manual.desktop_file.exists() && foreign.exists());

        // Another copy of wsm keeps its launcher and icon.
        std::fs::create_dir_all(root.join("other")).unwrap();
        std::fs::write(root.join("other").join("wsm"), "").unwrap();
        let other = install("Other", &root.join("other").join("wsm"));
        remove_linux_launchers(&bin, &apps, &icons, None);
        assert!(!kept.desktop_file.exists() && !manual.desktop_file.exists());
        assert!(!kept.icon_file.unwrap().exists());
        assert!(other.desktop_file.exists() && other.icon_file.unwrap().exists() && foreign.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn exec_arguments_are_escaped() {
        assert_eq!(exec_arg("Safari"), "Safari");
        assert_eq!(exec_arg("A $B"), "\"A \\$B\"");
        assert_eq!(exec_arg("50%"), "50%%");
    }
}
