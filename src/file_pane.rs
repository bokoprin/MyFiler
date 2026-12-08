use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HFONT, InvalidateRect, ScreenToClient};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::CancelIoEx;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::computer::{self, COMPUTER_PATH};
use crate::dir_reader;
use crate::drive_space;
use crate::entry::{compare_entries, FileEntry, COL_MODIFIED, COL_NAME, COL_SIZE, COL_TYPE, FILE_ATTRIBUTE_REPARSE_POINT};
use crate::format::{format_size, with_commas, write_column_size};
use crate::icon_cache;
use crate::overlay_service::{self, OverlayRequest};
use crate::settings::Settings;
use crate::shortcuts;
use crate::ui_helpers::{
    enable_explorer_theme, font_pixel_height, get_window_text, post_ui_callback, scale_dpi,
    set_font, set_window_text, unscale_dpi, window_dpi,
};
use crate::winutil::{
    expand_env_vars, from_wide_slice, parent_dir, tick_ms, to_wide, to_wide_into,
    trim_end_sep, user_profile_dir, write_filetime_local,
};
use crate::zip_support;
use crate::search::SearchInfo;
use crate::winutil::path_equals as path_eq;

/// 検索したフォルダーからの相対的な場所（そのフォルダー自身なら「.」）。
fn relative_location(root: &str, parent: &str) -> String {
    let r = trim_end_sep(root);
    let p = trim_end_sep(parent);
    if p.len() >= r.len() && p.is_char_boundary(r.len()) && p[..r.len()].eq_ignore_ascii_case(r) {
        let rest = p[r.len()..].trim_start_matches('\\');
        if p.len() == r.len() {
            return ".".to_string();
        }
        if p.as_bytes().get(r.len()) == Some(&b'\\') || r.ends_with('\\') {
            return rest.to_string();
        }
    }
    p.to_string()
}

const SS_OWNERDRAW: u32 = 0x000D;
const SS_CENTERIMAGE: u32 = 0x0200;
const SS_ENDELLIPSIS: u32 = 0x4000;
const EM_SETSEL: u32 = 0x00B1;

pub const COL_TITLES: [&str; 4] = ["名前", "更新日時", "種類", "サイズ"];
pub const DEFAULT_COL_WIDTHS: [i32; 4] = [300, 130, 150, 90];

// 子コントロール ID（ペインごとに base_id + オフセットで識別）
pub const OFF_BACK: isize = 1;
pub const OFF_FWD: isize = 2;
pub const OFF_UP: isize = 3;
pub const OFF_REFRESH: isize = 4;
pub const OFF_ADDRESS: isize = 5;
pub const OFF_FILTER: isize = 6;
pub const OFF_LIST: isize = 7;
pub const OFF_STATUS: isize = 8;
pub const OFF_ACTIVE_BAR: isize = 9;
pub const OFF_CRUMB: isize = 10;
pub const OFF_SEARCH_OPTS: isize = 11;

/// 検索結果タブだけに出す「場所」列（列番号は末尾、表示は名前の右）
pub const COL_LOCATION: usize = 4;
const LOCATION_COL_WIDTH: i32 = 260;

#[derive(Clone)]
pub struct TabSession {
    pub path: String,
    pub filter: String,
    pub zip_file: Option<String>,
    pub sort_col: usize,
    pub sort_asc: bool,
    pub top_index: i32,
    pub selected: Vec<String>,
    pub back: Vec<String>,
    pub forward: Vec<String>,
    pub entries: Option<Vec<FileEntry>>,
    pub estimated_bytes: usize,
    pub last_use: u64,
    /// 検索結果タブなら検索の情報（path は検索したフォルダー）
    pub search: Option<SearchInfo>,
}

impl TabSession {
    pub fn new(path: String, sort_col: usize, sort_asc: bool) -> Self {
        Self {
            path,
            filter: String::new(),
            zip_file: None,
            sort_col: sort_col.min(3),
            sort_asc,
            top_index: 0,
            selected: Vec::new(),
            back: Vec::new(),
            forward: Vec::new(),
            entries: None,
            estimated_bytes: 0,
            last_use: tick_ms(),
            search: None,
        }
    }
    pub fn drop_data(&mut self) {
        self.entries = None;
        self.estimated_bytes = 0;
    }
}

struct WatcherHandle {
    dir_handle: Arc<Mutex<Option<isize>>>,
    stop: Arc<AtomicBool>,
}

