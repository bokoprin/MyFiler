use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateSolidBrush, DeleteObject,
    DrawFocusRect, DrawTextW, FillRect, GetSysColor,
    HFONT, RestoreDC, SaveDC, ScreenToClient, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::computer;
use crate::file_pane::{FilePane, TabSession};
use crate::settings::PaneState;
use crate::ui_helpers::{font_pixel_height, scale_dpi, set_font};
use crate::winutil::{file_name, to_wide};

pub const ID_TABS_BASE: isize = 3000;

pub enum TabMenuAction {
    Close(usize),
    CloseOthers(usize),
    Duplicate(usize),
    ReopenClosed,
}

/// 1 ペイン分のタブ見出し（SysTabControl32）＋タブ状態リスト＋共有 FilePane。
pub struct PaneGroup {
    pub tabs_hwnd: HWND,
    pub tabs: Vec<TabSession>,
    pub selected: usize,
    pub closed_paths: Vec<String>,
    pub pane: FilePane,
    pub visible: bool,
    pub dragging_tab: Option<usize>,
}

impl PaneGroup {
    pub fn create(parent: HWND, index: usize, font: HFONT, dpi: u32, col_widths: Option<&[i32]>) -> Self {
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let cls = to_wide("SysTabControl32");
        let tabs_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS
                    | WINDOW_STYLE(TCS_TABS | TCS_SINGLELINE | TCS_OWNERDRAWFIXED),
                0, 0, 100, 26,
                parent,
                HMENU((ID_TABS_BASE + index as isize) as *mut _),
                hinst,
                None,
            )
            .unwrap_or_default()
        };
        set_font(tabs_hwnd, font, false);
        let pane = FilePane::create(parent, index, font, dpi, col_widths);
        Self {
            tabs_hwnd,
            tabs: Vec::new(),
            selected: 0,
            closed_paths: Vec::new(),
            pane,
            visible: true,
            dragging_tab: None,
        }
    }

    pub fn draw_tab(item: &DRAWITEMSTRUCT, active_color: Option<u32>) {
        let hwnd = item.hwndItem;
        let mut title = [0u16; 64];
        let mut tab = TCITEMW {
            mask: TCIF_TEXT,
            pszText: PWSTR(title.as_mut_ptr()),
            cchTextMax: title.len() as i32,
            ..Default::default()
        };
        unsafe {
            if SendMessageW(hwnd, TCM_GETITEMW, WPARAM(item.itemID as usize), LPARAM(&mut tab as *mut _ as isize)).0 == 0 {
                return;
            }
            let dc = item.hDC;
            let saved = SaveDC(dc);
            if saved == 0 {
                return;
            }
            let selected = SendMessageW(hwnd, TCM_GETCURSEL, WPARAM(0), LPARAM(0)).0 == item.itemID as isize;
            let (background, text_color) = if let Some(background) = active_color.filter(|_| selected) {
                (background, contrasting_text_color(background))
            } else if selected {
                (GetSysColor(COLOR_WINDOW), COLORREF(GetSysColor(COLOR_WINDOWTEXT)))
            } else {
                (GetSysColor(COLOR_BTNFACE), COLORREF(GetSysColor(COLOR_BTNTEXT)))
            };
            let brush = CreateSolidBrush(COLORREF(background));
            FillRect(dc, &item.rcItem, brush);
            let _ = DeleteObject(brush);
            let font = SendMessageW(hwnd, WM_GETFONT, WPARAM(0), LPARAM(0)).0;
            if font != 0 {
                SelectObject(dc, HFONT(font as *mut _));
            }
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, text_color);
            let mut bounds = item.rcItem;
            let len = title.iter().position(|&c| c == 0).unwrap_or(title.len());
            DrawTextW(
                dc,
                &mut title[..len],
                &mut bounds,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            if item.itemState.0 & (ODS_FOCUS.0 | ODS_NOFOCUSRECT.0) == ODS_FOCUS.0 {
                let _ = DrawFocusRect(dc, &item.rcItem);
            }
            let _ = RestoreDC(dc, saved);
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        unsafe { let _ = ShowWindow(self.tabs_hwnd, if visible { SW_SHOW } else { SW_HIDE }); }
        self.pane.set_visible(visible);
    }

    pub fn set_font(&self, font: HFONT) {
        set_font(self.tabs_hwnd, font, true);
        self.pane.set_font_all(font);
    }

    pub fn layout(&self, rc: RECT, dpi: u32, zoom: i32) {
        if !self.visible {
            return;
        }
        let tab_h = (font_pixel_height(dpi, zoom) + scale_dpi(12, dpi)).max(scale_dpi(24, dpi));
        let w = (rc.right - rc.left).max(1);
        unsafe {
            let _ = MoveWindow(self.tabs_hwnd, rc.left, rc.top, w, tab_h, true);
        }
        let pane_rc = RECT {
            left: rc.left,
            top: rc.top + tab_h,
            right: rc.right,
            bottom: rc.bottom,
        };
        self.pane.layout(pane_rc, dpi, zoom);
    }

    fn format_tab_title(path: &str) -> String {
        let disp = computer::display_path(path);
        let name = file_name(disp);
        let base = if name.is_empty() { disp } else { name };
        if base.is_empty() {
            return "(新しいタブ)".to_string();
        }
        let chars: Vec<char> = base.chars().collect();
        if chars.len() > 24 {
            let s: String = chars[..23].iter().collect();
            format!("{}…", s)
        } else {
            base.to_string()
        }
    }

    fn title_of(t: &TabSession) -> String {
        match &t.search {
            Some(s) => s.tab_title(),
            None => Self::format_tab_title(&t.path),
        }
    }

    pub fn sync_tab_headers(&self) {
        unsafe {
            SendMessageW(self.tabs_hwnd, TCM_DELETEALLITEMS, WPARAM(0), LPARAM(0));
            for (i, t) in self.tabs.iter().enumerate() {
                let mut w = to_wide(&Self::title_of(t));
                let item = TCITEMW {
                    mask: TCIF_TEXT,
                    pszText: windows::core::PWSTR(w.as_mut_ptr()),
                    ..Default::default()
                };
                SendMessageW(self.tabs_hwnd, TCM_INSERTITEMW, WPARAM(i), LPARAM(&item as *const _ as isize));
            }
            if !self.tabs.is_empty() {
                SendMessageW(self.tabs_hwnd, TCM_SETCURSEL, WPARAM(self.selected.min(self.tabs.len() - 1)), LPARAM(0));
            }
        }
    }

    pub fn update_current_tab_title(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.selected) {
            tab.path = self.pane.current_path.clone();
            tab.search = self.pane.search.clone();
            let mut w = to_wide(&Self::title_of(tab));
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: windows::core::PWSTR(w.as_mut_ptr()),
                ..Default::default()
            };
            unsafe {
                SendMessageW(self.tabs_hwnd, TCM_SETITEMW, WPARAM(self.selected), LPARAM(&item as *const _ as isize));
            }
        }
    }

    pub fn save_current_tab(&mut self) {
        if self.selected < self.tabs.len() {
            let mut session = self.pane.capture_session();
            if session.path.is_empty() {
                // まだ開けていないタブ（オフラインの共有など）は、開こうとした場所を残す
                session.path = std::mem::take(&mut self.tabs[self.selected].path);
            }
            self.tabs[self.selected] = session;
            // 裏タブの一覧キャッシュはペイン全体で 8MiB まで
            let mut budget: usize = 8 * 1024 * 1024;
            let mut order: Vec<(usize, u64)> = self
                .tabs
                .iter()
                .enumerate()
                .map(|(i, t)| (i, t.last_use))
                .collect();
            order.sort_by(|a, b| b.1.cmp(&a.1));
            for (i, _) in order {
                let est = self.tabs[i].estimated_bytes;
                if est <= budget {
                    budget -= est;
                } else {
                    self.tabs[i].drop_data();
                }
            }
        }
    }

    pub fn restore_tabs(&mut self, states: &[PaneState], selected_index: usize, home: &str) {
        self.tabs.clear();
        for st in states {
            let p = st.path.as_deref().filter(|s| !s.is_empty()).unwrap_or(home).to_string();
            self.tabs.push(TabSession::new(p, st.sort_column.max(0) as usize, st.sort_ascending));
        }
        if self.tabs.is_empty() {
            self.tabs.push(TabSession::new(home.to_string(), 0, true));
        }
        self.selected = selected_index.min(self.tabs.len() - 1);
        // 最初の読み込みから、覚えていた並び順で表示する（「場所」列は検索結果だけのもの）
        for tab in self.tabs.iter_mut().filter(|t| t.sort_col >= crate::file_pane::COL_LOCATION) {
            tab.sort_col = crate::entry::COL_NAME;
        }
        self.pane.sort_col = self.tabs[self.selected].sort_col;
        self.pane.sort_asc = self.tabs[self.selected].sort_asc;
        self.pane.update_sort_header();
        self.sync_tab_headers();
    }

    pub fn add_tab(&mut self, path: String, select: bool, sort_col: usize, sort_asc: bool) -> usize {
        if select && !self.tabs.is_empty() {
            self.save_current_tab();
        }
        let insert_at = if self.tabs.is_empty() { 0 } else { (self.selected + 1).min(self.tabs.len()) };
        self.tabs.insert(insert_at, TabSession::new(path, sort_col, sort_asc));
        if select {
            self.selected = insert_at;
        }
        self.sync_tab_headers();
        insert_at
    }

    pub fn close_tab(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 || index >= self.tabs.len() {
            return false;
        }
        let was_current = index == self.selected;
        let removed = self.tabs.remove(index);
        self.remember_closed(removed.path);
        if self.selected >= self.tabs.len() {
            self.selected = self.tabs.len() - 1;
        } else if index < self.selected {
            self.selected -= 1;
        }
        self.sync_tab_headers();
        was_current
    }

    /// keep 以外のタブを閉じる。閉じたタブは「閉じたタブを開く」で戻せる。表示の切り替えが必要なら true。
    pub fn close_others(&mut self, keep: usize) -> bool {
        if keep >= self.tabs.len() {
            return false;
        }
        let was_current = keep == self.selected;
        let kept = self.tabs.remove(keep);
        for closed in std::mem::replace(&mut self.tabs, vec![kept]) {
            self.remember_closed(closed.path);
        }
        self.selected = 0;
        self.sync_tab_headers();
        !was_current
    }

    fn remember_closed(&mut self, path: String) {
        if path.is_empty() {
            return;
        }
        self.closed_paths.push(path);
        if self.closed_paths.len() > 20 {
            self.closed_paths.remove(0);
        }
    }

    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let item = self.tabs.remove(from);
        self.tabs.insert(to, item);
        if self.selected == from {
            self.selected = to;
        } else if from < self.selected && to >= self.selected {
            self.selected -= 1;
        } else if from > self.selected && to <= self.selected {
            self.selected += 1;
        }
        self.sync_tab_headers();
    }

    pub fn hit_test_screen(&self, screen_pt: POINT) -> Option<usize> {
        let mut pt = screen_pt;
        unsafe {
            let _ = ScreenToClient(self.tabs_hwnd, &mut pt);
            let mut ht = TCHITTESTINFO { pt, ..Default::default() };
            let idx = SendMessageW(self.tabs_hwnd, TCM_HITTEST, WPARAM(0), LPARAM(&mut ht as *mut _ as isize)).0 as i32;
            if idx >= 0 && (idx as usize) < self.tabs.len() {
                Some(idx as usize)
            } else {
                None
            }
        }
    }

    pub fn tab_menu_flags(&self) -> (bool, bool) {
        (self.tabs.len() > 1, !self.closed_paths.is_empty())
    }

    pub fn show_tab_context_menu_flags(owner: HWND, tab_idx: usize, screen_pt: POINT, can_close: bool, can_reopen: bool) -> Option<TabMenuAction> {
        let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else { return None };
        let add = |id: usize, text: &str, enabled: bool| unsafe {
            let w = to_wide(text);
            let f = if enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
            let _ = AppendMenuW(hmenu, f, id, PCWSTR(w.as_ptr()));
        };
        add(1, "タブを閉じる", can_close);
        add(2, "他のタブを閉じる", can_close);
        add(3, "タブを複製", true);
        add(4, "閉じたタブを開く", can_reopen);

        unsafe { let _ = SetForegroundWindow(owner); }
        let cmd = unsafe {
            TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, screen_pt.x, screen_pt.y, owner, None).0 as u32
        };
        unsafe { let _ = DestroyMenu(hmenu); }

        match cmd {
            1 => Some(TabMenuAction::Close(tab_idx)),
            2 => Some(TabMenuAction::CloseOthers(tab_idx)),
            3 => Some(TabMenuAction::Duplicate(tab_idx)),
            4 => Some(TabMenuAction::ReopenClosed),
            _ => None,
        }
    }

    pub fn get_pane_states(&mut self) -> Vec<PaneState> {
        if self.visible && let Some(tab) = self.tabs.get_mut(self.selected) {
            if !self.pane.current_path.is_empty() {
                tab.path.clone_from(&self.pane.current_path);
            }
            tab.sort_col = self.pane.sort_col;
            tab.sort_asc = self.pane.sort_asc;
        }
        self.tabs
            .iter()
            .map(|t| PaneState {
                path: Some(t.path.clone()),
                sort_column: t.sort_col as i32,
                sort_ascending: t.sort_asc,
            })
            .collect()
    }
}

fn contrasting_text_color(background: u32) -> COLORREF {
    let linear = |shift: u32| {
        let srgb = ((background >> shift) & 0xff) as f64 / 255.0;
        if srgb <= 0.04045 { srgb / 12.92 } else { ((srgb + 0.055) / 1.055).powf(2.4) }
    };
    let luminance = 0.2126 * linear(0) + 0.7152 * linear(8) + 0.0722 * linear(16);
    if luminance >= 0.179 { COLORREF(0) } else { COLORREF(0x00FFFFFF) }
}
