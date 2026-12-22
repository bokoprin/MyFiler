use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Controls::{
    IImageList, ImageList_Create, ImageList_Destroy, ImageList_ReplaceIcon, HIMAGELIST,
    ILC_COLOR32, ILC_MASK, ILD_TRANSPARENT,
};
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, SHGetImageList, SHParseDisplayName, SHFILEINFOW, SHGFI_PIDL,
    SHGFI_SYSICONINDEX, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHIL_EXTRALARGE, SHIL_LARGE,
    SHIL_SMALL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyImage, CreateIconIndirect, DestroyIcon, DrawIconEx, GetSystemMetrics, PostMessageW,
    DI_NORMAL, HICON, ICONINFO, IMAGE_ICON, LR_COPYRETURNORG, SM_CXICON, SM_CXSMICON, WM_APP,
};
use crate::computer::is_computer_path;
use crate::entry::FileEntry;
use crate::shell_worker;
use crate::winutil::{from_wide_slice, to_wide};

pub const WM_APP_ICONS_UPDATED: u32 = WM_APP + 10;

pub const MIN_ICON_SIZE: i32 = 16;
pub const MAX_ICON_SIZE: i32 = 48;

/// 種類名が新しく分かるたびに増える番号（種類で並べた一覧の並べ直しに使う）。
static TYPES_VERSION: AtomicU64 = AtomicU64::new(0);

pub fn types_version() -> u64 {
    TYPES_VERSION.load(Ordering::Relaxed)
}

/// 種類名の問い合わせが残っていなければ、現在の番号を返す。
pub fn settled_types_version() -> Option<u64> {
    let s = state().lock().ok()?;
    s.pending_types.is_empty().then(types_version)
}

struct PendingIconResult {
    generation: u32,
    key: String,
    hicon: isize, // HICON (0 = failed)
}

struct IconState {
    himl: isize, // HIMAGELIST
    size: i32,
    generation: u32,
    icon_map: HashMap<String, i32>,
    base_icons: HashMap<i32, isize>, // index -> HICON (for overlay composition)
    overlay_map: HashMap<u64, i32>,
    pending_icons: HashSet<String>,
    pending_types: HashSet<String>,
    notify_hwnd: isize,
}

static STATE: OnceLock<Mutex<IconState>> = OnceLock::new();
static TYPE_MAP: OnceLock<RwLock<HashMap<String, Box<str>>>> = OnceLock::new();
static READY_ICONS: OnceLock<Mutex<Vec<PendingIconResult>>> = OnceLock::new();

fn state() -> &'static Mutex<IconState> {
    STATE.get_or_init(|| {
        let sm = unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(MIN_ICON_SIZE, MAX_ICON_SIZE);
        let himl = unsafe { ImageList_Create(sm, sm, ILC_COLOR32 | ILC_MASK, 32, 32) };
        Mutex::new(IconState {
            himl: himl.0 as isize,
            size: sm,
            generation: 0,
            icon_map: HashMap::new(),
            base_icons: HashMap::new(),
            overlay_map: HashMap::new(),
            pending_icons: HashSet::new(),
            pending_types: HashSet::new(),
            notify_hwnd: 0,
        })
    })
}

fn type_map() -> &'static RwLock<HashMap<String, Box<str>>> {
    TYPE_MAP.get_or_init(|| RwLock::new(HashMap::new()))
}

fn ready_queue() -> &'static Mutex<Vec<PendingIconResult>> {
    READY_ICONS.get_or_init(|| Mutex::new(Vec::new()))
}

/// システムイメージリストを起動時に一度だけ準備する（shell32 の FileIconInit、序数 660）。
pub fn init_system_icons() {
    let _ = shell_worker::post(init_system_icons_sync);
}

