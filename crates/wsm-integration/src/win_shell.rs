//! Windows shell integration: `.lnk` shortcuts with an AppUserModelID, and per-window taskbar
//! identity with relaunch properties.
//!
//! A seamless macOS window and the Start Menu shortcut of the same app carry the same
//! `System.AppUserModel.ID` (see [`crate::shortcuts::app_user_model_id`]), so Windows groups them
//! on one taskbar button. The window also carries `RelaunchCommand` (`wsm run <App>`),
//! `RelaunchDisplayNameResource`, and `RelaunchIconResource`, so pinning a running Mac window
//! pins that app instead of `wsm.exe`. The property order (relaunch properties, then the ID)
//! follows WSM's compositor (https://github.com/mxhm11cr/WSM, Apache-2.0).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, PROPERTYKEY};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile, STGM,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW,
    RegDeleteKeyW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, SHStrDupW, SLGP_RAWPATH,
    ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE;
use windows::core::{GUID, HSTRING, Interface};

use crate::shortcuts::{is_orchard_app_id, launcher_goes_with};

/// `PKEY_AppUserModel_*` (propkey.h): format ID 9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3.
const APP_USER_MODEL: GUID = GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3);
const PKEY_RELAUNCH_COMMAND: PROPERTYKEY = PROPERTYKEY { fmtid: APP_USER_MODEL, pid: 2 };
const PKEY_RELAUNCH_ICON_RESOURCE: PROPERTYKEY = PROPERTYKEY { fmtid: APP_USER_MODEL, pid: 3 };
const PKEY_RELAUNCH_DISPLAY_NAME_RESOURCE: PROPERTYKEY =
    PROPERTYKEY { fmtid: APP_USER_MODEL, pid: 4 };
const PKEY_ID: PROPERTYKEY = PROPERTYKEY { fmtid: APP_USER_MODEL, pid: 5 };

/// A `VT_LPWSTR` variant owning a `CoTaskMemAlloc` copy of `s` (`SHStrDupW`), which the
/// variant's `Drop` (`PropVariantClear`) frees.
fn string_variant(s: &str) -> Result<PROPVARIANT> {
    let copy = unsafe { SHStrDupW(&HSTRING::from(s))? };
    let mut pv = PROPVARIANT::default();
    // SAFETY: writing the active union members of a zeroed PROPVARIANT.
    unsafe {
        let inner = &mut *pv.Anonymous.Anonymous;
        inner.vt = VT_LPWSTR;
        inner.Anonymous.pwszVal = copy;
    }
    Ok(pv)
}

/// COM for the current thread, released on drop if this call initialized it.
struct ComScope(bool);

impl ComScope {
    fn enter() -> Self {
        // S_OK and S_FALSE both need a matching CoUninitialize; RPC_E_CHANGED_MODE (COM already
        // in another mode on this thread) is usable as is.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// What a shortcut points at.
pub struct ShellLinkSpec<'a> {
    /// The `.lnk` file to write.
    pub path: &'a Path,
    pub target: &'a Path,
    pub arguments: &'a str,
    pub description: &'a str,
    /// `.ico` file for the shortcut (index 0), if any.
    pub icon: Option<&'a Path>,
    /// `System.AppUserModel.ID`, so the app's windows group with this shortcut.
    pub app_id: Option<&'a str>,
    /// Start the target minimized without focus (the console `wsm run` releases at once).
    pub start_minimized: bool,
}

/// Write a `.lnk` shortcut through `IShellLinkW` (no PowerShell), with its AppUserModelID.
pub fn create_shell_link(spec: &ShellLinkSpec) -> Result<()> {
    let _com = ComScope::enter();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("cannot create a ShellLink object")?;
        link.SetPath(&HSTRING::from(spec.target.as_os_str()))?;
        link.SetArguments(&HSTRING::from(spec.arguments))?;
        link.SetDescription(&HSTRING::from(spec.description))?;
        if let Some(icon) = spec.icon {
            link.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0)?;
        }
        if spec.start_minimized {
            link.SetShowCmd(SW_SHOWMINNOACTIVE)?;
        }
        if let Some(id) = spec.app_id {
            let store: IPropertyStore = link.cast()?;
            store.SetValue(&PKEY_ID, &string_variant(id)?)?;
            store.Commit()?;
        }
        if let Some(dir) = spec.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(spec.path.as_os_str()), true)
            .with_context(|| format!("cannot save {}", spec.path.display()))?;
    }
    Ok(())
}

