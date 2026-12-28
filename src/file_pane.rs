use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{HFONT, InvalidateRect, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::computer::{self, COMPUTER_PATH};
use crate::dir_reader;
use crate::drive_space;
use crate::entry::{compare_entries, FileEntry, COL_MODIFIED, COL_NAME, COL_SIZE, COL_TYPE};
use crate::format::{format_size, with_commas, write_column_size};
use crate::icon_cache;
use crate::overlay_service::{self, OverlayItem, OverlayRequest};
use crate::settings::Settings;
use crate::shortcuts;
use crate::ui_helpers::{
    enable_explorer_theme, font_pixel_height, get_window_text, post_ui_callback, scale_dpi,
    set_font, set_window_text, unscale_dpi, window_dpi,
};
use crate::winutil::{
    cmp_logical, expand_env_vars, parent_dir, tick_ms, to_wide, to_wide_into,
    trim_end_sep, user_profile_dir, write_filetime_local,
};
use crate::zip_support;
use crate::search::SearchInfo;

/// 名前の変更を編集中の項目。編集中に一覧が変わっても対象を取り違えないよう、行番号ではなくパスで覚える。
pub struct RenameTarget {
    pub path: String,
    pub name: String,
}

/// 一覧の読み込みが終わってから戻す選択とスクロール位置。
pub struct DeferredView {
    selected: Vec<String>,
    focus: Option<String>,
    top_index: i32,
}

/// 一覧を作り直した後のスクロール位置。
#[derive(Clone, Copy)]
enum Scroll {
    /// 今の位置のまま
    Keep,
    /// 選択した行が見える位置（選択が無ければこの行を先頭に）
    Selection(i32),
    /// 先頭から（選択が無ければ最初の行を選ぶ）
    Start,
    /// この行を先頭に
    Top(i32),
}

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

pub struct TabSession {
    pub path: String,
    pub filter: String,
    pub zip_file: Option<String>,
    pub sort_col: usize,
    pub sort_asc: bool,
    pub top_index: i32,
    pub selected: Vec<String>,
    pub focus: Option<String>,
    pub back: Vec<String>,
    pub forward: Vec<String>,
    pub entries: Option<Vec<FileEntry>>,
    pub sorted: Option<(usize, bool)>,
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
            focus: None,
            back: Vec::new(),
            forward: Vec::new(),
            entries: None,
            sorted: None,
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
    last_space_query: Option<(String, u64)>,
    pub nav_version: u64,
    pub load_cancel: Option<Arc<AtomicBool>>,
    pub folder_size_cancel: Option<Arc<AtomicBool>>,
    pub folder_size_status: Option<String>,
    pub suppress_filter: bool,
    pub renaming: Option<RenameTarget>,
    /// 名前の変更中に来た再読み込み・並べ直し（編集が終わってから行う）
    pub reload_pending: bool,
    pub rebuild_pending: bool,
    pub deferred_view: Option<DeferredView>,
    /// ステータス表示の更新を予約済み
    pub status_queued: bool,
    /// 種類で並べ替えたときの種類名の版（icon_cache::types_version）
    pub types_version: u64,
    pub watcher: Option<dir_reader::DirectoryWatch>,
    pub filter_dirty_since: Option<u64>,
    /// 入力が止まったら今のフォルダー以下を検索する（インクリメンタル検索）
    pub incr_search_since: Option<u64>,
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
            last_space_query: None,
            nav_version: 0,
            load_cancel: None,
            folder_size_cancel: None,
            folder_size_status: None,
            suppress_filter: false,
            renaming: None,
            reload_pending: false,
            rebuild_pending: false,
            deferred_view: None,
            status_queued: false,
            types_version: 0,
            watcher: None,
            filter_dirty_since: None,
            incr_search_since: None,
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
            self.nav_version = self.nav_version.wrapping_add(1);
            if let Some(c) = self.load_cancel.take() { c.store(true, Ordering::Relaxed); }
            if let Some(c) = self.folder_size_cancel.take() { c.store(true, Ordering::Relaxed); }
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
            || (self.zip_file.is_some() && !self.in_remote())
            || crate::remote::ops::in_trash(&self.current_path)
            || self.search.is_some()
            || computer::is_computer_path(Some(&self.current_path))
        {
            None
        } else {
            Some(&self.current_path)
        }
    }

    /// アーカイブの中か、SSH 接続先のフォルダーを表示している（どちらも Windows のパスでは指せないので、
    /// 項目は一時フォルダーへ取り出してから使う）。
    pub fn in_zip(&self) -> bool {
        self.zip_file.is_some()
    }

    pub fn in_remote(&self) -> bool {
        self.zip_file.as_deref().is_some_and(crate::remote::is_remote)
    }

    /// 名前の変更の編集を取り消し、延ばしていた更新も捨てる（一覧の中身を入れ替える前に呼ぶ）。
    pub fn discard_rename(&mut self) {
        self.cancel_rename();
        self.reload_pending = false;
        self.rebuild_pending = false;
    }

    fn cancel_rename(&mut self) {
        if self.renaming.take().is_some() {
            unsafe { SendMessageW(self.list, LVM_CANCELEDITLABEL, WPARAM(0), LPARAM(0)); }
        }
    }

    /// 編集欄が閉じたのに通知を受け取れなかったとき（他の処理中に閉じた場合）の状態を直す。
    pub fn settle_inline_edits(&mut self) {
        if self.editing_address && unsafe { GetFocus() } != self.txt_address {
            self.end_address_edit();
        }
        if self.renaming.is_some()
            && unsafe { SendMessageW(self.list, LVM_GETEDITCONTROL, WPARAM(0), LPARAM(0)) }.0 == 0
        {
            self.renaming = None;
        }
    }

    /// 種類で並べた後に種類名が分かっていれば並べ直す（問い合わせが落ち着いてから 1 回だけ）。
    pub fn resort_by_new_types(&mut self) {
        if self.sort_col == COL_TYPE
            && self.visible
            && self.renaming.is_none()
            && self.load_cancel.is_none()
            && icon_cache::settled_types_version().is_some_and(|v| v != self.types_version)
        {
            self.sorted_state = None;
            self.refresh_view_in_place();
        }
    }

    pub fn focus_list(&mut self) {
        // この中では EN_KILLFOCUS や編集終了の通知を受け取れないので、先に終わらせる
        self.end_address_edit();
        self.cancel_rename();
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

    /// 選択項目のパス（「PC」などの特殊な項目を除く）。
    pub fn selected_file_paths(&self) -> Vec<String> {
        self.selected_entries().into_iter().filter(|e| e.location_path.is_none()).map(|e| e.full_path()).collect()
    }

    /// 選択項目のアーカイブ内でのパス。
    pub fn selected_inner_paths(&self) -> Vec<String> {
        self.selected_entries().into_iter().filter_map(|e| e.zip_inner.as_deref().map(str::to_string)).collect()
    }

    pub fn top_index(&self) -> i32 {
        unsafe { SendMessageW(self.list, LVM_GETTOPINDEX, WPARAM(0), LPARAM(0)).0 as i32 }
    }

    /// 選択を覚えておくときの鍵。検索結果は別フォルダーに同じ名前があるのでフルパスにする。
    pub fn key_of(&self, e: &FileEntry) -> String {
        if self.search.is_some() { e.full_path() } else { e.selection_key().to_string() }
    }

    pub fn focus_key(&self) -> Option<String> {
        let i = *self.view.get(self.focused_index()?)?;
        Some(self.key_of(self.all_entries.get(i)?))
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
    pub fn begin_search(&mut self, info: SearchInfo) {
        self.discard_rename();
        self.deferred_view = None;
        self.stop_watcher();
        self.drive_space_version = self.drive_space_version.wrapping_add(1);
        self.drive_space_text.clear();
        if let Some(c) = self.load_cancel.take() { c.store(true, Ordering::Relaxed); }
        if let Some(c) = self.folder_size_cancel.take() { c.store(true, Ordering::Relaxed); }
        self.nav_version = self.nav_version.wrapping_add(1);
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
        if self.renaming.is_some() {
            // 行数を変えると編集が中断されるので、終わってから表示に足す
            self.rebuild_pending = true;
            return;
        }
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

    pub fn capture_session(&mut self) -> TabSession {
        self.discard_rename();
        let view = self.deferred_view.take().unwrap_or_else(|| DeferredView {
            selected: self.selected_keys(),
            focus: self.focus_key(),
            top_index: self.top_index(),
        });
        self.view.clear();
        let est: usize = self.all_entries.iter().map(|e| 96 + e.name.len() * 2).sum();
        TabSession {
            path: self.current_path.clone(),
            filter: get_window_text(self.txt_filter),
            zip_file: self.zip_file.clone(),
            sort_col: self.sort_col,
            sort_asc: self.sort_asc,
            top_index: view.top_index,
            selected: view.selected,
            back: self.back_stack.clone(),
            forward: self.forward_stack.clone(),
            focus: view.focus,
            entries: Some(std::mem::take(&mut self.all_entries)),
            sorted: self.sorted_state,
            estimated_bytes: est,
            last_use: tick_ms(),
            search: self.search.clone(),
        }
    }

    pub fn apply_session_immediate(&mut self, s: &mut TabSession) {
        self.discard_rename();
        self.stop_watcher();
        self.drive_space_version = self.drive_space_version.wrapping_add(1);
        self.drive_space_text.clear();
        self.overlays.clear();
        self.any_overlay = false;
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
        // キャッシュ予算を超えたタブは、列挙が完了してから選択を復元する。
        self.deferred_view = s.entries.is_none().then(|| DeferredView {
            selected: std::mem::take(&mut s.selected),
            focus: s.focus.take(),
            top_index: s.top_index,
        });
        self.all_entries = s.entries.take().unwrap_or_default();
        s.estimated_bytes = 0;
        // 裏にいる間に種類名が分かっていることがあるので、種類の並びは作り直す
        self.sorted_state = s.sorted.filter(|&(col, _)| col != COL_TYPE);
        self.rebuild_view_inner(Some(&s.selected), Scroll::Top(s.top_index), s.focus.as_deref());
        self.update_sort_header();
        self.update_buttons();
    }

    /// 並べ替えと絞り込みを適用して仮想リストを更新する。
    pub fn rebuild_view(&mut self, select_keys: Option<&[String]>, top_index: i32, scroll_to_top: bool) {
        let scroll = if scroll_to_top { Scroll::Start } else { Scroll::Selection(top_index) };
        self.rebuild_view_inner(select_keys, scroll, None);
    }

    pub fn refresh_view(&mut self, keys: &[String], focus: Option<&str>) {
        self.rebuild_view_inner(Some(keys), Scroll::Keep, focus);
    }

    /// 今の選択とスクロール位置のまま、並べ替えと絞り込みをやり直す。
    pub fn refresh_view_in_place(&mut self) {
        self.refresh_view(&self.selected_keys(), self.focus_key().as_deref());
    }

    /// 選択とスクロール位置を戻す（読み込みを待っていたタブ用）。
    pub fn restore_deferred_view(&mut self, view: DeferredView) {
        self.rebuild_view_inner(Some(&view.selected), Scroll::Top(view.top_index), view.focus.as_deref());
    }

    fn ensure_visible(&self, row: usize) {
        unsafe { SendMessageW(self.list, LVM_ENSUREVISIBLE, WPARAM(row), LPARAM(0)); }
    }

    fn rebuild_view_inner(&mut self, select_keys: Option<&[String]>, scroll: Scroll, focus: Option<&str>) {
        if self.renaming.is_some() {
            self.rebuild_pending = true;
            return;
        }
        let order = (self.sort_col, self.sort_asc);
        if self.sorted_state != Some(order) {
            self.types_version = sort_entries(&mut self.all_entries, order.0, order.1);
            self.sorted_state = Some(order);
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

        let keep = matches!(scroll, Scroll::Keep);
        unsafe {
            let flags = LVSICF_NOINVALIDATEALL | if keep { LVSICF_NOSCROLL } else { 0 };
            SendMessageW(self.list, LVM_SETITEMCOUNT, WPARAM(self.view.len()), LPARAM(flags as isize));
        }
        // 選択をクリア
        self.set_item_state(-1, 0, LVIS_SELECTED.0 | LVIS_FOCUSED.0);

        let (first_sel, focused) = self.restore_selection(select_keys.unwrap_or_default(), focus);
        let target = focused.or(first_sel);
        if !self.view.is_empty() {
            match (scroll, target) {
                (Scroll::Keep, _) => {}
                (Scroll::Top(top), _) | (Scroll::Selection(top), None) => {
                    // いったん末尾まで送ってから戻すと、その行が一番上に来る
                    let last = self.view.len() - 1;
                    self.ensure_visible(last);
                    self.ensure_visible((top.max(0) as usize).min(last));
                }
                (Scroll::Selection(_) | Scroll::Start, Some(row)) => self.ensure_visible(row),
                (Scroll::Start, None) => {
                    self.set_item_state(0, LVIS_SELECTED.0 | LVIS_FOCUSED.0, LVIS_SELECTED.0 | LVIS_FOCUSED.0);
                    self.ensure_visible(0);
                }
            }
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
            if let Some(sum) = crate::selection::total_bytes(&sel) {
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
                if let Some(&ov) = self.overlays.get(&self.overlay_key(entry)) {
                    if ov > 0 {
                        img = icon_cache::with_overlay(img, ov);
                    }
                }
            }
            disp.item.iImage = img;
        }
        if (disp.item.mask.0 & LVIF_STATE.0) != 0 && disp.item.iSubItem == 0 {
            let is_cut = !self.cut_paths.is_empty()
                && (!self.in_zip() || self.in_remote())
                && entry.location_path.is_none()
                && self.cut_paths.contains(&crate::file_ops::cut_key(&entry.full_path()));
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

    pub fn stop_watcher(&mut self) {
        self.watcher = None;
    }

    /// マークを対応づける鍵。検索結果は別フォルダーに同じ名前があるのでフルパスにする。
    fn overlay_key(&self, e: &FileEntry) -> String {
        if self.search.is_some() { e.full_path().to_lowercase() } else { e.name.to_lowercase() }
    }

    /// オーバーレイ（Git/SVN 状態マーク）を画面に見えている行だけ問い合わせる。
    pub fn refresh_overlays(
        &mut self,
        enabled: bool,
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_done: impl FnOnce(u64, Vec<(String, i32)>) + Send + 'static,
    ) {
        self.refresh_overlays_filtered(enabled, false, tx, on_done);
    }

    pub fn refresh_overlays_filtered(
        &mut self,
        enabled: bool,
        missing_only: bool,
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_done: impl FnOnce(u64, Vec<(String, i32)>) + Send + 'static,
    ) {
        if !enabled || self.in_zip() || self.current_path.is_empty() || computer::is_computer_path(Some(&self.current_path)) {
            return;
        }
        let top = self.top_index().max(0) as usize;
        let per_page = unsafe { SendMessageW(self.list, LVM_GETCOUNTPERPAGE, WPARAM(0), LPARAM(0)).0.max(20) as usize };
        let end = (top + per_page + 4).min(self.view.len());
        let mut items = Vec::new();
        for vi in top..end {
            let e = &self.all_entries[self.view[vi]];
            if e.location_path.is_some() {
                continue;
            }
            let key = self.overlay_key(e);
            if !missing_only || !self.overlays.contains_key(&key) {
                items.push(OverlayItem { folder: Arc::clone(&e.parent_path), name: e.name.clone(), key });
            }
        }
        if items.is_empty() {
            return;
        }
        self.overlay_token = self.overlay_token.wrapping_add(1);
        let token = self.overlay_token;
        self.overlay_gen.store(token, Ordering::Relaxed);
        let gen_ref = Arc::clone(&self.overlay_gen);
        let main_hwnd = self.main_hwnd.0 as isize;
        let tx2 = tx.clone();
        overlay_service::query(OverlayRequest {
            items,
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
        for (key, icon) in list {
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

    /// インライン名前変更（F2）の準備を行い、(ListView HWND, 表示行番号, 拡張子手前のUTF-16文字数) を返す。
    /// 実際の LVM_EDITLABELW 送信は呼び出し側で APP 借用を解放した後に行う（LVN_GETDISPINFOW の同期再入を通すため）。
    pub fn prepare_rename(&mut self) -> Option<(HWND, usize, Option<usize>)> {
        let fixed = if self.in_remote() { crate::remote::ops::in_trash(&self.current_path) } else { self.in_zip() };
        if fixed || computer::is_computer_path(Some(&self.current_path)) {
            return None;
        }
        let sel = self.selected_indices();
        if sel.len() != 1 {
            return None;
        }
        let vi = sel[0];
        let entry = &self.all_entries[self.view[vi]];
        if entry.location_path.is_some() {
            return None;
        }
        let sel_end = if !entry.is_dir {
            entry.name.rfind('.').filter(|&dot| dot > 0).map(|dot| entry.name[..dot].encode_utf16().count())
        } else {
            None
        };
        let target = RenameTarget { path: entry.full_path(), name: entry.name.clone() };
        self.renaming = Some(target);
        Some((self.list, vi, sel_end))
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
        // 一覧などから来た SSH のパスは、名前の前後の空白も名前の一部なので変えない（入力欄の空白は呼び出し側で除く）
        if crate::remote::is_remote(raw) {
            return raw.to_string();
        }
        let typed = raw.trim().trim_matches('"').trim();
        if let Some(rest) = typed.get(crate::remote::SCHEME.len()..)
            && typed[..crate::remote::SCHEME.len()].eq_ignore_ascii_case(crate::remote::SCHEME)
        {
            return format!("{}{}", crate::remote::SCHEME, rest);
        }
        let s = expand_env_vars(typed);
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
        let now = tick_ms();
        if !force && !self.drive_space_text.is_empty()
            && self.last_space_query.as_ref().is_some_and(|(path, t)| path == &self.current_path && now.saturating_sub(*t) < 10000) {
            return;
        }
        self.last_space_query = Some((self.current_path.clone(), now));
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
        crate::io_pool::spawn(move || {
            let desc = drive_space::get_cached_or_read(&path)
                .map(|space| space.describe())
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

        // (フォルダー, 一覧に表示するか)。選択が無ければ今のフォルダー全体の合計だけを出す。
        let targets: Vec<(String, bool)> = {
            let sel: Vec<(String, bool)> = self
                .selected_entries()
                .into_iter()
                .filter(|e| e.is_dir && e.location_path.is_none())
                .map(|e| (e.full_path(), true))
                .collect();
            if sel.is_empty() {
                vec![(self.current_path.clone(), false)]
            } else {
                sel
            }
        };
        self.folder_size_status = Some("フォルダーのサイズを計算中...".into());
        self.update_status();

        let main_hwnd = self.main_hwnd.0 as isize;
        let tx2 = tx.clone();
        crate::io_pool::spawn(move || {
            let mut results = Vec::new();
            let mut grand_total = 0u64;
            for (path, listed) in targets {
                if cancel.load(Ordering::Relaxed) { return; }
                let sz = folder_size_recursive(&path, &cancel);
                if cancel.load(Ordering::Relaxed) { return; }
                grand_total = grand_total.saturating_add(sz);
                if listed {
                    results.push((path, sz));
                }
            }
            post_ui_callback(main_hwnd, &tx2, move || {
                if !cancel.load(Ordering::Relaxed) { on_done(results, grand_total); }
            });
        });
    }

    pub fn home_dir() -> String {
        user_profile_dir().to_string()
    }
}

fn folder_size_recursive(root: &str, cancel: &AtomicBool) -> u64 {
    let total = AtomicU64::new(0);
    let scanned = AtomicU64::new(0);
    crate::parallel_walk::walk_dirs(
        root,
        crate::parallel_walk::cores().saturating_sub(1).clamp(1, 12),
        0,
        cancel,
        &scanned,
        || 0u64,
        |local_sum, _dir, data, is_dir| {
            if !is_dir {
                let sz = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
                *local_sum = local_sum.saturating_add(sz);
            }
            true
        },
        |local_sum| {
            total.fetch_add(local_sum, Ordering::Relaxed);
        },
    );
    total.load(Ordering::Relaxed)
}

/// 一覧を並べ替え、使った種類名の版を返す（どのスレッドからでも可）。
pub fn sort_entries(entries: &mut Vec<FileEntry>, col: usize, asc: bool) -> u64 {
    let types_version = icon_cache::types_version();
    match col {
        COL_LOCATION => entries.sort_by(|a, b| {
            let o = cmp_logical(&a.parent_path, &b.parent_path).then_with(|| compare_entries(a, b, COL_NAME, true));
            if asc { o } else { o.reverse() }
        }),
        COL_TYPE => {
            // 種類名の取得（ロックと文字列生成）は 1 項目につき 1 回だけにする
            let mut keyed: Vec<(String, FileEntry)> = entries.drain(..).map(|e| (icon_cache::type_name(&e), e)).collect();
            keyed.sort_by(|(ta, a), (tb, b)| {
                b.can_navigate().cmp(&a.can_navigate()).then_with(|| {
                    let o = cmp_logical(ta, tb).then_with(|| cmp_logical(&a.name, &b.name));
                    if asc { o } else { o.reverse() }
                })
            });
            entries.extend(keyed.into_iter().map(|(_, e)| e));
        }
        _ => entries.sort_by(|a, b| compare_entries(a, b, col, asc)),
    }
    types_version
}

pub type LoadedEntries = Result<(Vec<FileEntry>, Option<String>, Option<dir_reader::DirectoryWatch>), String>;

pub fn load_entries_sync_or_zip(path: &str, show_hidden: bool, cancel: &AtomicBool) -> LoadedEntries {
    if let Some((zip_file, inner)) = zip_support::try_split(path) {
        let entries = zip_support::enumerate(&zip_file, &inner, cancel)?;
        return Ok((entries, Some(zip_file), None));
    }
    let (entries, watch) = dir_reader::take_prefetched(path, show_hidden)
        .unwrap_or_else(|| dir_reader::read_watched(path, show_hidden, cancel))?;
    Ok((entries, None, watch))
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
