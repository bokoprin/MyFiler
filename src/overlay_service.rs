use std::sync::mpsc::{self, SyncSender};
use std::sync::OnceLock;
use windows::core::{Interface, PCWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::Shell::{IShellFolder, IShellIconOverlay, SHGetDesktopFolder};
use crate::winutil::{log_error, to_wide};

pub struct OverlayRequest {
    pub folder: String,
    pub names: Vec<String>,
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
                let mut current_folder: Option<String> = None;
                let mut folder_obj: Option<IShellFolder> = None;
                while let Ok(req) = rx.recv() {
                    let mut results = None;
                    if (req.is_wanted)() {
                        let need_rebind = current_folder
                            .as_deref()
                            .map(|f| !f.eq_ignore_ascii_case(&req.folder))
                            .unwrap_or(true);
                        if need_rebind {
                            folder_obj = desktop.as_ref().and_then(|d| bind_folder(d, &req.folder));
                            current_folder = Some(req.folder.clone());
                        }
                        results = lookup(folder_obj.as_ref(), &req);
                    }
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

fn lookup(folder: Option<&IShellFolder>, req: &OverlayRequest) -> Option<Vec<(String, i32)>> {
    let overlay: Option<IShellIconOverlay> = folder.and_then(|f| f.cast::<IShellIconOverlay>().ok());
    let mut out = Vec::with_capacity(req.names.len());
    for name in &req.names {
        if !(req.is_wanted)() {
            return None;
        }
        let mut icon = -1i32;
        if let (Some(sf), Some(ov)) = (folder, &overlay) {
            let w = to_wide(name);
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
        out.push((name.clone(), icon));
    }
    Some(out)
}