/// The target, arguments and AppUserModelID of the `.lnk` file at `path`.
fn read_shell_link(path: &Path) -> Result<(String, String, String)> {
    let _com = ComScope::enter();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?.Load(&HSTRING::from(path.as_os_str()), STGM(0))?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        let text = |buf: &[u16]| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
        let target = text(&buf);
        buf.fill(0);
        link.GetArguments(&mut buf)?;
        let store: IPropertyStore = link.cast()?;
        // The variant's Drop frees the returned string.
        let v = store.GetValue(&PKEY_ID)?;
        let inner = &*v.Anonymous.Anonymous;
        let id = if inner.vt == VT_LPWSTR { inner.Anonymous.pwszVal.to_string()? } else { String::new() };
        Ok((target, text(&buf), id))
    }
}

/// Orchard's own folder in the Start Menu.
const START_MENU_FOLDER: &str = "Orchard macOS Apps";

/// The `.lnk` files in `dir` that carry an Orchard app's AppUserModelID, with their targets.
fn orchard_shortcuts(dir: &Path) -> Vec<(PathBuf, String)> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .filter_map(|p| {
            let (target, arguments, id) = read_shell_link(&p).ok()?;
            // Orchard 0.1.3 and 0.1.4 gave their Start Menu launchers no AppUserModelID.
            let old = || {
                dir.ends_with(START_MENU_FOLDER)
                    && p.file_stem().is_some_and(|s| s.to_string_lossy().ends_with(" (macOS)"))
                    && Path::new(&target).file_name().is_some_and(|n| n.eq_ignore_ascii_case("wsm.exe"))
                    && arguments.contains("run \"")
            };
            (is_orchard_app_id(&id) || (id.is_empty() && old())).then_some((p, target))
        })
        .collect()
}

/// After a sync: remove this instance's Start Menu launchers for apps that are not in `keep`, and
/// the same shortcuts in the `desktops` folders. `suffix` is the `(instance)` the launcher names end in.
pub fn remove_stale_shortcuts(
    start_menu: &Path,
    desktops: &[PathBuf],
    suffix: &str,
    keep: &[PathBuf],
) -> usize {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let kept: Vec<_> = keep.iter().filter_map(|p| name(p)).collect();
    let mut removed = 0;
    for (path, _) in orchard_shortcuts(start_menu) {
        // Another instance's launchers end in its own name; launchers of older versions have none.
        let own = path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
            s.ends_with(suffix) || (suffix == "(macOS)" && !s.ends_with(')'))
        });
        if !own || name(&path).is_some_and(|n| kept.contains(&n)) || std::fs::remove_file(&path).is_err() {
            continue;
        }
        removed += 1;
        for desk in desktops {
            for (twin, _) in orchard_shortcuts(desk) {
                if name(&twin) == name(&path) {
                    let _ = std::fs::remove_file(twin);
                }
            }
        }
    }
    removed
}

/// Where Orchard's shortcuts can be, under the user's `%APPDATA%` and Desktop folders.
pub struct LauncherDirs {
    /// `%APPDATA%`.
    pub app_data: PathBuf,
    pub desktops: Vec<PathBuf>,
}

impl LauncherDirs {
    pub fn current() -> Option<Self> {
        let app_data = PathBuf::from(std::env::var_os("APPDATA")?);
        let mut desktops: Vec<PathBuf> =
            directories::UserDirs::new().and_then(|u| u.desktop_dir().map(Path::to_path_buf)).into_iter().collect();
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            desktops.push(PathBuf::from(profile).join("Desktop"));
        }
        desktops.dedup();
        Some(Self { app_data, desktops })
    }
}

/// For `wsm self uninstall`: remove the shortcuts (Start Menu, Desktop, taskbar pins) and the old
/// `.cmd` launchers Orchard made for the install in `install_dir`. Returns what was removed.
pub fn remove_windows_launchers(dirs: &LauncherDirs, install_dir: &Path) -> Vec<PathBuf> {
    let programs = dirs.app_data.join(r"Microsoft\Windows\Start Menu\Programs");
    let menu = programs.join(START_MENU_FOLDER);
    let legacy = programs.join("WSM macOS Apps");
    let pins = dirs.app_data.join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let mut removed = Vec::new();
    for dir in [&menu, &pins].into_iter().chain(&dirs.desktops) {
        for (path, target) in orchard_shortcuts(dir) {
            if launcher_goes_with(&target, install_dir) && std::fs::remove_file(&path).is_ok() {
                removed.push(path);
            }
        }
    }
    for entry in std::fs::read_dir(&legacy).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let exe = text.lines().find_map(|l| l.strip_prefix('"')?.split_once('"')).map(|(exe, _)| exe);
        if text.contains("REM WSM-RS Seamless macOS Launcher")
            && exe.is_some_and(|exe| launcher_goes_with(exe, install_dir))
            && std::fs::remove_file(&path).is_ok()
        {
            removed.push(path);
        }
    }
    // Only succeeds once they are empty.
    let _ = std::fs::remove_dir(&menu);
    let _ = std::fs::remove_dir(&legacy);
    removed
}

