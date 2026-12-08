use std::sync::mpsc;
use windows::core::{implement, HRESULT, PCWSTR};
use windows::Win32::Foundation::{BOOL, DV_E_FORMATETC, E_NOTIMPL, GlobalFree, HGLOBAL, HWND, LPARAM, POINT, POINTL, RECT, S_FALSE, S_OK, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, HFONT, LOGFONTW,
};
use windows::Win32::System::Com::{
    IAdviseSink, IDataObject, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA,
    DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
    RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, ILFindLastID, SHCreateDataObject, SHParseDisplayName};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowTextLengthW, GetWindowTextW, PostMessageW, SendMessageW,
    SetWindowTextW, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, WM_APP, WM_SETFONT,
};
use crate::winutil::{from_wide_slice, parent_dir, path_equals, to_wide};

// ---------- アプリ内カスタムメッセージ ----------
pub const WM_APP_WORK_DONE: u32 = WM_APP + 1;
pub const WM_APP_DEFERRED_INIT: u32 = WM_APP + 6;

#[link(name = "uxtheme")]
unsafe extern "system" {
    fn SetWindowTheme(hwnd: HWND, pszSubAppName: *const u16, pszSubIdList: *const u16) -> i32;
}

pub fn enable_explorer_theme(hwnd: HWND) {
    let w = to_wide("Explorer");
    unsafe {
        let _ = SetWindowTheme(hwnd, w.as_ptr(), std::ptr::null());
    }
}

pub fn window_dpi(hwnd: HWND) -> u32 {
    let d = unsafe { GetDpiForWindow(hwnd) };
    if d >= 96 { d } else { 96 }
}

pub fn scale_dpi(logical: i32, dpi: u32) -> i32 {
    ((logical as f64) * (dpi as f64) / 96.0).round() as i32
}

pub fn unscale_dpi(device: i32, dpi: u32) -> i32 {
    ((device as f64) * 96.0 / (dpi.max(96) as f64)).round() as i32
}

/// Windows 標準のメッセージフォントをベースに、指定 DPI・ズーム倍率の HFONT を作る。
pub fn create_ui_font(dpi: u32, zoom_percent: i32) -> HFONT {
    let dpi = dpi.max(96);
    let mut ncm = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut _),
            0,
            dpi,
        )
    };
    let mut lf: LOGFONTW = if ok.is_ok() {
        ncm.lfMessageFont
    } else {
        let mut f = LOGFONTW::default();
        f.lfHeight = -scale_dpi(12, dpi);
        let name = to_wide("Yu Gothic UI");
        for (i, &c) in name.iter().take(31).enumerate() {
            f.lfFaceName[i] = c;
        }
        f
    };
    let base_h = if lf.lfHeight == 0 { -scale_dpi(12, dpi) } else { lf.lfHeight };
    lf.lfHeight = ((base_h as f64) * (zoom_percent.clamp(50, 300) as f64) / 100.0).round() as i32;
    if lf.lfHeight == 0 {
        lf.lfHeight = -1;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

pub fn font_pixel_height(dpi: u32, zoom_percent: i32) -> i32 {
    let mut ncm = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let base = unsafe {
        if SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut _),
            0,
            dpi.max(96),
        )
        .is_ok()
        {
            ncm.lfMessageFont.lfHeight.abs().max(10)
        } else {
            scale_dpi(12, dpi)
        }
    };
    ((base as f64) * (zoom_percent.clamp(50, 300) as f64) / 100.0).round() as i32
}

pub fn set_font(hwnd: HWND, font: HFONT, redraw: bool) {
    if !hwnd.is_invalid() && !font.is_invalid() {
        unsafe {
            SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(if redraw { 1 } else { 0 }));
        }
    }
}

pub fn delete_font(font: &mut HFONT) {
    if !font.is_invalid() {
        unsafe { let _ = DeleteObject(*font); }
        *font = HFONT::default();
    }
}

pub fn get_window_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        GetWindowTextW(hwnd, &mut buf);
        from_wide_slice(&buf)
    }
}

pub fn set_window_text(hwnd: HWND, text: &str) {
    let w = to_wide(text);
    unsafe { let _ = SetWindowTextW(hwnd, PCWSTR(w.as_ptr())); }
}

pub fn client_rect(hwnd: HWND) -> RECT {
    let mut rc = RECT::default();
    unsafe { let _ = GetClientRect(hwnd, &mut rc); }
    rc
}

pub fn post_ui_callback(hwnd_raw: isize, tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>, f: impl FnOnce() + Send + 'static) {
    if tx.send(Box::new(f)).is_ok() && hwnd_raw != 0 {
        unsafe { let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_APP_WORK_DONE, WPARAM(0), LPARAM(0)); }
    }
}