fn init_system_icons_sync() {
    use windows::core::PCSTR;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    unsafe {
        let Ok(h) = LoadLibraryExW(windows::core::w!("shell32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            return;
        };
        let Some(f) = GetProcAddress(h, PCSTR(660usize as *const u8)) else {
            return;
        };
        let file_icon_init: unsafe extern "system" fn(windows::Win32::Foundation::BOOL) -> windows::Win32::Foundation::BOOL =
            std::mem::transmute(f);
        let _ = file_icon_init(true.into());
    }
}

pub fn set_notify_hwnd(hwnd: HWND) {
    if let Ok(mut s) = state().lock() {
        s.notify_hwnd = hwnd.0 as isize;
    }
}

pub fn himl() -> HIMAGELIST {
    HIMAGELIST(state().lock().map(|s| s.himl).unwrap_or(0))
}

pub fn icon_size() -> i32 {
    state().lock().map(|s| s.size).unwrap_or(16)
}

/// アイコンサイズを変更する。サイズが変わったら新しい HIMAGELIST を用意し、
/// コントロールへ差し替えた後に破棄すべき旧 HIMAGELIST を Some(...) で返す。
pub fn set_icon_size(size: i32) -> Option<HIMAGELIST> {
    let size = size.clamp(MIN_ICON_SIZE, MAX_ICON_SIZE);
    let mut s = state().lock().ok()?;
    if s.size == size {
        return None;
    }
    s.generation = s.generation.wrapping_add(1);
    s.size = size;
    s.icon_map.clear();
    s.overlay_map.clear();
    s.pending_icons.clear();
    for (_, h) in s.base_icons.drain() {
        if h != 0 {
            unsafe { let _ = DestroyIcon(HICON(h as *mut _)); }
        }
    }
    let old_himl = s.himl;
    let new_himl = unsafe { ImageList_Create(size, size, ILC_COLOR32 | ILC_MASK, 32, 32) };
    s.himl = new_himl.0 as isize;
    Some(HIMAGELIST(old_himl))
}

/// すべての ListView/TreeView から外した後の旧 HIMAGELIST を破棄する。
pub fn destroy_himl(himl: HIMAGELIST) {
    if !himl.is_invalid() {
        unsafe { let _ = ImageList_Destroy(himl); }
    }
}

/// バックグラウンドで取得完了したアイコンを UI スレッドの ImageList へ反映する。
pub fn drain_ready_icons() -> bool {
    let items: Vec<PendingIconResult> = {
        let Ok(mut q) = ready_queue().lock() else { return false };
        if q.is_empty() {
            return false;
        }
        std::mem::take(&mut *q)
    };
    let Ok(mut s) = state().lock() else { return false };
    let mut changed = false;
    for item in items {
        s.pending_icons.remove(&item.key);
        if item.generation != s.generation {
            if item.hicon != 0 {
                unsafe { let _ = DestroyIcon(HICON(item.hicon as *mut _)); }
            }
            continue;
        }
        if item.hicon == 0 {
            s.icon_map.insert(item.key, -1);
            continue;
        }
        let hicon = HICON(item.hicon as *mut _);
        let idx = unsafe { ImageList_ReplaceIcon(HIMAGELIST(s.himl), -1, hicon) };
        if idx >= 0 {
            s.icon_map.insert(item.key, idx);
            s.base_icons.insert(idx, item.hicon);
            changed = true;
        } else {
            unsafe { let _ = DestroyIcon(hicon); }
            s.icon_map.insert(item.key, -1);
        }
    }
    changed
}

pub fn folder_index() -> i32 {
    get_icon("<dir>", "folder", 0x10, true)
}

pub fn for_path(path: &str) -> i32 {
    let key = format!("path:{}", path.to_lowercase());
    get_icon(&key, path, 0, false)
}

#[inline]
fn lower_ascii_stack<'a>(s: &str, buf: &'a mut [u8; 32]) -> Option<&'a str> {
    if s.len() <= buf.len() && s.is_ascii() {
        for (i, b) in s.bytes().enumerate() {
            buf[i] = b.to_ascii_lowercase();
        }
        Some(unsafe { std::str::from_utf8_unchecked(&buf[..s.len()]) })
    } else {
        None
    }
}

pub fn for_entry(e: &FileEntry) -> i32 {
    if let Some(loc) = &e.location_path {
        return for_path(loc);
    }
    if e.is_dir {
        return folder_index();
    }
    let ext_raw = e.ext();
    let mut stack = [0u8; 32];
    if let Some(ext) = lower_ascii_stack(ext_raw, &mut stack) {
        // キャッシュヒット時はヒープ確保ゼロで即リターン
        if let Ok(s) = state().lock() {
            if let Some(&idx) = s.icon_map.get(ext) {
                return idx;
            }
        }
        let query = format!("x{}", ext);
        return get_icon(ext, &query, 0x80, true);
    }
    let ext = ext_raw.to_lowercase();
    let query = format!("x{}", ext);
    get_icon(&ext, &query, 0x80, true)
}