impl WatcherHandle {
    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(g) = self.dir_handle.lock() {
            if let Some(h) = *g {
                unsafe {
                    let _ = CancelIoEx(HANDLE(h as *mut _), None);
                }
            }
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct FilePane {
    pub base_id: isize,
    pub main_hwnd: HWND,
    pub active_bar: HWND,
    pub btn_back: HWND,
    pub btn_fwd: HWND,
    pub btn_up: HWND,
    pub btn_refresh: HWND,
    pub txt_address: HWND,
    pub crumb: HWND,
    pub editing_address: bool,
    pub txt_filter: HWND,
    pub btn_search_opts: HWND,
    pub list: HWND,
    pub lbl_status: HWND,
    pub visible: bool,
    pub active: bool,
    pub show_hidden: bool,
    pub current_path: String,
    pub zip_file: Option<String>,
    pub sort_col: usize,
    pub sort_asc: bool,
    pub logical_col_widths: [i32; 4],
    pub applying_col_widths: bool,
    pub all_entries: Vec<FileEntry>,
    pub view: Vec<usize>,
    pub back_stack: Vec<String>,
    pub forward_stack: Vec<String>,
    pub cut_paths: HashSet<String>,
    pub overlays: HashMap<String, i32>,
    pub any_overlay: bool,
    pub overlay_token: u64,
    pub overlay_gen: Arc<AtomicU64>,
    pub drive_space_text: String,
    pub drive_space_version: u64,
    pub nav_version: u64,
    pub load_cancel: Option<Arc<AtomicBool>>,
    pub folder_size_cancel: Option<Arc<AtomicBool>>,
    pub folder_size_status: Option<String>,
    pub suppress_filter: bool,
    pub renaming_index: Option<usize>,
    pub reload_pending: bool,
    watcher: Option<WatcherHandle>,
    pub filter_dirty_since: Option<u64>,
    /// 入力が止まったら今のフォルダー以下を検索する（インクリメンタル検索）
    pub incr_search_since: Option<u64>,
    pub fs_dirty_since: Option<u64>,
    /// 検索結果を表示中なら Some
    pub search: Option<SearchInfo>,
    /// 中身の検索がオンのときは、入力中に名前で絞り込まない
    pub grep_mode: bool,
    /// all_entries が現在どの (sort_col, sort_asc) で整列済みか
    pub sorted_state: Option<(usize, bool)>,
    // LVN_GETDISPINFOW 用の再利用バッファ（描画時のヒープ確保をゼロにする）
    disp_text: String,
    disp_buf: Vec<u16>,
}

impl FilePane {
    pub fn create(parent: HWND, pane_index: usize, font: HFONT, dpi: u32, col_widths: Option<&[i32]>) -> Self {
        let base_id = 2000 + (pane_index as isize) * 100;
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let wstatic = to_wide("STATIC");
        let wbtn = to_wide("BUTTON");
        let wedit = to_wide("EDIT");
        let wlv = to_wide("SysListView32");

        let mk = |cls: &[u16], text: &str, ex: WINDOW_EX_STYLE, style: WINDOW_STYLE, off: isize| -> HWND {
            let wt = to_wide(text);
            let h = unsafe {
                CreateWindowExW(
                    ex,
                    PCWSTR(cls.as_ptr()),
                    PCWSTR(wt.as_ptr()),
                    WS_CHILD | WS_VISIBLE | style,
                    0, 0, 10, 10,
                    parent,
                    HMENU((base_id + off) as *mut _),
                    hinst,
                    None,
                )
                .unwrap_or_default()
            };
            set_font(h, font, false);
            h
        };

        let active_bar = mk(&wstatic, "", WINDOW_EX_STYLE(0), WINDOW_STYLE(SS_OWNERDRAW), OFF_ACTIVE_BAR);
        let btn_back = mk(&wbtn, "←", WINDOW_EX_STYLE(0), WINDOW_STYLE(BS_PUSHBUTTON as u32), OFF_BACK);
        let btn_fwd = mk(&wbtn, "→", WINDOW_EX_STYLE(0), WINDOW_STYLE(BS_PUSHBUTTON as u32), OFF_FWD);
        let btn_up = mk(&wbtn, "↑", WINDOW_EX_STYLE(0), WINDOW_STYLE(BS_PUSHBUTTON as u32), OFF_UP);
        let btn_refresh = mk(&wbtn, "↻", WINDOW_EX_STYLE(0), WINDOW_STYLE(BS_PUSHBUTTON as u32), OFF_REFRESH);
        let txt_address = mk(&wedit, "", WS_EX_CLIENTEDGE, WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32), OFF_ADDRESS);
        let crumb = crate::breadcrumb::create(parent, base_id + OFF_CRUMB);
        set_font(crumb, font, false);
        unsafe { let _ = ShowWindow(txt_address, SW_HIDE); }
        let txt_filter = mk(&wedit, "", WS_EX_CLIENTEDGE, WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32), OFF_FILTER);
        let btn_search_opts = mk(&wbtn, "▾", WINDOW_EX_STYLE(0), WINDOW_STYLE(BS_PUSHBUTTON as u32), OFF_SEARCH_OPTS);
        let list = mk(
            &wlv,
            "",
            WINDOW_EX_STYLE(0),
            WS_TABSTOP | WINDOW_STYLE(LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_EDITLABELS | LVS_SHAREIMAGELISTS),
            OFF_LIST,
        );
        let lbl_status = mk(&wstatic, "", WINDOW_EX_STYLE(0), WINDOW_STYLE(SS_CENTERIMAGE | SS_ENDELLIPSIS), OFF_STATUS);

        enable_explorer_theme(list);
        unsafe {
            let ex = LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT;
            SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, WPARAM(ex as usize), LPARAM(ex as isize));
            SendMessageW(list, LVM_SETIMAGELIST, WPARAM(LVSIL_SMALL as usize), LPARAM(icon_cache::himl().0));
        }

        let mut logical = DEFAULT_COL_WIDTHS;
        if let Some(w) = col_widths {
            if w.len() == 4 {
                logical.copy_from_slice(w);
            }
        }

