//! Native Win32 OLE Drag-and-Drop (`DoDragDrop`) source for dragging files seamlessly
//! OUT of macOS (`wsm view` or any seamless app window) directly onto the Windows Desktop,
//! Windows File Explorer, VS Code, browsers, or any other Windows drop target.

use std::cell::Cell;

use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC, E_NOTIMPL,
    GlobalFree, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DoDragDrop, IDropSource,
    IDropSource_Impl, OleInitialize,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{DragAcceptFiles, SHCreateStdEnumFmtEtc};
use windows::core::{BOOL, Error, HRESULT, Result, implement};

thread_local! {
    /// `OleInitialize` is per-thread (it sets up an STA on the calling thread), so the
    /// "already initialized" latch must be per-thread too.
    static OLE_INIT: Cell<bool> = const { Cell::new(false) };
}

fn ensure_ole_initialized() {
    OLE_INIT.with(|init| {
        if !init.get() {
            // S_FALSE (already initialized) still counts as success.
            let ok = unsafe { OleInitialize(None) }.is_ok();
            init.set(ok);
        }
    });
}

fn build_hdrop_hglobal(win_paths: &[String]) -> Option<HGLOBAL> {
    let mut wide: Vec<u16> = Vec::new();
    for p in win_paths {
        if std::path::Path::new(p).exists() {
            wide.extend(p.encode_utf16());
            wide.push(0);
        }
    }
    if wide.is_empty() {
        return None;
    }
    wide.push(0);

    let header_size = 20usize;
    let total = header_size + wide.len() * 2;
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total).ok()?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return None;
        }
        std::ptr::write_bytes(ptr, 0, total);
        // DROPFILES { pFiles = 20, pt = (0,0), fNC = 0, fWide = 1 }
        std::ptr::copy_nonoverlapping((header_size as u32).to_le_bytes().as_ptr(), ptr, 4);
        std::ptr::copy_nonoverlapping(1u32.to_le_bytes().as_ptr(), ptr.add(16), 4);
        std::ptr::copy_nonoverlapping(
            wide.as_ptr() as *const u8,
            ptr.add(header_size),
            wide.len() * 2,
        );
        let _ = GlobalUnlock(hmem);
        Some(hmem)
    }
}

#[implement(IDropSource)]
struct OrchardDropSource;

impl IDropSource_Impl for OrchardDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[implement(IDataObject)]
struct OrchardFileDataObject {
    paths: Vec<String>,
}

impl OrchardFileDataObject {
    fn is_hdrop(fmt: *const FORMATETC) -> bool {
        if fmt.is_null() {
            return false;
        }
        let f = unsafe { &*fmt };
        f.cfFormat == CF_HDROP.0
            && (f.tymed & (TYMED_HGLOBAL.0 as u32)) != 0
            && (f.dwAspect & DVASPECT_CONTENT.0) != 0
    }
}

impl IDataObject_Impl for OrchardFileDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> Result<STGMEDIUM> {
        if !OrchardFileDataObject::is_hdrop(pformatetcin) {
            return Err(Error::from(DV_E_FORMATETC));
        }
        let hglobal = build_hdrop_hglobal(&self.paths).ok_or_else(|| Error::from(DV_E_FORMATETC))?;
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hglobal },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(&self, _pformatetc: *const FORMATETC, _pmedium: *mut STGMEDIUM) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if OrchardFileDataObject::is_hdrop(pformatetc) {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        if !pformatetcout.is_null() {
            unsafe {
                (*pformatetcout).ptd = std::ptr::null_mut();
            }
        }
        windows::Win32::Foundation::DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *const STGMEDIUM,
        _frelease: BOOL,
    ) -> Result<()> {
        Err(Error::from(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(Error::from(E_NOTIMPL));
        }
        let fmt = [FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        }];
        unsafe { SHCreateStdEnumFmtEtc(&fmt) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: windows::core::Ref<'_, IAdviseSink>,
    ) -> Result<u32> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn DUnadvise(&self, _dwconnection: u32) -> Result<()> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(Error::from(OLE_E_ADVISENOTSUPPORTED))
    }
}

/// Keeps a window from accepting files until dropped. Without it, files dragged out of macOS and
/// released over the window they came from are copied back into macOS.
pub struct RefuseDrops(HWND);

impl RefuseDrops {
    pub fn new(hwnd: HWND) -> Self {
        unsafe { DragAcceptFiles(hwnd, false) };
        Self(hwnd)
    }
}

impl Drop for RefuseDrops {
    fn drop(&mut self) {
        unsafe { DragAcceptFiles(self.0, true) };
    }
}

/// Start a native Windows OLE file drag operation (`DoDragDrop`) under the user's held mouse button.
/// Returns `true` if the files were dropped onto a Windows target.
pub fn start_windows_file_drag(win_paths: &[String]) -> bool {
    let valid: Vec<String> = win_paths
        .iter()
        .filter(|p| std::path::Path::new(p).exists())
        .cloned()
        .collect();
    if valid.is_empty() {
        return false;
    }

    ensure_ole_initialized();

    let data_obj: IDataObject = OrchardFileDataObject { paths: valid }.into();
    let drop_src: IDropSource = OrchardDropSource.into();
    let mut effect = DROPEFFECT(0);
    let hr = unsafe {
        DoDragDrop(
            &data_obj,
            &drop_src,
            DROPEFFECT_COPY | DROPEFFECT_LINK,
            &mut effect,
        )
    };
    hr == DRAGDROP_S_DROP && effect.0 != 0 && hr != S_FALSE
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_ACCEPTFILES, WS_POPUP,
    };
    use windows::core::w;

    #[test]
    fn the_source_window_refuses_its_own_drag() {
        unsafe {
            // Never shown.
            let hwnd = CreateWindowExW(
                Default::default(), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, None, None,
            )
            .unwrap();
            let accepts = || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_ACCEPTFILES.0 != 0;
            DragAcceptFiles(hwnd, true);
            assert!(accepts());
            let refuse = RefuseDrops::new(hwnd);
            assert!(!accepts());
            drop(refuse);
            assert!(accepts());
            DestroyWindow(hwnd).unwrap();
        }
    }
}
