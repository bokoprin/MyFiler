use std::sync::mpsc;
use windows::core::{implement, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, POINTL, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, DeleteObject, HFONT, LOGFONTW,
};
use windows::Win32::System::Com::{
    IDataObject, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
    RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Shell::{DragQueryFileW, SHCreateDataObject, SHParseDisplayName, ILFindLastID};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowTextLengthW, GetWindowTextW, PostMessageW, SendMessageW,
    SetWindowTextW, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, WM_APP, WM_SETFONT,
};
use crate::winutil::{from_wide_slice, to_wide};

// ---------- アプリ内カスタムメッセージ ----------
pub const WM_APP_WORK_DONE: u32 = WM_APP + 1;
pub const WM_APP_TREE_DRIVES: u32 = WM_APP + 2;
pub const WM_APP_TREE_CHILDREN: u32 = WM_APP + 3;
pub const WM_APP_FS_CHANGED: u32 = WM_APP + 4;
pub const WM_APP_DROP_EXECUTE: u32 = WM_APP + 5;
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
    fn QueryContinueDrag(&self, fescapepressed: BOOL, grfkeystate: MODIFIERKEYS_FLAGS) -> windows::core::HRESULT {
        // DRAGDROP_S_CANCEL = 0x00040101, DRAGDROP_S_DROP = 0x00040100, S_OK = 0
        if fescapepressed.as_bool() {
            return windows::core::HRESULT(0x0004_0101);
        }
        // MK_LBUTTON = 1, MK_RBUTTON = 2
        if (grfkeystate.0 & 3) == 0 {
            return windows::core::HRESULT(0x0004_0100);
        }
        windows::core::HRESULT(0)
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> windows::core::HRESULT {
        // DRAGDROP_S_USEDEFAULTCURSORS = 0x00040102
        windows::core::HRESULT(0x0004_0102)
    }
}

/// 選択ファイル群の OLE ドラッグを開始する（エクスプローラー・他ペイン・ツリー・タブへドロップ可能）。
pub fn start_file_drag(paths: &[String]) {
    if paths.is_empty() {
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
                // ランチャー（CLaunch 等）はショートカット登録として LINK で受け取るため LINK も許可する
                let _ = DoDragDrop(&data_obj, &source, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK, &mut effect);
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(parent_pidl as *const _));
        }
        for p in pidls {
            windows::Win32::System::Com::CoTaskMemFree(Some(p as *const _));
        }
    }
}