fn get_icon(key: &str, query: &str, attr: u32, use_attr: bool) -> i32 {
    let Ok(mut s) = state().lock() else { return -1 };
    if let Some(&idx) = s.icon_map.get(key) {
        return idx;
    }
    if s.icon_map.len() + s.pending_icons.len() >= 512 {
        return -1;
    }
    if !s.pending_icons.insert(key.to_string()) {
        return -1;
    }
    let cur_gen = s.generation;
    let size = s.size;
    let notify = s.notify_hwnd;
    let key_owned = key.to_string();
    let query_owned = query.to_string();
    drop(s);

    let ok = shell_worker::post(move || {
        let mut hicon = load_hicon(&query_owned, attr, use_attr, size);
        for wait_ms in [50u64, 150, 300] {
            if !hicon.is_invalid() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(wait_ms));
            hicon = load_hicon(&query_owned, attr, use_attr, size);
        }
        if let Ok(mut q) = ready_queue().lock() {
            q.push(PendingIconResult {
                generation: cur_gen,
                key: key_owned,
                hicon: hicon.0 as isize,
            });
        } else if !hicon.is_invalid() {
            unsafe { let _ = DestroyIcon(hicon); }
        }
        if notify != 0 {
            unsafe {
                let _ = PostMessageW(HWND(notify as *mut _), WM_APP_ICONS_UPDATED, WPARAM(0), LPARAM(0));
            }
        }
    });
    if !ok {
        if let Ok(mut s) = state().lock() {
            s.pending_icons.remove(key);
        }
    }
    -1
}

/// 種類名を既存バッファへ直接書き込む（通常拡張子のキャッシュヒット時はヒープ確保ゼロ）。
pub fn write_type_name(e: &FileEntry, out: &mut String) {
    if e.is_computer() {
        out.push_str("システム フォルダー");
        return;
    }
    if e.location_path.is_some() {
        out.push_str("ドライブ");
        return;
    }
    if e.is_dir {
        out.push_str("ファイル フォルダー");
        return;
    }
    let ext_raw = e.ext();
    let mut stack = [0u8; 32];
    let owned_ext;
    let ext: &str = if let Some(s) = lower_ascii_stack(ext_raw, &mut stack) {
        s
    } else {
        owned_ext = ext_raw.to_lowercase();
        &owned_ext
    };
    if let Ok(tm) = type_map().read() {
        if let Some(cached) = tm.get(ext) {
            out.push_str(cached);
            return;
        }
    }
    let ext_owned = ext.to_string();
    let (should_query, notify) = if let Ok(mut s) = state().lock() {
        (s.pending_types.len() < 512 && s.pending_types.insert(ext_owned.clone()), s.notify_hwnd)
    } else {
        (false, 0)
    };
    if should_query {
        let ext_key = ext_owned.clone();
        let posted = shell_worker::post(move || {
            let name = read_type_sync(&ext_owned);
            let mut added = false;
            if let Ok(mut tm) = type_map().write() {
                if tm.len() < 1024 {
                    tm.insert(ext_owned.clone(), name.into_boxed_str());
                    added = true;
                }
            }
            if let Ok(mut s) = state().lock() {
                if added {
                    TYPES_VERSION.fetch_add(1, Ordering::Relaxed);
                }
                s.pending_types.remove(&ext_owned);
            }
            // 上限で覚えられなかったときに知らせると、再描画と問い合わせを繰り返してしまう
            if added && notify != 0 {
                unsafe {
                    let _ = PostMessageW(HWND(notify as *mut _), WM_APP_ICONS_UPDATED, WPARAM(0), LPARAM(0));
                }
            }
        });
        if !posted && let Ok(mut s) = state().lock() {
            s.pending_types.remove(&ext_key);
        }
    }
    if ext.len() > 1 {
        for b in ext[1..].bytes() {
            if b.is_ascii() {
                out.push(b.to_ascii_uppercase() as char);
            } else {
                out.push_str(&ext[1..].to_uppercase());
                out.push_str(" ファイル");
                return;
            }
        }
        out.push_str(" ファイル");
    } else {
        out.push_str("ファイル");
    }
}

pub fn type_name(e: &FileEntry) -> String {
    let mut s = String::with_capacity(24);
    write_type_name(e, &mut s);
    s
}

