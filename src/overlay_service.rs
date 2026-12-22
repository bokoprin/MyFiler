use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, OnceLock};
use windows::core::{Interface, PCWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Shell::{IShellFolder, IShellIconOverlay, SHGetDesktopFolder};
use crate::winutil::{log_error, to_wide};

/// 問い合わせる項目。key は結果を対応づけるための鍵（一覧側で決める）。
pub struct OverlayItem {
    pub folder: Arc<str>,
    pub name: String,
    pub key: String,
}

pub struct OverlayRequest {
    pub items: Vec<OverlayItem>,
    pub is_wanted: Box<dyn Fn() -> bool + Send>,
    pub done: Box<dyn FnOnce(Option<Vec<(String, i32)>>) + Send>,
}

static SENDER: OnceLock<SyncSender<OverlayRequest>> = OnceLock::new();

fn sender() -> &'static SyncSender<OverlayRequest> {
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<OverlayRequest>(256);
        std::thread::Builder::new()
            .name("MyFiler overlay".into())
            .spawn(move || {
                unsafe { let _ = OleInitialize(None); }
                let desktop = unsafe { SHGetDesktopFolder().ok() };
                let mut bound = BoundFolder { path: None, folder: None, overlay: None };
                while let Ok(req) = rx.recv() {
                    let results = if (req.is_wanted)() { lookup(desktop.as_ref(), &mut bound, &req) } else { None };
                    (req.done)(results);
                }
            })
            .expect("failed to spawn overlay worker");
        tx
    })
}

pub fn query(req: OverlayRequest) {
    if let Err(mpsc::TrySendError::Full(req)) | Err(mpsc::TrySendError::Disconnected(req)) = sender().try_send(req) {
        (req.done)(None);
    }
}

fn bind_folder(desktop: &IShellFolder, path: &str) -> Option<IShellFolder> {
    let w = to_wide(path);
    let mut pidl = std::ptr::null_mut();
    let mut attrs = 0u32;
    let hr = unsafe {
        desktop.ParseDisplayName(None, None, PCWSTR(w.as_ptr()), None, &mut pidl, &mut attrs)
    };
    if hr.is_err() || pidl.is_null() {
        return None;
    }
    let bound = unsafe { desktop.BindToObject::<_, IShellFolder>(pidl, None) };
    unsafe { CoTaskMemFree(Some(pidl as *const _)); }
    match bound {
        Ok(f) => Some(f),
        Err(e) => {
            log_error(&format!("OverlayService.bind_folder: {}", e));
            None
        }
    }
}

/// 直前に開いたフォルダー。同じフォルダーの項目が続く間は開き直さない。
struct BoundFolder {
    path: Option<Arc<str>>,
    folder: Option<IShellFolder>,
    overlay: Option<IShellIconOverlay>,
}

fn lookup(desktop: Option<&IShellFolder>, bound: &mut BoundFolder, req: &OverlayRequest) -> Option<Vec<(String, i32)>> {
    let mut out = Vec::with_capacity(req.items.len());
    for item in &req.items {
        if !(req.is_wanted)() {
            return None;
        }
        if !bound.path.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&item.folder)) {
            bound.folder = desktop.and_then(|d| bind_folder(d, &item.folder));
            bound.overlay = bound.folder.as_ref().and_then(|f| f.cast().ok());
            bound.path = Some(Arc::clone(&item.folder));
        }
        let mut icon = -1i32;
        if let (Some(sf), Some(ov)) = (&bound.folder, &bound.overlay) {
            let w = to_wide(&item.name);
            let mut pidl = std::ptr::null_mut();
            let mut attrs = 0u32;
            let ok = unsafe {
                sf.ParseDisplayName(None, None, PCWSTR(w.as_ptr()), None, &mut pidl, &mut attrs)
            };
            if ok.is_ok() && !pidl.is_null() {
                let mut idx = 0i32;
                let r = unsafe { ov.GetOverlayIconIndex(pidl, &mut idx) };
                if r.is_ok() && idx > 0 {
                    icon = idx;
                }
                unsafe { CoTaskMemFree(Some(pidl as *const _)); }
            }
        }
        out.push((item.key.clone(), icon));
    }
    Some(out)
}
