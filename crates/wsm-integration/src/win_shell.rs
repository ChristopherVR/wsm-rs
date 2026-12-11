//! Windows shell integration: `.lnk` shortcuts with an AppUserModelID, and per-window taskbar
//! identity with relaunch properties.
//!
//! A seamless macOS window and the Start Menu shortcut of the same app carry the same
//! `System.AppUserModel.ID` (see [`crate::shortcuts::app_user_model_id`]), so Windows groups them
//! on one taskbar button. The window also carries `RelaunchCommand` (`wsm run <App>`),
//! `RelaunchDisplayNameResource`, and `RelaunchIconResource`, so pinning a running Mac window
//! pins that app instead of `wsm.exe`. The property order (relaunch properties, then the ID)
//! follows WSM's compositor (https://github.com/mxhm11cr/WSM, Apache-2.0).

use std::path::Path;

use anyhow::{Context, Result};
use windows::Win32::Foundation::{HWND, PROPERTYKEY};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{IShellLinkW, SHStrDupW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE;
use windows::core::{GUID, HSTRING, Interface};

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