fn read_type_sync(ext: &str) -> String {
    let query = to_wide(&format!("x{}", ext));
    let mut info = SHFILEINFOW::default();
    unsafe {
        SHGetFileInfoW(
            PCWSTR(query.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
    }
    let s = from_wide_slice(&info.szTypeName);
    if s.is_empty() {
        format!("{} ファイル", ext)
    } else {
        s
    }
}

fn system_image_list(size: i32) -> Option<IImageList> {
    let sm = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let lg = unsafe { GetSystemMetrics(SM_CXICON) };
    let kind = if size <= sm {
        SHIL_SMALL
    } else if size <= lg {
        SHIL_LARGE
    } else {
        SHIL_EXTRALARGE
    };
    unsafe { SHGetImageList::<IImageList>(kind as i32).ok() }
}

fn load_hicon(query: &str, attr: u32, use_attr: bool, size: i32) -> HICON {
    let mut info = SHFILEINFOW { iIcon: -1, ..Default::default() };
    let mut flags = SHGFI_SYSICONINDEX;
    if use_attr {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let ok = if is_computer_path(Some(query)) {
        let w = to_wide(query);
        let mut pidl = std::ptr::null_mut();
        let hr = unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) };
        if hr.is_err() || pidl.is_null() {
            return HICON::default();
        }
        let r = unsafe {
            SHGetFileInfoW(
                PCWSTR(pidl as *const u16),
                windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                flags | SHGFI_PIDL,
            )
        };
        unsafe { CoTaskMemFree(Some(pidl as *const _)); }
        r != 0
    } else {
        let w = to_wide(query);
        let r = unsafe {
            SHGetFileInfoW(
                PCWSTR(w.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(attr),
                Some(&mut info),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                flags,
            )
        };
        r != 0
    };
    let ok = ok || info.iIcon >= 0;
    if !ok {
        return HICON::default();
    }
    from_system_list(info.iIcon, size)
}

pub fn from_system_list(index: i32, size: i32) -> HICON {
    let Some(list) = system_image_list(size) else {
        return HICON::default();
    };
    let hicon = unsafe { list.GetIcon(index, ILD_TRANSPARENT.0).unwrap_or_default() };
    if hicon.is_invalid() {
        return HICON::default();
    }
    let resized = unsafe {
        CopyImage(
            windows::Win32::Foundation::HANDLE(hicon.0),
            IMAGE_ICON,
            size,
            size,
            LR_COPYRETURNORG,
        )
    };
    match resized {
        Ok(h) if !h.is_invalid() => {
            if h.0 != hicon.0 {
                unsafe { let _ = DestroyIcon(hicon); }
            }
            HICON(h.0)
        }
        _ => hicon,
    }
}

/// base_index にオーバーレイマーク（システムイメージリスト上の overlay_icon 番目）を重ねたアイコン番号を返す。
pub fn with_overlay(base_index: i32, overlay_icon: i32) -> i32 {
    if base_index < 0 || overlay_icon <= 0 {
        return base_index;
    }
    let key = ((base_index as u64) << 32) | (overlay_icon as u32 as u64);
    let Ok(mut s) = state().lock() else { return base_index };
    if let Some(&cached) = s.overlay_map.get(&key) {
        return cached;
    }
    if s.overlay_map.len() >= 512 {
        return base_index;
    }
    let Some(&base_h) = s.base_icons.get(&base_index) else {
        return base_index;
    };
    let size = s.size;
    let himl = HIMAGELIST(s.himl);
    let overlay_h = from_system_list(overlay_icon, size);
    if overlay_h.is_invalid() {
        s.overlay_map.insert(key, base_index);
        return base_index;
    }
    let composite = compose_icons(HICON(base_h as *mut _), overlay_h, size);
    unsafe { let _ = DestroyIcon(overlay_h); }
    let result = if !composite.is_invalid() {
        let idx = unsafe { ImageList_ReplaceIcon(himl, -1, composite) };
        unsafe { let _ = DestroyIcon(composite); }
        if idx >= 0 { idx } else { base_index }
    } else {
        base_index
    };
    s.overlay_map.insert(key, result);
    result
}

fn compose_icons(base: HICON, overlay: HICON, size: i32) -> HICON {
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return HICON::default();
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let hbm_color = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
        if hbm_color.is_invalid() {
            let _ = DeleteDC(hdc);
            return HICON::default();
        }
        let old = SelectObject(hdc, hbm_color);
        let _ = DrawIconEx(hdc, 0, 0, base, size, size, 0, None, DI_NORMAL);
        let _ = DrawIconEx(hdc, 0, 0, overlay, size, size, 0, None, DI_NORMAL);
        SelectObject(hdc, old);

        // 1bpp モノクロマスクを 0 クリア（32bpp カラービットマップのアルファチャンネルが有効になる）
        let stride = (((size as usize + 15) / 16) * 2).max(2);
        let zero_mask = vec![0u8; stride * size.max(1) as usize];
        let hbm_mask = CreateBitmap(size, size, 1, 1, Some(zero_mask.as_ptr() as *const _));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(hbm_color);
        if !hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_mask);
        }
        let _ = DeleteDC(hdc);
        icon
    }
}