        let mut pane = Self {
            base_id,
            main_hwnd: parent,
            active_bar,
            btn_back,
            btn_fwd,
            btn_up,
            btn_refresh,
            txt_address,
            crumb,
            editing_address: false,
            txt_filter,
            btn_search_opts,
            list,
            lbl_status,
            visible: true,
            active: false,
            show_hidden: false,
            current_path: String::new(),
            zip_file: None,
            sort_col: COL_NAME,
            sort_asc: true,
            logical_col_widths: logical,
            applying_col_widths: false,
            all_entries: Vec::new(),
            view: Vec::new(),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            cut_paths: HashSet::new(),
            overlays: HashMap::new(),
            any_overlay: false,
            overlay_token: 0,
            overlay_gen: Arc::new(AtomicU64::new(0)),
            drive_space_text: String::new(),
            drive_space_version: 0,
            nav_version: 0,
            load_cancel: None,
            folder_size_cancel: None,
            folder_size_status: None,
            suppress_filter: false,
            renaming_index: None,
            reload_pending: false,
            watcher: None,
            filter_dirty_since: None,
            incr_search_since: None,
            fs_dirty_since: None,
            search: None,
            grep_mode: false,
            sorted_state: None,
            disp_text: String::with_capacity(128),
            disp_buf: Vec::with_capacity(128),
        };
        pane.init_columns(dpi);
        pane.update_buttons();
        pane
    }

    fn init_columns(&mut self, dpi: u32) {
        self.applying_col_widths = true;
        for (i, &title) in COL_TITLES.iter().enumerate() {
            let mut wt = to_wide(title);
            let fmt = if i == COL_SIZE { LVCFMT_RIGHT } else { LVCFMT_LEFT };
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                fmt,
                cx: scale_dpi(self.logical_col_widths[i], dpi),
                pszText: windows::core::PWSTR(wt.as_mut_ptr()),
                ..Default::default()
            };
            unsafe {
                SendMessageW(self.list, LVM_INSERTCOLUMNW, WPARAM(i), LPARAM(&col as *const _ as isize));
            }
        }
        self.applying_col_widths = false;
        self.update_sort_header();
    }

    pub fn set_image_list(&self) {
        unsafe {
            SendMessageW(self.list, LVM_SETIMAGELIST, WPARAM(LVSIL_SMALL as usize), LPARAM(icon_cache::himl().0));
        }
    }

    pub fn set_font_all(&self, font: HFONT) {
        for h in [
            self.btn_back, self.btn_fwd, self.btn_up, self.btn_refresh,
            self.txt_address, self.crumb, self.txt_filter, self.btn_search_opts, self.list, self.lbl_status,
        ] {
            set_font(h, font, true);
        }
    }

    pub fn update_shortcut_hints(&self, settings: &Settings) {
        let key = shortcuts::label_id(settings, "Filter");
        let cue = if self.grep_mode {
            format!("中身を検索: Enter ({})", key)
        } else {
            format!("絞り込み・Enter で検索 ({})", key)
        };
        let w = to_wide(&cue);
        unsafe {
            SendMessageW(self.txt_filter, EM_SETCUEBANNER, WPARAM(0), LPARAM(w.as_ptr() as isize));
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        let cmd = if visible { SW_SHOW } else { SW_HIDE };
        for h in [
            self.active_bar, self.btn_back, self.btn_fwd, self.btn_up, self.btn_refresh,
            self.txt_filter, self.btn_search_opts, self.list, self.lbl_status,
        ] {
            unsafe { let _ = ShowWindow(h, cmd); }
        }
        unsafe {
            let (show_edit, show_crumb) = if !visible { (false, false) } else { (self.editing_address, !self.editing_address) };
            let _ = ShowWindow(self.txt_address, if show_edit { SW_SHOW } else { SW_HIDE });
            let _ = ShowWindow(self.crumb, if show_crumb { SW_SHOW } else { SW_HIDE });
        }
        if !visible {
            self.stop_watcher();
        }
    }

    pub fn layout(&self, rc: RECT, dpi: u32, zoom: i32) {
        if !self.visible {
            return;
        }
        let fh = font_pixel_height(dpi, zoom);
        let bar_h = scale_dpi(3, dpi).max(2);
        let nav_h = (fh + scale_dpi(10, dpi)).max(scale_dpi(26, dpi));
        let status_h = (fh + scale_dpi(8, dpi)).max(scale_dpi(22, dpi));
        let btn_w = (fh + scale_dpi(14, dpi)).max(scale_dpi(28, dpi));
        let filter_w = scale_dpi(160, dpi).min(((rc.right - rc.left) / 3).max(60));
        let gap = scale_dpi(2, dpi);

        let w = (rc.right - rc.left).max(1);
        let mut y = rc.top;

        unsafe {
            let mut hdwp = BeginDeferWindowPos(11).unwrap_or_default();
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            let mut place = |hwnd: HWND, px: i32, py: i32, pw: i32, ph: i32| {
                if !hdwp.is_invalid() {
                    if let Ok(next) = DeferWindowPos(hdwp, hwnd, None, px, py, pw, ph, flags) {
                        hdwp = next;
                        return;
                    }
                    hdwp = HDWP::default();
                }
                let _ = MoveWindow(hwnd, px, py, pw, ph, true);
            };

            place(self.active_bar, rc.left, y, w, bar_h);
            y += bar_h + gap;

            let mut x = rc.left;
            for btn in [self.btn_back, self.btn_fwd, self.btn_up, self.btn_refresh] {
                place(btn, x, y, btn_w, nav_h);
                x += btn_w + gap;
            }
            let opt_w = (fh + scale_dpi(6, dpi)).max(scale_dpi(20, dpi));
            let addr_w = (rc.right - x - filter_w - opt_w - gap).max(40);
            place(self.txt_address, x, y, addr_w, nav_h);
            place(self.crumb, x, y, addr_w, nav_h);
            place(self.txt_filter, x + addr_w + gap, y, filter_w, nav_h);
            place(self.btn_search_opts, x + addr_w + gap + filter_w, y, opt_w, nav_h);
            y += nav_h + gap;

            let list_h = (rc.bottom - y - status_h).max(10);
            place(self.list, rc.left, y, w, list_h);
            place(self.lbl_status, rc.left + scale_dpi(4, dpi), y + list_h, (w - scale_dpi(8, dpi)).max(1), status_h);

            if !hdwp.is_invalid() {
                let _ = EndDeferWindowPos(hdwp);
            }
        }
    }

    /// アドレス欄（文字）とパンくずの両方に場所を設定する。
    pub fn set_address(&self, path: &str) {
        if !self.editing_address {
            set_window_text(self.txt_address, computer::display_path(path));
        }
        crate::breadcrumb::set_path(self.crumb, path);
    }

    /// パンくずを隠して文字入力のアドレス欄に切り替える。
    pub fn begin_address_edit(&mut self) {
        if !self.editing_address {
            self.editing_address = true;
            set_window_text(self.txt_address, computer::display_path(&self.current_path));
        }
        unsafe {
            let _ = ShowWindow(self.txt_address, SW_SHOW);
            let _ = ShowWindow(self.crumb, SW_HIDE);
            let _ = SetFocus(self.txt_address);
            SendMessageW(self.txt_address, EM_SETSEL, WPARAM(0), LPARAM(-1));
        }
    }

    /// 文字入力をやめてパンくずに戻す。
    pub fn end_address_edit(&mut self) {
        if !self.editing_address {
            return;
        }
        self.editing_address = false;
        set_window_text(self.txt_address, computer::display_path(&self.current_path));
        crate::breadcrumb::set_path(self.crumb, &self.current_path);
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.crumb, SW_SHOW);
                let _ = ShowWindow(self.txt_address, SW_HIDE);
            }
        }
    }

    pub fn set_active(&mut self, active: bool) {
        if self.active != active {
            self.active = active;
            unsafe { let _ = InvalidateRect(self.active_bar, None, true); }
        }
    }

    pub fn apply_column_widths(&mut self, widths: Option<&[i32]>) {
        if let Some(w) = widths {
            if w.len() == 4 && w.iter().all(|&x| (0..=5000).contains(&x)) {
                self.logical_col_widths.copy_from_slice(w);
            }
        }
        let dpi = window_dpi(self.list);
        self.applying_col_widths = true;
        for i in 0..4 {
            let target = scale_dpi(self.logical_col_widths[i], dpi);
            let cur = unsafe { SendMessageW(self.list, LVM_GETCOLUMNWIDTH, WPARAM(i), LPARAM(0)).0 as i32 };
            if cur != target {
                unsafe { SendMessageW(self.list, LVM_SETCOLUMNWIDTH, WPARAM(i), LPARAM(target as isize)); }
            }
        }
        self.applying_col_widths = false;
    }

    pub fn read_logical_column_widths(&mut self) -> [i32; 4] {
        let dpi = window_dpi(self.list);
        for i in 0..4 {
            let w = unsafe { SendMessageW(self.list, LVM_GETCOLUMNWIDTH, WPARAM(i), LPARAM(0)).0 as i32 };
            self.logical_col_widths[i] = unscale_dpi(w, dpi).clamp(0, 5000);
        }
        self.logical_col_widths
    }

    pub fn update_sort_header(&self) {
        unsafe {
            let hdr = HWND(SendMessageW(self.list, LVM_GETHEADER, WPARAM(0), LPARAM(0)).0 as *mut _);
            if hdr.is_invalid() { return; }
            let n = SendMessageW(hdr, HDM_GETITEMCOUNT, WPARAM(0), LPARAM(0)).0.max(0) as usize;
            for i in 0..n {
                let mut hdi = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
                SendMessageW(hdr, HDM_GETITEMW, WPARAM(i), LPARAM(&mut hdi as *mut _ as isize));
                hdi.fmt.0 &= !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
                if i == self.sort_col {
                    hdi.fmt.0 |= if self.sort_asc { HDF_SORTUP.0 } else { HDF_SORTDOWN.0 };
                }
                SendMessageW(hdr, HDM_SETITEMW, WPARAM(i), LPARAM(&hdi as *const _ as isize));
            }
        }
    }

    pub fn update_buttons(&self) {
        unsafe {
            let _ = EnableWindow(self.btn_back, !self.back_stack.is_empty());
            let _ = EnableWindow(self.btn_fwd, !self.forward_stack.is_empty());
            let can_up = !self.current_path.is_empty() && !computer::is_computer_path(Some(&self.current_path));
            let _ = EnableWindow(self.btn_up, can_up);
        }
    }

    pub fn writable_folder(&self) -> Option<&str> {
        if self.current_path.is_empty()
            || self.zip_file.is_some()
            || self.search.is_some()
            || computer::is_computer_path(Some(&self.current_path))
        {
            None
        } else {
            Some(&self.current_path)
        }
    }

    pub fn in_zip(&self) -> bool {
        self.zip_file.is_some()
    }

    pub fn focus_list(&self) {
        unsafe { let _ = SetFocus(self.list); }
        if self.view.is_empty() {
            return;
        }
        if self.selected_indices().is_empty() {
            self.set_item_state(0, LVIS_SELECTED.0 | LVIS_FOCUSED.0, LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        }
    }

    pub fn set_item_state(&self, idx: i32, state: u32, mask: u32) {
        let lvi = LVITEMW {
            state: LIST_VIEW_ITEM_STATE_FLAGS(state),
            stateMask: LIST_VIEW_ITEM_STATE_FLAGS(mask),
            ..Default::default()
        };
        unsafe {
            SendMessageW(self.list, LVM_SETITEMSTATE, WPARAM(idx as usize), LPARAM(&lvi as *const _ as isize));
        }
    }

    pub fn selected_indices(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut idx = -1i32;
        loop {
            idx = unsafe { SendMessageW(self.list, LVM_GETNEXTITEM, WPARAM(idx as usize), LPARAM(LVNI_SELECTED as isize)).0 as i32 };
            if idx < 0 { break; }
            if (idx as usize) < self.view.len() {
                out.push(idx as usize);
            }
        }
        out
    }

    pub fn focused_index(&self) -> Option<usize> {
        let idx = unsafe { SendMessageW(self.list, LVM_GETNEXTITEM, WPARAM(usize::MAX), LPARAM(LVNI_FOCUSED as isize)).0 as i32 };
        if idx >= 0 && (idx as usize) < self.view.len() {
            Some(idx as usize)
        } else {
            None
        }
    }

    pub fn selected_entries(&self) -> Vec<&FileEntry> {
        self.selected_indices()
            .into_iter()
            .filter_map(|vi| self.view.get(vi).and_then(|&ei| self.all_entries.get(ei)))
            .collect()
    }

    pub fn top_index(&self) -> i32 {
        unsafe { SendMessageW(self.list, LVM_GETTOPINDEX, WPARAM(0), LPARAM(0)).0 as i32 }
    }

    /// 選択を覚えておくときの鍵。検索結果は別フォルダーに同じ名前があるのでフルパスにする。
    pub fn key_of(&self, e: &FileEntry) -> String {
        if self.search.is_some() { e.full_path() } else { e.selection_key().to_string() }
    }

    pub fn selected_keys(&self) -> Vec<String> {
        self.selected_entries().into_iter().map(|e| self.key_of(e)).collect()
    }

    /// 「場所」列を出し入れする。
    pub fn set_location_column(&mut self, on: bool) {
        let hdr = unsafe { HWND(SendMessageW(self.list, LVM_GETHEADER, WPARAM(0), LPARAM(0)).0 as *mut _) };
        let count = unsafe { SendMessageW(hdr, HDM_GETITEMCOUNT, WPARAM(0), LPARAM(0)).0 as usize };
        let has = count > COL_LOCATION;
        if on == has {
            return;
        }
        self.applying_col_widths = true;
        unsafe {
            if on {
                let mut wt = to_wide("場所");
                let col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                    fmt: LVCFMT_LEFT,
                    cx: scale_dpi(LOCATION_COL_WIDTH, window_dpi(self.list)),
                    pszText: windows::core::PWSTR(wt.as_mut_ptr()),
                    ..Default::default()
                };
                SendMessageW(self.list, LVM_INSERTCOLUMNW, WPARAM(COL_LOCATION), LPARAM(&col as *const _ as isize));
                let order: [i32; 5] = [0, COL_LOCATION as i32, 1, 2, 3];
                SendMessageW(self.list, LVM_SETCOLUMNORDERARRAY, WPARAM(order.len()), LPARAM(order.as_ptr() as isize));
            } else {
                SendMessageW(self.list, LVM_DELETECOLUMN, WPARAM(COL_LOCATION), LPARAM(0));
                if self.sort_col == COL_LOCATION {
                    self.sort_col = COL_NAME;
                    self.sort_asc = true;
                }
            }
        }
        self.applying_col_widths = false;
        self.update_sort_header();
    }

    /// 検索結果の表示を始める（中身は空にして、見つかった分を append_search_results で足す）。
    pub fn begin_search(&mut self, info: SearchInfo, push_history: bool) {
        self.stop_watcher();
        if let Some(c) = self.load_cancel.take() { c.store(true, Ordering::Relaxed); }
        if let Some(c) = self.folder_size_cancel.take() { c.store(true, Ordering::Relaxed); }
        self.nav_version = self.nav_version.wrapping_add(1);
        if push_history && self.search.is_none() && !self.current_path.is_empty() && !path_eq(&self.current_path, &info.root) {
            self.back_stack.push(self.current_path.clone());
            self.forward_stack.clear();
        }
        self.folder_size_status = None;
        self.overlay_token = self.overlay_token.wrapping_add(1);
        self.overlay_gen.store(self.overlay_token, Ordering::Relaxed);
        self.overlays.clear();
        self.any_overlay = false;
        self.current_path = info.root.clone();
        self.zip_file = None;
        self.all_entries.clear();
        self.sorted_state = None;
        self.search = Some(info);
        self.set_location_column(true);
        self.suppress_filter = true;
        set_window_text(self.txt_filter, "");
        self.suppress_filter = false;
        let root = self.current_path.clone();
        self.set_address(&root);
        self.rebuild_view(None, 0, true);
        self.update_buttons();
    }

    /// 見つかった分を足す（選択とスクロール位置はそのまま、検索中は全件再ソートせず末尾に追記）。
    pub fn append_search_results(&mut self, mut found: Vec<FileEntry>, scanned: u64) {
        if let Some(s) = &mut self.search {
            s.scanned_dirs = scanned;
        }
        if found.is_empty() {
            self.update_status();
            return;
        }
        let start = self.all_entries.len();
        self.all_entries.append(&mut found);
        self.sorted_state = None;
        let filter_raw = if self.grep_mode && self.search.is_none() { String::new() } else { get_window_text(self.txt_filter) };
        let compiled = dir_reader::CompiledFilter::new(&filter_raw);
        if compiled.is_empty() {
            self.view.extend(start..self.all_entries.len());
        } else {
            for i in start..self.all_entries.len() {
                if compiled.matches(&self.all_entries[i].name) {
                    self.view.push(i);
                }
            }
        }
        unsafe {
            SendMessageW(
                self.list,
                LVM_SETITEMCOUNT,
                WPARAM(self.view.len()),
                LPARAM((LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize),
            );
        }
        self.update_status();
    }

    /// 検索結果の表示をやめる（普通のフォルダー表示に戻るとき）。
    pub fn end_search(&mut self) {
        if self.search.take().is_some() {
            self.set_location_column(false);
        }
    }

    pub fn capture_session(&self) -> TabSession {
        let selected: Vec<String> = self.selected_keys();
        let est: usize = self.all_entries.iter().map(|e| 96 + e.name.len() * 2).sum();
        TabSession {
            path: self.current_path.clone(),
            filter: get_window_text(self.txt_filter),
            zip_file: self.zip_file.clone(),
            sort_col: self.sort_col,
            sort_asc: self.sort_asc,
            top_index: self.top_index(),
            selected,
            back: self.back_stack.clone(),
            forward: self.forward_stack.clone(),
            entries: Some(self.all_entries.clone()),
            estimated_bytes: est,
            last_use: tick_ms(),
            search: self.search.clone(),
        }
    }

    pub fn apply_session_immediate(&mut self, s: &TabSession) {
        self.stop_watcher();
        // 前のタブの読み込み・検索結果が後から届いても捨てる
        self.nav_version = self.nav_version.wrapping_add(1);
        self.overlay_token = self.overlay_token.wrapping_add(1);
        self.overlay_gen.store(self.overlay_token, Ordering::Relaxed);
        self.search = s.search.clone();
        self.set_location_column(self.search.is_some());
        if let Some(c) = self.load_cancel.take() { c.store(true, Ordering::Relaxed); }
        if let Some(c) = self.folder_size_cancel.take() { c.store(true, Ordering::Relaxed); }
        self.folder_size_status = None;
        self.back_stack = s.back.clone();
        self.forward_stack = s.forward.clone();
        self.sort_col = s.sort_col;
        self.sort_asc = s.sort_asc;
        self.suppress_filter = true;
        set_window_text(self.txt_filter, &s.filter);
        self.suppress_filter = false;
        self.set_address(&s.path);
        self.current_path = s.path.clone();
        self.zip_file = s.zip_file.clone();
        self.all_entries = s.entries.clone().unwrap_or_default();
        self.sorted_state = None;
        self.rebuild_view(Some(&s.selected), s.top_index, false);
        self.update_sort_header();
        self.update_buttons();
    }

    /// 並べ替えと絞り込みを適用して仮想リストを更新する。
    pub fn rebuild_view(&mut self, select_keys: Option<&[String]>, top_index: i32, scroll_to_top: bool) {
        let col = self.sort_col;
        let asc = self.sort_asc;
        if self.sorted_state != Some((col, asc)) {
            if col == COL_LOCATION {
                self.all_entries.sort_by(|a, b| {
                    let o = crate::winutil::cmp_logical(&a.parent_path, &b.parent_path)
                        .then_with(|| compare_entries(a, b, COL_NAME, true));
                    if asc { o } else { o.reverse() }
                });
            } else if col == COL_TYPE {
                // Schwartzian Transform: type_name のロック＋文字列生成を O(N log N) → O(N) に削減
                let mut keyed: Vec<(String, FileEntry)> = self
                    .all_entries
                    .drain(..)
                    .map(|e| {
                        let t = icon_cache::type_name(&e);
                        (t, e)
                    })
                    .collect();
                keyed.sort_by(|(ta, a), (tb, b)| {
                    if a.can_navigate() != b.can_navigate() {
                        return if a.can_navigate() { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
                    }
                    let o = crate::winutil::cmp_logical(ta, tb)
                        .then_with(|| crate::winutil::cmp_logical(&a.name, &b.name));
                    if asc { o } else { o.reverse() }
                });
                self.all_entries = keyed.into_iter().map(|(_, e)| e).collect();
            } else {
                self.all_entries.sort_by(|a, b| compare_entries(a, b, col, asc));
            }
            self.sorted_state = Some((col, asc));
        }

        self.view.clear();
        // 中身の検索モードでは、普通のフォルダーを入力中の文字で絞り込まない
        let filter_raw = if self.grep_mode && self.search.is_none() { String::new() } else { get_window_text(self.txt_filter) };
        let compiled = dir_reader::CompiledFilter::new(&filter_raw);
        if compiled.is_empty() {
            self.view.extend(0..self.all_entries.len());
        } else {
            for (i, e) in self.all_entries.iter().enumerate() {
                if compiled.matches(&e.name) {
                    self.view.push(i);
                }
            }
        }

        unsafe {
            SendMessageW(self.list, LVM_SETITEMCOUNT, WPARAM(self.view.len()), LPARAM(LVSICF_NOINVALIDATEALL as isize));
            // 選択をクリア
            self.set_item_state(-1, 0, LVIS_SELECTED.0 | LVIS_FOCUSED.0);
        }

        let mut first_sel: Option<usize> = None;
        if let Some(keys) = select_keys {
            if !keys.is_empty() {
                let key_set: HashSet<String> = keys.iter().map(|k| k.to_lowercase()).collect();
                for (vi, &ei) in self.view.iter().enumerate() {
                    if key_set.contains(&self.key_of(&self.all_entries[ei]).to_lowercase()) {
                        let mask = if first_sel.is_none() { LVIS_SELECTED.0 | LVIS_FOCUSED.0 } else { LVIS_SELECTED.0 };
                        self.set_item_state(vi as i32, mask, mask);
                        if first_sel.is_none() {
                            first_sel = Some(vi);
                        }
                    }
                }
            }
        }
        if first_sel.is_none() && !self.view.is_empty() && scroll_to_top {
            self.set_item_state(0, LVIS_SELECTED.0 | LVIS_FOCUSED.0, LVIS_SELECTED.0 | LVIS_FOCUSED.0);
            first_sel = Some(0);
        }

        if let Some(idx) = first_sel {
            unsafe { SendMessageW(self.list, LVM_ENSUREVISIBLE, WPARAM(idx), LPARAM(0)); }
        } else if top_index > 0 && (top_index as usize) < self.view.len() {
            unsafe { SendMessageW(self.list, LVM_ENSUREVISIBLE, WPARAM(top_index as usize), LPARAM(0)); }
        } else if scroll_to_top && !self.view.is_empty() {
            unsafe { SendMessageW(self.list, LVM_ENSUREVISIBLE, WPARAM(0), LPARAM(0)); }
        }

        unsafe { let _ = InvalidateRect(self.list, None, false); }
        self.update_status();
    }

    pub fn update_status(&self) {
        let total = self.view.len();
        let sel = self.selected_entries();
        let mut text = if let Some(fs) = &self.folder_size_status {
            fs.clone()
        } else if let Some(s) = self.search.as_ref().filter(|_| sel.is_empty()) {
            s.status_text(total)
        } else if sel.is_empty() {
            format!("{} 個の項目", with_commas(total as u64))
        } else {
            let files: Vec<&&FileEntry> = sel.iter().filter(|e| !e.is_dir).collect();
            let sum: u64 = files.iter().map(|e| e.size).sum();
            if !files.is_empty() {
                format!("{} 個の項目 | {} 個を選択 ({})", with_commas(total as u64), with_commas(sel.len() as u64), format_size(sum))
            } else {
                format!("{} 個の項目 | {} 個を選択", with_commas(total as u64), with_commas(sel.len() as u64))
            }
        };
        if !self.drive_space_text.is_empty() {
            text.push_str("    |    ");
            text.push_str(&self.drive_space_text);
        }
        set_window_text(self.lbl_status, &text);
    }

    /// 仮想リスト描画（LVN_GETDISPINFOW）の応答。
    pub fn on_get_disp_info(&mut self, disp: &mut NMLVDISPINFOW) {
        let vi = disp.item.iItem as usize;
        let Some(&ei) = self.view.get(vi) else { return };
        let Some(entry) = self.all_entries.get(ei) else { return };

        if (disp.item.mask.0 & LVIF_TEXT.0) != 0 {
            let sub = disp.item.iSubItem as usize;
            if sub == COL_NAME {
                to_wide_into(&entry.name, &mut self.disp_buf);
            } else {
                self.disp_text.clear();
                match sub {
                    COL_MODIFIED => write_filetime_local(&mut self.disp_text, entry.modified_ft),
                    COL_TYPE => icon_cache::write_type_name(entry, &mut self.disp_text),
                    COL_SIZE => {
                        if entry.is_dir {
                            if let Some(sz) = entry.computed_folder_size() {
                                write_column_size(&mut self.disp_text, sz);
                            }
                        } else if !entry.is_computer() {
                            write_column_size(&mut self.disp_text, entry.size);
                        }
                    }
                    COL_LOCATION => {
                        if let Some(s) = &self.search {
                            self.disp_text.push_str(&relative_location(&s.root, &entry.parent_path));
                        }
                    }
                    _ => {}
                }
                to_wide_into(&self.disp_text, &mut self.disp_buf);
            }
            let max = (disp.item.cchTextMax as usize).saturating_sub(1);
            let copy_len = (self.disp_buf.len().saturating_sub(1)).min(max);
            if !disp.item.pszText.0.is_null() && max > 0 {
                unsafe {
                    std::ptr::copy_nonoverlapping(self.disp_buf.as_ptr(), disp.item.pszText.0, copy_len);
                    *disp.item.pszText.0.add(copy_len) = 0;
                }
            }
        }
        if (disp.item.mask.0 & LVIF_IMAGE.0) != 0 && disp.item.iSubItem == 0 {
            let mut img = icon_cache::for_entry(entry);
            if !self.overlays.is_empty() && img >= 0 {
                if let Some(&ov) = self.overlays.get(&entry.name.to_lowercase()) {
                    if ov > 0 {
                        img = icon_cache::with_overlay(img, ov);
                    }
                }
            }
            disp.item.iImage = img;
        }
        if (disp.item.mask.0 & LVIF_STATE.0) != 0 && disp.item.iSubItem == 0 {
            let is_cut = !self.cut_paths.is_empty()
                && !self.in_zip()
                && entry.location_path.is_none()
                && self.cut_paths.contains(&trim_end_sep(&entry.full_path()).to_lowercase());
            disp.item.state = if is_cut { LVIS_CUT } else { LIST_VIEW_ITEM_STATE_FLAGS(0) };
            disp.item.stateMask = LVIS_CUT;
        }
    }

    /// インクリメンタル検索（LVN_ODFINDITEMW）。
    pub fn on_find_item(&self, find: &NMLVFINDITEMW) -> isize {
        if self.view.is_empty() || find.lvfi.psz.is_null() {
            return -1;
        }
        let prefix = unsafe {
            let mut len = 0usize;
            while *find.lvfi.psz.0.add(len) != 0 { len += 1; }
            String::from_utf16_lossy(std::slice::from_raw_parts(find.lvfi.psz.0, len)).to_lowercase()
        };
        if prefix.is_empty() {
            return -1;
        }
        let n = self.view.len();
        let start = (find.iStart.max(0) as usize) % n;
        let ascii_prefix = prefix.is_ascii();
        let pb = prefix.as_bytes();
        for step in 0..n {
            let idx = (start + step) % n;
            let name = &self.all_entries[self.view[idx]].name;
            let matched = if ascii_prefix {
                name.len() >= pb.len()
                    && name.as_bytes()[..pb.len()].eq_ignore_ascii_case(pb)
            } else {
                name.to_lowercase().starts_with(&prefix)
            };
            if matched {
                return idx as isize;
            }
        }
        -1
    }

    /// 切り取り中のパスを反映する（読み取りは `file_ops::read_cut_paths` で別スレッドから）。
    pub fn set_cut_paths(&mut self, next: HashSet<String>) {
        if next != self.cut_paths {
            self.cut_paths = next;
            unsafe { let _ = InvalidateRect(self.list, None, false); }
        }
    }

    pub fn start_watcher(&mut self, path: &str, tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>, on_change: impl Fn() + Send + 'static) {
        self.stop_watcher();
        if path.is_empty() || self.in_zip() || computer::is_computer_path(Some(path)) {
            return;
        }
        let wpath = to_wide(path);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);
        let dir_handle = Arc::new(Mutex::new(None));
        let dir_handle_clone = Arc::clone(&dir_handle);
        let _ = tx;

        std::thread::spawn(move || {
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(wpath.as_ptr()),
                    FILE_LIST_DIRECTORY.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    None,
                )
            };
            let Ok(handle) = handle else { return };
            let h_raw = handle.0 as isize;
            if let Ok(mut g) = dir_handle_clone.lock() {
                if stop_clone.load(Ordering::SeqCst) {
                    unsafe { let _ = windows::Win32::Foundation::CloseHandle(handle); }
                    return;
                }
                *g = Some(h_raw);
            }
            let mut buf = vec![0u8; 32 * 1024];
            let mut returned = 0u32;
            let filter = FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_SIZE
                | FILE_NOTIFY_CHANGE_LAST_WRITE
                | FILE_NOTIFY_CHANGE_ATTRIBUTES;
            while !stop_clone.load(Ordering::Relaxed) {
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        HANDLE(h_raw as *mut _),
                        buf.as_mut_ptr() as *mut _,
                        buf.len() as u32,
                        false,
                        filter,
                        Some(&mut returned),
                        None,
                        None,
                    )
                };
                if stop_clone.load(Ordering::Relaxed) || ok.is_err() {
                    break;
                }
                on_change();
            }
            if let Ok(mut g) = dir_handle_clone.lock() {
                if let Some(h) = g.take() {
                    unsafe { let _ = windows::Win32::Foundation::CloseHandle(HANDLE(h as *mut _)); }
                }
            }
        });

        self.watcher = Some(WatcherHandle { dir_handle, stop });
    }

    pub fn stop_watcher(&mut self) {
        if let Some(w) = self.watcher.take() {
            w.stop();
        }
    }

    /// オーバーレイ（Git/SVN 状態マーク）を画面に見えている行だけ問い合わせる。
    pub fn refresh_overlays(
        &mut self,
        enabled: bool,
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_done: impl FnOnce(u64, Vec<(String, i32)>) + Send + 'static,
    ) {
        if !enabled || self.in_zip() || self.current_path.is_empty() || computer::is_computer_path(Some(&self.current_path)) {
            return;
        }
        let top = self.top_index().max(0) as usize;
        let per_page = unsafe { SendMessageW(self.list, LVM_GETCOUNTPERPAGE, WPARAM(0), LPARAM(0)).0.max(20) as usize };
        let end = (top + per_page + 4).min(self.view.len());
        let mut names = Vec::new();
        for vi in top..end {
            let e = &self.all_entries[self.view[vi]];
            if e.location_path.is_none() {
                names.push(e.name.clone());
            }
        }
        if names.is_empty() {
            return;
        }
        self.overlay_token = self.overlay_token.wrapping_add(1);
        let token = self.overlay_token;
        self.overlay_gen.store(token, Ordering::Relaxed);
        let gen_ref = Arc::clone(&self.overlay_gen);
        let folder = self.current_path.clone();
        let main_hwnd = self.main_hwnd.0 as isize;
        let tx2 = tx.clone();
        overlay_service::query(OverlayRequest {
            folder,
            names,
            is_wanted: Box::new(move || gen_ref.load(Ordering::Relaxed) == token),
            done: Box::new(move |res| {
                if let Some(list) = res {
                    post_ui_callback(main_hwnd, &tx2, move || on_done(token, list));
                }
            }),
        });
    }

    pub fn apply_overlays(&mut self, token: u64, list: Vec<(String, i32)>) {
        if token != self.overlay_token {
            return;
        }
        let mut changed = false;
        for (name, icon) in list {
            let key = name.to_lowercase();
            if icon > 0 {
                self.any_overlay = true;
            }
            let prev = self.overlays.insert(key, icon);
            if prev != Some(icon) {
                changed = true;
            }
        }
        if changed {
            unsafe { let _ = InvalidateRect(self.list, None, false); }
        }
    }

    /// インライン名前変更（F2）を開始する。
    pub fn begin_rename(&mut self) {
        if self.in_zip() || computer::is_computer_path(Some(&self.current_path)) {
            return;
        }
        let sel = self.selected_indices();
        if sel.len() != 1 {
            return;
        }
        let vi = sel[0];
        let entry = &self.all_entries[self.view[vi]];
        if entry.location_path.is_some() {
            return;
        }
        self.renaming_index = Some(vi);
        unsafe {
            let _ = SetFocus(self.list);
            SendMessageW(self.list, LVM_EDITLABELW, WPARAM(vi), LPARAM(0));
            // 拡張子の手前まで選択する
            let edit = HWND(SendMessageW(self.list, LVM_GETEDITCONTROL, WPARAM(0), LPARAM(0)).0 as *mut _);
            if !edit.is_invalid() && !entry.is_dir {
                if let Some(dot) = entry.name.rfind('.') {
                    if dot > 0 {
                        let utf16_len = entry.name[..dot].encode_utf16().count();
                        SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(utf16_len as isize));
                    }
                }
            }
        }
    }

    pub fn hit_test_screen(&self, screen_pt: POINT) -> Option<usize> {
        let mut pt = screen_pt;
        unsafe {
            let _ = ScreenToClient(self.list, &mut pt);
            let mut ht = LVHITTESTINFO { pt, ..Default::default() };
            let idx = SendMessageW(self.list, LVM_HITTEST, WPARAM(0), LPARAM(&mut ht as *mut _ as isize)).0 as i32;
            if idx >= 0 && (idx as usize) < self.view.len() {
                Some(idx as usize)
            } else {
                None
            }
        }
    }

    pub fn normalize_input_path(raw: &str) -> String {
        let s = expand_env_vars(raw.trim().trim_matches('"').trim());
        if s.eq_ignore_ascii_case("PC") || computer::is_computer_path(Some(&s)) {
            return COMPUTER_PATH.to_string();
        }
        if s.len() == 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
            return format!("{}\\", s);
        }
        s
    }

    pub fn refresh_drive_space(
        &mut self,
        force: bool,
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_done: impl FnOnce(u64, String) + Send + 'static,
    ) {
        self.drive_space_version = self.drive_space_version.wrapping_add(1);
        let ver = self.drive_space_version;
        let path = self.current_path.clone();
        if path.is_empty() || self.in_zip() || computer::is_computer_path(Some(&path)) {
            self.drive_space_text.clear();
            self.update_status();
            return;
        }
        if force {
            drive_space::invalidate(&path);
        }
        let main_hwnd = self.main_hwnd.0 as isize;
        let tx2 = tx.clone();
        std::thread::spawn(move || {
            let desc = drive_space::get_cached_or_read(&path)
                .map(|(f, t)| drive_space::describe(f, t))
                .unwrap_or_default();
            post_ui_callback(main_hwnd, &tx2, move || on_done(ver, desc));
        });
    }

    /// フォルダーのサイズを別スレッドで再帰計算する（リパースポイント除外）。
    pub fn calculate_folder_sizes(
        &mut self,
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_done: impl FnOnce(Vec<(String, u64)>, u64) + Send + 'static,
    ) {
        if self.in_zip() || computer::is_computer_path(Some(&self.current_path)) {
            return;
        }
        if let Some(c) = self.folder_size_cancel.take() {
            c.store(true, Ordering::Relaxed);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.folder_size_cancel = Some(Arc::clone(&cancel));

        let targets: Vec<(String, String)> = {
            let sel: Vec<(String, String)> = self
                .selected_entries()
                .into_iter()
                .filter(|e| e.is_dir && e.location_path.is_none())
                .map(|e| (e.name.clone(), e.full_path()))
                .collect();
            if sel.is_empty() {
                vec![(String::new(), self.current_path.clone())]
            } else {
                sel
            }
        };
        self.folder_size_status = Some("フォルダーのサイズを計算中...".into());
        self.update_status();

        let main_hwnd = self.main_hwnd.0 as isize;
        let tx2 = tx.clone();
        std::thread::spawn(move || {
            let mut results = Vec::new();
            let mut grand_total = 0u64;
            for (name, path) in targets {
                if cancel.load(Ordering::Relaxed) { return; }
                let sz = folder_size_recursive(&path, &cancel);
                if cancel.load(Ordering::Relaxed) { return; }
                grand_total = grand_total.saturating_add(sz);
                if !name.is_empty() {
                    results.push((name, sz));
                }
            }
            post_ui_callback(main_hwnd, &tx2, move || on_done(results, grand_total));
        });
    }

    pub fn home_dir() -> String {
        user_profile_dir().to_string()
    }
}