/// Remove the Explorer handlers `wsm register-shell` added for the install in `install_dir` from
/// `HKCU\<classes>` (`Software\Classes`). Returns the extensions whose handler was removed.
pub fn remove_file_associations(classes: &str, install_dir: &Path) -> Vec<&'static str> {
    let mut removed = Vec::new();
    for (ext, prog_id) in [
        (".dmg", "Orchard.MacDiskImage"),
        (".pkg", "Orchard.MacPackage"),
        (".app", "Orchard.MacAppBundle"),
    ] {
        let prog_key = format!(r"{classes}\{prog_id}");
        let Some(command) = registry_default(&format!(r"{prog_key}\shell\open\command")) else {
            continue;
        };
        let exe = command.strip_prefix('"').and_then(|c| c.split_once('"'));
        if !exe.is_some_and(|(exe, _)| launcher_goes_with(exe, install_dir)) {
            continue;
        }
        // SAFETY: the strings are NUL terminated `HSTRING`s that outlive the calls.
        unsafe {
            if RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&prog_key)).is_err() {
                continue;
            }
            let ext_key = HSTRING::from(format!(r"{classes}\{ext}"));
            if registry_default(&format!(r"{classes}\{ext}")).as_deref() == Some(prog_id) {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &ext_key, None);
                // Keeps a key that other programs added values or subkeys to.
                if registry_key_is_empty(&ext_key) {
                    let _ = RegDeleteKeyW(HKEY_CURRENT_USER, &ext_key);
                }
            }
        }
        removed.push(ext);
    }
    if !removed.is_empty() {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
    removed
}

/// The default string value of `HKCU\<key>`.
fn registry_default(key: &str) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    // SAFETY: `bytes` is the size of `buf`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            None,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    rc.is_ok().then(|| {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    })
}

/// Whether `HKCU\<key>` exists with no values and no subkeys.
unsafe fn registry_key_is_empty(key: &HSTRING) -> bool {
    let mut handle = HKEY::default();
    let (mut subkeys, mut values) = (0u32, 0u32);
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, key, None, KEY_READ, &mut handle).is_err() {
            return false;
        }
        let rc = RegQueryInfoKeyW(
            handle, None, None, None, Some(&mut subkeys), None, None, Some(&mut values), None, None, None, None,
        );
        let _ = RegCloseKey(handle);
        rc.is_ok() && subkeys == 0 && values == 0
    }
}

/// Give `hwnd` its own taskbar identity: relaunch command, display name, icon, then the
/// AppUserModelID (the ID last, so the shell reads the relaunch properties with it).
pub fn set_window_app_identity(
    hwnd: HWND,
    app_id: &str,
    relaunch_command: &str,
    display_name: &str,
    icon_resource: &str,
) -> Result<()> {
    let _com = ComScope::enter();
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd)?;
        store.SetValue(&PKEY_RELAUNCH_COMMAND, &string_variant(relaunch_command)?)?;
        store.SetValue(
            &PKEY_RELAUNCH_DISPLAY_NAME_RESOURCE,
            &string_variant(display_name)?,
        )?;
        store.SetValue(&PKEY_RELAUNCH_ICON_RESOURCE, &string_variant(icon_resource)?)?;
        store.SetValue(&PKEY_ID, &string_variant(app_id)?)?;
        store.Commit()?;
    }
    Ok(())
}

