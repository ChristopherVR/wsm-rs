use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wsm_core::config::write_file_atomically;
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
                write_file_atomically(&p, &wrap_png_as_ico(png))?;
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
                write_file_atomically(&p, png)?;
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

/// Keep existing IDs for ordinary ASCII names. Use a stable, bounded ASCII key for
/// names that would otherwise collapse to the same ID after filtering.
fn hashed_id(app: &str) -> String {
    format!("u{:x}", Sha256::digest(app.as_bytes()))
}

/// Windows taskbar identity (AppUserModelID) of a macOS app: the same for its running windows
/// (`wsm run <app>`) and its Start Menu shortcut, so they group on one taskbar button and pinning
/// a running window pins the app.
pub fn app_user_model_id(app: &str) -> String {
    let clean: String = if !app.is_ascii() || app.len() > 110 {
        hashed_id(app)
    } else {
        app.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
    };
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
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .collect();
    let safe = safe.trim();
    if safe.is_empty() && !app.is_ascii() {
        format!("macOS App {}", &hashed_id(app)[..9])
    } else if safe.is_empty() {
        "macOS App".to_string()
    } else {
        safe.to_string()
    }
}

/// Where the app's `.ico` (extracted from its `.icns`) is cached for shortcuts and the taskbar.
pub fn app_icon_ico_path(app: &str) -> PathBuf {
    let stem = if app.len() <= 110 && app.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ') {
        app_shortcut_label(app).to_ascii_lowercase().replace(' ', "_")
    } else {
        hashed_id(app)
    };
    wsm_core::default_data_dir().join("icons").join(format!("{stem}.ico"))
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
    if !s.is_ascii() {
        return hashed_id(s);
    }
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
    fn localized_shortcuts_keep_their_names_and_distinct_icons() {
        let names = ["メモ", "時計", "📅"];
        assert_eq!(app_shortcut_label(names[0]), names[0]);
        assert_eq!(app_shortcut_label(names[1]), names[1]);
        for pair in names.windows(2) {
            assert_ne!(app_user_model_id(pair[0]), app_user_model_id(pair[1]));
            assert_ne!(app_shortcut_label(pair[0]), app_shortcut_label(pair[1]));
            assert_ne!(app_icon_ico_path(pair[0]), app_icon_ico_path(pair[1]));
        }
        assert_ne!(app_icon_ico_path("A B"), app_icon_ico_path("A_B"));
        assert!(app_user_model_id(&"A".repeat(200)).len() <= 128);
    }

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