fn folder_size_recursive(root: &str, cancel: &AtomicBool) -> u64 {
    use std::sync::atomic::AtomicUsize;
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
    };
    use crate::entry::FILE_ATTRIBUTE_DIRECTORY;
    use crate::winutil::{combine_path, combine_path_into};

    struct Guard(HANDLE);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { let _ = FindClose(self.0); }
        }
    }

    struct SizeQueue {
        dirs: VecDeque<String>,
        active: usize,
    }

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 12);
    let queue = Mutex::new(SizeQueue {
        dirs: VecDeque::from([trim_end_sep(root).to_string()]),
        active: 0,
    });
    let cv = Condvar::new();
    let global_waiting = AtomicUsize::new(0);
    let total = AtomicU64::new(0);

    std::thread::scope(|s| {
        for _ in 0..workers {
            let q = &queue;
            let cv = &cv;
            let global_waiting = &global_waiting;
            let total = &total;
            s.spawn(move || {
                let mut local_dirs: Vec<String> = Vec::with_capacity(64);
                let mut path_buf = String::with_capacity(320);
                let mut wpat = Vec::with_capacity(320);
                let mut data = WIN32_FIND_DATAW::default();
                let mut local_sum = 0u64;

                loop {
                    let mut cur_dir = {
                        let mut g = q.lock().unwrap();
                        loop {
                            if cancel.load(Ordering::Relaxed) {
                                cv.notify_all();
                                total.fetch_add(local_sum, Ordering::Relaxed);
                                return;
                            }
                            if let Some(d) = g.dirs.pop_front() {
                                g.active += 1;
                                break d;
                            }
                            if g.active == 0 {
                                cv.notify_all();
                                total.fetch_add(local_sum, Ordering::Relaxed);
                                return;
                            }
                            global_waiting.fetch_add(1, Ordering::Relaxed);
                            g = cv.wait(g).unwrap();
                            global_waiting.fetch_sub(1, Ordering::Relaxed);
                        }
                    };

                    loop {
                        combine_path_into(&mut path_buf, &cur_dir, "*");
                        to_wide_into(&path_buf, &mut wpat);
                        if let Ok(handle) = unsafe {
                            FindFirstFileExW(
                                PCWSTR(wpat.as_ptr()),
                                FindExInfoBasic,
                                &mut data as *mut _ as *mut _,
                                FindExSearchNameMatch,
                                None,
                                FIND_FIRST_EX_LARGE_FETCH,
                            )
                        } {
                            if handle != INVALID_HANDLE_VALUE {
                                let _guard = Guard(handle);
                                loop {
                                    if cancel.load(Ordering::Relaxed) {
                                        break;
                                    }
                                    let c = &data.cFileName;
                                    let is_dot = c[0] == b'.' as u16 && (c[1] == 0 || (c[1] == b'.' as u16 && c[2] == 0));
                                    if !is_dot {
                                        let attr = data.dwFileAttributes;
                                        if (attr & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                                            if (attr & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
                                                let name = from_wide_slice(c);
                                                local_dirs.push(combine_path(&cur_dir, &name));
                                            }
                                        } else {
                                            let sz = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
                                            local_sum = local_sum.saturating_add(sz);
                                        }
                                    }
                                    if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        if cancel.load(Ordering::Relaxed) {
                            local_dirs.clear();
                            break;
                        }
                        if local_dirs.len() >= 2 && global_waiting.load(Ordering::Relaxed) > 0 {
                            let share_n = local_dirs.len() / 2;
                            if let Ok(mut g) = q.try_lock() {
                                g.dirs.extend(local_dirs.drain(..share_n));
                                cv.notify_all();
                            }
                        }
                        if let Some(next_dir) = local_dirs.pop() {
                            cur_dir = next_dir;
                        } else {
                            break;
                        }
                    }

                    let mut g = q.lock().unwrap();
                    g.active -= 1;
                    if g.dirs.is_empty() && g.active == 0 {
                        cv.notify_all();
                    }
                }
            });
        }
    });

    total.load(Ordering::Relaxed)
}

pub fn load_entries_sync_or_zip(path: &str, show_hidden: bool, cancel: &AtomicBool) -> Result<(Vec<FileEntry>, Option<String>), String> {
    if let Some((zip_file, inner)) = zip_support::try_split(path) {
        let entries = zip_support::enumerate(&zip_file, &inner, cancel)?;
        return Ok((entries, Some(zip_file)));
    }
    if let Some(res) = dir_reader::take_prefetched(path, show_hidden) {
        return res.map(|v| (v, None));
    }
    let entries = dir_reader::read_directory(path, show_hidden, cancel)?;
    Ok((entries, None))
}

pub fn parent_or_computer(path: &str) -> Option<String> {
    if computer::is_computer_path(Some(path)) {
        return None;
    }
    if let Some(p) = parent_dir(path) {
        return Some(p);
    }
    // ドライブルート (C:\) の上は「PC」
    if path.len() >= 2 && path.as_bytes()[0].is_ascii_alphabetic() && path.as_bytes()[1] == b':' {
        return Some(COMPUTER_PATH.to_string());
    }
    None
}