/// Clear the properties [`set_window_app_identity`] set; Windows asks for this before the window
/// is destroyed.
pub fn clear_window_app_identity(hwnd: HWND) {
    let _com = ComScope::enter();
    unsafe {
        if let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd) {
            let empty = PROPVARIANT::default();
            for key in [
                &PKEY_ID,
                &PKEY_RELAUNCH_COMMAND,
                &PKEY_RELAUNCH_DISPLAY_NAME_RESOURCE,
                &PKEY_RELAUNCH_ICON_RESOURCE,
            ] {
                let _ = store.SetValue(key, &empty);
            }
            let _ = store.Commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shortcut(path: &Path, target: &Path, app_id: Option<&str>) {
        create_shell_link(&ShellLinkSpec {
            path,
            target,
            arguments: "run \"Safari\"",
            description: "test",
            icon: None,
            app_id,
            start_minimized: false,
        })
        .unwrap();
    }

    #[test]
    fn removal_touches_only_orchard_shortcuts() {
        let root = std::env::temp_dir().join(format!("wsm-unlnk-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = LauncherDirs { app_data: root.join("appdata"), desktops: vec![root.join("desktop")] };
        let menu = dirs.app_data.join(r"Microsoft\Windows\Start Menu\Programs\Orchard macOS Apps");
        let desk = &dirs.desktops[0];
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // Another copy of wsm, which exists: the test executable.
        let other = std::env::current_exe().unwrap();
        let id = Some("Orchard.macOS.App.Safari");
        let files = [
            menu.join("Kept (macOS).lnk"),
            menu.join("Gone (macOS).lnk"),
            desk.join("Gone (macOS).lnk"),
            menu.join("Other (work).lnk"),
            menu.join("Mine.lnk"),
            desk.join("Mine.lnk"),
            desk.join("Elsewhere (macOS).lnk"),
            menu.join("Old (macOS).lnk"),
        ];
        for (i, path) in files.iter().enumerate() {
            let target = if i == 6 { other.clone() } else { bin.join("wsm.exe") };
            shortcut(path, &target, if matches!(i, 4 | 5 | 7) { None } else { id });
        }
        let keep = [menu.join("kept (macOS).lnk")];
        assert_eq!(remove_stale_shortcuts(&menu, &dirs.desktops, "(macOS)", &keep), 2);
        assert!(!files[7].exists(), "of 0.1.3, without an ID");
        assert!(!files[1].exists() && !files[2].exists());
        assert!(files[0].exists() && files[3].exists() && files[4].exists());

        assert_eq!(remove_windows_launchers(&dirs, &bin).len(), 2);
        assert!(!files[0].exists() && !files[3].exists());
        assert!(files[4].exists() && files[5].exists() && files[6].exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn removes_only_its_own_file_associations() {
        use windows::Win32::System::Registry::{REG_SZ, RegSetKeyValueW};
        let base = format!(r"Software\OrchardTest-{}", std::process::id());
        let classes = format!(r"{base}\Classes");
        let set = |key: &str, value: &str| {
            let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
            // SAFETY: `data` outlives the call and the length is its size in bytes.
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    &HSTRING::from(format!(r"{classes}\{key}")),
                    None,
                    REG_SZ.0,
                    Some(data.as_ptr().cast()),
                    (data.len() * 2) as u32,
                )
            }
            .ok()
            .unwrap();
        };
        let dir = std::env::temp_dir().join(format!("wsm-assoc-{}", std::process::id()));
        let mine = format!("\"{}\" install \"%1\"", dir.join("wsm.exe").display());
        let other = format!("\"{}\" install \"%1\"", std::env::current_exe().unwrap().display());
        set(".dmg", "Orchard.MacDiskImage");
        set(r"Orchard.MacDiskImage\shell\open\command", &mine);
        set(".pkg", "Someone.Else");
        set(r"Orchard.MacPackage\shell\open\command", &mine);
        set(".app", "Orchard.MacAppBundle");
        set(r"Orchard.MacAppBundle\shell\open\command", &other);

        assert_eq!(remove_file_associations(&classes, &dir), [".dmg", ".pkg"]);
        let read = |key: &str| registry_default(&format!(r"{classes}\{key}"));
        assert_eq!(read(".dmg"), None);
        assert_eq!(read(".pkg").as_deref(), Some("Someone.Else"));
        assert_eq!(read(".app").as_deref(), Some("Orchard.MacAppBundle"));
        assert!(read(r"Orchard.MacAppBundle\shell\open\command").is_some());
        // SAFETY: removes only this test's key.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&base)) }.ok().unwrap();
        // SAFETY: as above; the tree delete leaves the key itself on some Windows versions.
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(&base)) };
    }

    #[test]
    fn writes_a_shortcut_with_an_app_id() {
        let dir = std::env::temp_dir().join(format!("wsm-lnk-test-{}", std::process::id()));
        let lnk = dir.join("Safari (macOS).lnk");
        let exe = std::env::current_exe().unwrap();
        create_shell_link(&ShellLinkSpec {
            path: &lnk,
            target: &exe,
            arguments: "run \"Safari\"",
            description: "Open Safari from macOS (Orchard)",
            icon: None,
            app_id: Some("Orchard.macOS.App.Safari"),
            start_minimized: true,
        })
        .unwrap();
        assert!(lnk.is_file());
        // Read the ID back through the shortcut's property store.
        let _com = ComScope::enter();
        unsafe {
            let link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            let file: IPersistFile = link.cast().unwrap();
            file.Load(&HSTRING::from(lnk.as_os_str()), windows::Win32::System::Com::STGM(0))
                .unwrap();
            let store: IPropertyStore = link.cast().unwrap();
            // The variant's Drop frees the returned string.
            let v = store.GetValue(&PKEY_ID).unwrap();
            let inner = &*v.Anonymous.Anonymous;
            assert_eq!(inner.vt, VT_LPWSTR);
            assert_eq!(inner.Anonymous.pwszVal.to_string().unwrap(), "Orchard.macOS.App.Safari");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
