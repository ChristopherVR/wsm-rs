use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use wsm_proto::MacAppInfo;

use crate::apple_bundle::wrap_png_as_ico;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShortcutSyncReport {
    pub target_dir: PathBuf,
    pub created_or_updated: usize,
    pub skipped_background_apps: usize,
    pub entries: Vec<PathBuf>,
}

/// Synchronize discovered macOS applications into native Windows Start Menu launchers
/// or Linux freedesktop.org `.desktop` entries.
pub fn sync_app_shortcuts(
    apps: &[MacAppInfo],
    wsm_executable: &str,
    output_dir_override: Option<&Path>,
) -> Result<ShortcutSyncReport> {
    let target_dir = match output_dir_override {
        Some(dir) => dir.to_path_buf(),
        None => default_shortcuts_dir(),
    };
    std::fs::create_dir_all(&target_dir)?;

    let icons_dir = target_dir.join("icons");
    std::fs::create_dir_all(&icons_dir)?;

    let mut created_or_updated = 0usize;
    let mut skipped_background_apps = 0usize;
    let mut entries = Vec::new();

    for app in apps {
        if app.is_background_only {
            skipped_background_apps += 1;
            continue;
        }
        let safe_id = sanitize_filename(&app.bundle_id);
        let display_name = app.display_name.as_deref().unwrap_or(&app.name);

        if cfg!(target_os = "windows") {
            let icon_path = if let Some(png) = &app.icon_png {
                let p = icons_dir.join(format!("{safe_id}.ico"));
                let _ = std::fs::write(&p, wrap_png_as_ico(png));
                Some(p)
            } else {
                None
            };

            let launcher_path = target_dir.join(format!("{display_name} (macOS).cmd"));
            let mut script = format!(
                "@echo off\r\nREM WSM-RS Seamless macOS Launcher for {}\r\n",
                app.bundle_id
            );
            if let Some(ic) = icon_path {
                script.push_str(&format!("REM Icon: {}\r\n", ic.display()));
            }
            script.push_str(&format!(
                "\"{wsm_executable}\" run \"{}\" %*\r\n",
                app.bundle_id
            ));
            std::fs::write(&launcher_path, script)?;
            entries.push(launcher_path);
        } else {
            let icon_path = if let Some(png) = &app.icon_png {
                let p = icons_dir.join(format!("{safe_id}.png"));
                let _ = std::fs::write(&p, png);
                p.display().to_string()
            } else {
                "application-x-executable".to_string()
            };

            let desktop_path = target_dir.join(format!("wsm-{safe_id}.desktop"));
            let desktop_content = format!(
                "[Desktop Entry]\n\
                 Type=Application\n\
                 Name={display_name} (macOS)\n\
                 Comment=Run {display_name} seamlessly via WSM-RS\n\
                 Exec={wsm_executable} run {bundle_id} %U\n\
                 Icon={icon_path}\n\
                 Terminal=false\n\
                 Categories=Utility;System;\n\
                 StartupWMClass={bundle_id}\n",
                bundle_id = app.bundle_id,
            );
            std::fs::write(&desktop_path, desktop_content)?;
            entries.push(desktop_path);
        }

        created_or_updated += 1;
    }

    Ok(ShortcutSyncReport {
        target_dir,
        created_or_updated,
        skipped_background_apps,
        entries,
    })
}

/// Windows taskbar identity (AppUserModelID) of a macOS app: the same for its running windows
/// (`wsm run <app>`) and its Start Menu shortcut, so they group on one taskbar button and pinning
/// a running window pins the app.
pub fn app_user_model_id(app: &str) -> String {
    let clean: String = app.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if clean.is_empty() {
        "Orchard.macOS.App".to_string()
    } else {
        format!("Orchard.macOS.App.{clean}")
    }
}

/// Display label for a macOS app's launcher (letters, digits, space, `-` and `_`).
pub fn app_shortcut_label(app: &str) -> String {
    let safe: String = app
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .collect();
    let safe = safe.trim();
    if safe.is_empty() { "macOS App".to_string() } else { safe.to_string() }
}

/// Where the app's `.ico` (extracted from its `.icns`) is cached for shortcuts and the taskbar.
pub fn app_icon_ico_path(app: &str) -> PathBuf {
    wsm_core::default_data_dir().join("icons").join(format!(
        "{}.ico",
        app_shortcut_label(app).to_ascii_lowercase().replace(' ', "_")
    ))
}

/// The command that opens `app` again: what a pinned taskbar button runs.
pub fn app_relaunch_command(wsm_exe: &Path, app: &str) -> String {
    format!("\"{}\" run \"{}\"", wsm_exe.display(), app.replace('"', ""))
}

fn default_shortcuts_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        if let Some(base) = directories::BaseDirs::new() {
            return base
                .data_dir()
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Orchard macOS Apps");
        }
    } else if let Some(base) = directories::BaseDirs::new() {
        return base.data_local_dir().join("applications");
    }
    PathBuf::from(".wsm-shortcuts")
}

fn sanitize_filename(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn window_and_shortcut_share_one_identity() {
        assert_eq!(app_user_model_id("Safari"), "Orchard.macOS.App.Safari");
        assert_eq!(app_user_model_id("Visual Studio Code"), "Orchard.macOS.App.VisualStudioCode");
        assert_eq!(app_user_model_id("!!"), "Orchard.macOS.App");
        assert_eq!(app_shortcut_label("  Xcode 16?  "), "Xcode 16");
        assert_eq!(app_shortcut_label("???"), "macOS App");
        assert!(app_icon_ico_path("Visual Studio Code").ends_with("visual_studio_code.ico"));
        assert_eq!(
            app_relaunch_command(Path::new(r"C:\wsm\wsm.exe"), "My \"App\""),
            r#""C:\wsm\wsm.exe" run "My App""#
        );
    }
}