// ---------- OLE ドラッグ＆ドロップ（共通 IDropTarget / DoDragDrop） ----------

pub fn extract_hdrop_files(data: &IDataObject) -> Option<Vec<String>> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let medium: STGMEDIUM = unsafe { data.GetData(&fmt).ok()? };
    let mut files = Vec::new();
    unsafe {
        let hdrop = windows::Win32::UI::Shell::HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            if len > 0 {
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(hdrop, i, Some(&mut buf));
                files.push(from_wide_slice(&buf));
            }
        }
        windows::Win32::System::Ole::ReleaseStgMedium(&medium as *const _ as *mut _);
    }
    if files.is_empty() { None } else { Some(files) }
}

pub trait DropHandler {
    fn on_drag_over(&self, pt: POINT, key_state: u32, allowed: u32, files: &[String]) -> u32;
    fn on_drag_leave(&self);
    fn on_drop(&self, pt: POINT, effect: u32, files: Vec<String>);
}

#[implement(IDropTarget)]
struct ComDropTarget {
    handler: Box<dyn DropHandler>,
    cached_files: std::cell::RefCell<Option<Vec<String>>>,
}

impl IDropTarget_Impl for ComDropTarget_Impl {
    fn DragEnter(
        &self,
        pdataobj: Option<&IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let files = pdataobj.and_then(extract_hdrop_files);
        let eff = if let Some(ref f) = files {
            let allowed = unsafe { (*pdweffect).0 };
            self.handler.on_drag_over(POINT { x: pt.x, y: pt.y }, grfkeystate.0, allowed, f)
        } else {
            0
        };
        *self.cached_files.borrow_mut() = files;
        unsafe { *pdweffect = DROPEFFECT(eff); }
        Ok(())
    }

    fn DragOver(
        &self,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let eff = if let Some(ref f) = *self.cached_files.borrow() {
            let allowed = unsafe { (*pdweffect).0 };
            self.handler.on_drag_over(POINT { x: pt.x, y: pt.y }, grfkeystate.0, allowed, f)
        } else {
            0
        };
        unsafe { *pdweffect = DROPEFFECT(eff); }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        *self.cached_files.borrow_mut() = None;
        self.handler.on_drag_leave();
        Ok(())
    }

    fn Drop(
        &self,
        pdataobj: Option<&IDataObject>,
        grfkeystate: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdweffect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let files = self.cached_files.borrow_mut().take().or_else(|| pdataobj.and_then(extract_hdrop_files));
        if let Some(f) = files {
            let allowed = unsafe { (*pdweffect).0 };
            let eff = self.handler.on_drag_over(POINT { x: pt.x, y: pt.y }, grfkeystate.0, allowed, &f);
            unsafe { *pdweffect = DROPEFFECT(eff); }
            if eff != 0 {
                self.handler.on_drop(POINT { x: pt.x, y: pt.y }, eff, f);
            }
        } else {
            unsafe { *pdweffect = DROPEFFECT_NONE; }
        }
        self.handler.on_drag_leave();
        Ok(())
    }
}

pub fn register_drop_target(hwnd: HWND, handler: Box<dyn DropHandler>) {
    let target: IDropTarget = ComDropTarget {
        handler,
        cached_files: std::cell::RefCell::new(None),
    }
    .into();
    unsafe { let _ = RegisterDragDrop(hwnd, &target); }
}

pub fn revoke_drop_target(hwnd: HWND) {
    if !hwnd.is_invalid() {
        unsafe { let _ = RevokeDragDrop(hwnd); }
    }
}

#[implement(IDropSource)]
struct SimpleDropSource;

impl IDropSource_Impl for SimpleDropSource_Impl {
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> HRESULT {
        if fescapepressed.as_bool() {
            return HRESULT(0x0004_0101); // DRAGDROP_S_CANCEL
        }
        if (grfkeystate.0 & 3) == 0 {
            return HRESULT(0x0004_0100); // DRAGDROP_S_DROP
        }
        S_OK
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
        HRESULT(0x0004_0102) // DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// 親フォルダーが異なる複数ファイル（検索結果など）用の CF_HDROP IDataObject。
#[implement(IDataObject)]
struct HdropDataObject {
    paths: Vec<String>,
}

impl HdropDataObject {
    fn is_hdrop(fmt: *const FORMATETC) -> bool {
        if fmt.is_null() {
            return false;
        }
        let f = unsafe { &*fmt };
        f.cfFormat == CF_HDROP.0
            && (f.tymed & (TYMED_HGLOBAL.0 as u32)) != 0
            && f.lindex == -1
    }

    fn build_hdrop(&self) -> windows::core::Result<HGLOBAL> {
        let mut wide_list: Vec<u16> = Vec::new();
        for p in &self.paths {
            wide_list.extend(p.encode_utf16());
            wide_list.push(0);
        }
        wide_list.push(0);
        let header_size = std::mem::size_of::<DROPFILES>();
        let total_bytes = header_size + wide_list.len() * 2;
        unsafe {
            let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes)?;
            let ptr = GlobalLock(hmem) as *mut u8;
            if ptr.is_null() {
                let _ = GlobalFree(hmem);
                return Err(windows::core::Error::from_win32());
            }
            let df = ptr as *mut DROPFILES;
            (*df).pFiles = header_size as u32;
            (*df).fWide = true.into();
            std::ptr::copy_nonoverlapping(wide_list.as_ptr() as *const u8, ptr.add(header_size), wide_list.len() * 2);
            let _ = GlobalUnlock(hmem);
            Ok(hmem)
        }
    }
}

impl IDataObject_Impl for HdropDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if !HdropDataObject::is_hdrop(pformatetcin) {
            return Err(windows::core::Error::from(DV_E_FORMATETC));
        }
        let hmem = self.build_hdrop()?;
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hmem },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(&self, _pformatetc: *const FORMATETC, _pmedium: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(windows::core::Error::from(E_NOTIMPL))
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if HdropDataObject::is_hdrop(pformatetc) { S_OK } else { DV_E_FORMATETC }
    }

    fn GetCanonicalFormatEtc(&self, _pformatectin: *const FORMATETC, pformatetcout: *mut FORMATETC) -> HRESULT {
        if !pformatetcout.is_null() {
            unsafe { (*pformatetcout).ptd = std::ptr::null_mut(); }
        }
        HRESULT(0x0004_0130) // DATA_S_SAMEFORMATETC
    }

    fn SetData(&self, _pformatetc: *const FORMATETC, _pmedium: *const STGMEDIUM, _frelease: BOOL) -> windows::core::Result<()> {
        Err(windows::core::Error::from(E_NOTIMPL))
    }

    fn EnumFormatEtc(&self, _dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        Err(windows::core::Error::from(E_NOTIMPL))
    }

    fn DAdvise(&self, _pformatetc: *const FORMATETC, _advf: u32, _padvsink: Option<&IAdviseSink>) -> windows::core::Result<u32> {
        Err(windows::core::Error::from(E_NOTIMPL))
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows::core::Result<()> {
        Err(windows::core::Error::from(E_NOTIMPL))
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(windows::core::Error::from(S_FALSE))
    }
}

/// 選択ファイル群の OLE ドラッグを開始する（エクスプローラー・他ペイン・ツリー・タブへドロップ可能）。
pub fn start_file_drag(paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    let first_parent = parent_dir(&paths[0]).unwrap_or_default();
    let same_parent = paths.iter().all(|p| {
        parent_dir(p).map(|par| path_equals(&par, &first_parent)).unwrap_or(false)
    });

    if !same_parent {
        let data_obj: IDataObject = HdropDataObject { paths: paths.to_vec() }.into();
        let source: IDropSource = SimpleDropSource.into();
        let mut effect = DROPEFFECT_NONE;
        unsafe {
            let _ = DoDragDrop(&data_obj, &source, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, &mut effect);
        }
        return;
    }

    let mut pidls = Vec::with_capacity(paths.len());
    for p in paths {
        let w = to_wide(p);
        let mut pidl = std::ptr::null_mut();
        if unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) }.is_ok() && !pidl.is_null() {
            pidls.push(pidl);
        }
    }
    if pidls.is_empty() {
        return;
    }
    unsafe {
        let parent_pidl = windows::Win32::UI::Shell::ILClone(pidls[0]);
        if !parent_pidl.is_null() {
            let _ = windows::Win32::UI::Shell::ILRemoveLastID(Some(parent_pidl));
            let children: Vec<*const windows::Win32::UI::Shell::Common::ITEMIDLIST> =
                pidls.iter().map(|&p| ILFindLastID(p) as *const _).collect();
            if let Ok(data_obj) = SHCreateDataObject::<_, IDataObject>(Some(parent_pidl as *const _), Some(&children), None) {
                let source: IDropSource = SimpleDropSource.into();
                let mut effect = DROPEFFECT_NONE;
                let _ = DoDragDrop(&data_obj, &source, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, &mut effect);
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(parent_pidl as *const _));
        }
        for p in pidls {
            windows::Win32::System::Com::CoTaskMemFree(Some(p as *const _));
        }
    }
}
