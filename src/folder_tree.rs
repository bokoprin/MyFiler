use std::collections::{HashMap, HashSet};
use std::sync::mpsc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{HFONT, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::computer::{self, DriveSnapshot, COMPUTER_NAME, COMPUTER_PATH, DRIVE_FIXED};
use crate::drive_space;
use crate::icon_cache;
use crate::ui_helpers::{enable_explorer_theme, post_ui_callback, set_font};
use crate::winutil::{combine_path, desktop_dir, documents_dir, file_name, path_equals, path_root, to_wide, user_profile_dir};

pub const ID_TREE: isize = 1001;

#[derive(Clone)]
pub struct NodeData {
    pub path: Option<String>,
    pub is_fav_root: bool,
    pub is_pc_root: bool,
    pub is_fav_item: bool,
    pub is_dummy: bool,
    pub children_loaded: bool,
    pub drive_type: Option<u32>,
}

pub enum TreeAction {
    OpenHere(String, bool),
    OpenInNewTab(String, bool),
    OpenInNewWindow(String),
    OpenInOtherPane(String),
    AddFavorite(String),
    RemoveFavorite(String),
    RefreshTree,
}

pub struct FolderTree {
    pub hwnd: HWND,
    pub main_hwnd: HWND,
    pub built: bool,
    fav_root: isize,
    pc_root: isize,
    nodes: HashMap<isize, NodeData>,
    tooltips: HashMap<isize, String>,
    loading: HashSet<isize>,
    pub hover_item: isize,
    pub hover_since: u64,
}

impl FolderTree {
    pub fn create(parent: HWND, font: HFONT) -> Self {
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let cls = to_wide("SysTreeView32");
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP
                    | WINDOW_STYLE(TVS_HASBUTTONS | TVS_SHOWSELALWAYS | TVS_FULLROWSELECT | TVS_TRACKSELECT | TVS_INFOTIP),
                0, 0, 200, 400,
                parent,
                HMENU(ID_TREE as *mut _),
                hinst,
                None,
            )
            .unwrap_or_default()
        };
        enable_explorer_theme(hwnd);
        set_font(hwnd, font, false);
        unsafe {
            SendMessageW(hwnd, TVM_SETIMAGELIST, WPARAM(TVSIL_NORMAL as usize), LPARAM(icon_cache::himl().0));
        }
        Self {
            hwnd,
            main_hwnd: parent,
            built: false,
            fav_root: 0,
            pc_root: 0,
            nodes: HashMap::new(),
            tooltips: HashMap::new(),
            loading: HashSet::new(),
            hover_item: 0,
            hover_since: 0,
        }
    }

    pub fn set_image_list(&self) {
        unsafe {
            SendMessageW(self.hwnd, TVM_SETIMAGELIST, WPARAM(TVSIL_NORMAL as usize), LPARAM(icon_cache::himl().0));
        }
    }

    pub fn set_item_height(&self, height: i32) {
        unsafe {
            SendMessageW(self.hwnd, TVM_SETITEMHEIGHT, WPARAM(height.clamp(16, 255) as usize), LPARAM(0));
        }
    }

    fn insert_node(&mut self, parent: isize, text: &str, image: i32, data: NodeData, add_dummy: bool) -> isize {
        self.insert_node_after(parent, TVI_LAST, text, image, data, add_dummy)
    }

    fn insert_node_after(&mut self, parent: isize, after: HTREEITEM, text: &str, image: i32, data: NodeData, add_dummy: bool) -> isize {
        let mut wtext = to_wide(text);
        let item = TVITEMEXW {
            mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE,
            pszText: windows::core::PWSTR(wtext.as_mut_ptr()),
            iImage: image,
            iSelectedImage: image,
            ..Default::default()
        };
        let ins = TVINSERTSTRUCTW {
            hParent: HTREEITEM(parent),
            hInsertAfter: after,
            Anonymous: TVINSERTSTRUCTW_0 { itemex: item },
        };
        let h = unsafe { SendMessageW(self.hwnd, TVM_INSERTITEMW, WPARAM(0), LPARAM(&ins as *const _ as isize)).0 };
        if h != 0 {
            self.nodes.insert(h, data);
            if add_dummy {
                self.insert_dummy(h);
            }
        }
        h
    }

    fn insert_dummy(&mut self, parent: isize) -> isize {
        let mut wtext = to_wide("");
        let item = TVITEMEXW {
            mask: TVIF_TEXT,
            pszText: windows::core::PWSTR(wtext.as_mut_ptr()),
            ..Default::default()
        };
        let ins = TVINSERTSTRUCTW {
            hParent: HTREEITEM(parent),
            hInsertAfter: TVI_LAST,
            Anonymous: TVINSERTSTRUCTW_0 { itemex: item },
        };
        let h = unsafe { SendMessageW(self.hwnd, TVM_INSERTITEMW, WPARAM(0), LPARAM(&ins as *const _ as isize)).0 };
        if h != 0 {
            self.nodes.insert(
                h,
                NodeData {
                    path: None,
                    is_fav_root: false,
                    is_pc_root: false,
                    is_fav_item: false,
                    is_dummy: true,
                    children_loaded: true,
                    drive_type: None,
                },
            );
        }
        h
    }

    fn expand(&self, hitem: isize) {
        if hitem != 0 {
            unsafe { SendMessageW(self.hwnd, TVM_EXPAND, WPARAM(TVE_EXPAND.0 as usize), LPARAM(hitem)); }
        }
    }

    fn clear_children(&mut self, parent: isize) {
        unsafe {
            loop {
                let child = SendMessageW(self.hwnd, TVM_GETNEXTITEM, WPARAM(TVGN_CHILD as usize), LPARAM(parent)).0;
                if child == 0 { break; }
                self.remove_subtree_data(child);
                SendMessageW(self.hwnd, TVM_DELETEITEM, WPARAM(0), LPARAM(child));
            }
        }
    }

    fn remove_subtree_data(&mut self, item: isize) {
        unsafe {
            let mut child = SendMessageW(self.hwnd, TVM_GETNEXTITEM, WPARAM(TVGN_CHILD as usize), LPARAM(item)).0;
            while child != 0 {
                let next = SendMessageW(self.hwnd, TVM_GETNEXTITEM, WPARAM(TVGN_NEXT as usize), LPARAM(child)).0;
                self.remove_subtree_data(child);
                child = next;
            }
        }
        self.nodes.remove(&item);
        self.tooltips.remove(&item);
        self.loading.remove(&item);
    }

    pub fn build(
        &mut self,
        favorites: &[String],
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_drives_ready: impl FnOnce(Vec<DriveSnapshot>) + Send + 'static,
        on_drive_space: impl Fn(isize, String) + Send + Sync + 'static,
    ) {
        self.built = true;
        unsafe {
            SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(0), LPARAM(0));
            SendMessageW(self.hwnd, TVM_DELETEITEM, WPARAM(0), LPARAM(TVI_ROOT.0));
        }
        self.nodes.clear();
        self.tooltips.clear();
        self.loading.clear();

        let folder_img = icon_cache::folder_index();
        self.fav_root = self.insert_node(
            0,
            "お気に入り",
            folder_img,
            NodeData { path: None, is_fav_root: true, is_pc_root: false, is_fav_item: false, is_dummy: false, children_loaded: true, drive_type: None },
            false,
        );
        self.rebuild_favorites(favorites);

        let profile = user_profile_dir().to_string();
        let specials = [
            ("デスクトップ".to_string(), desktop_dir().to_string()),
            ("ドキュメント".to_string(), documents_dir().to_string()),
            ("ダウンロード".to_string(), combine_path(&profile, "Downloads")),
            (file_name(&profile).to_string(), profile.clone()),
        ];
        for (label, path) in specials {
            if !path.is_empty() {
                self.insert_node(
                    0,
                    &label,
                    folder_img,
                    NodeData { path: Some(path), is_fav_root: false, is_pc_root: false, is_fav_item: false, is_dummy: false, children_loaded: false, drive_type: None },
                    true,
                );
            }
        }

        self.pc_root = self.insert_node(
            0,
            COMPUTER_NAME,
            folder_img,
            NodeData { path: Some(COMPUTER_PATH.to_string()), is_fav_root: false, is_pc_root: true, is_fav_item: false, is_dummy: false, children_loaded: true, drive_type: None },
            false,
        );

        if let Some(drives) = computer::take_prefetched_drives_if_ready() {
            self.populate_drives(&drives, tx, on_drive_space);
            self.expand(self.pc_root);
        } else {
            let main_hwnd = self.main_hwnd.0 as isize;
            let tx2 = tx.clone();
            crate::io_pool::spawn(move || {
                // 先読みがまだ終わっていなければ、ここ（UI スレッドの外）で待って受け取る
                let drives = computer::take_prefetched_drives().unwrap_or_else(computer::read_drives);
                post_ui_callback(main_hwnd, &tx2, move || on_drives_ready(drives));
            });
        }
        self.expand(self.fav_root);
        unsafe {
            SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(1), LPARAM(0));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, None, true);
        }
    }

    pub fn populate_drives(
        &mut self,
        drives: &[DriveSnapshot],
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_drive_space: impl Fn(isize, String) + Send + Sync + 'static,
    ) {
        if self.pc_root == 0 {
            return;
        }
        self.clear_children(self.pc_root);
        let folder_img = icon_cache::folder_index();
        let on_drive_space = std::sync::Arc::new(on_drive_space);
        for d in drives {
            let img = if d.drive_type == DRIVE_FIXED { icon_cache::for_path(&d.root) } else { folder_img };
            let h = self.insert_node(
                self.pc_root,
                &d.name,
                img,
                NodeData {
                    path: Some(d.root.clone()),
                    is_fav_root: false,
                    is_pc_root: false,
                    is_fav_item: false,
                    is_dummy: false,
                    children_loaded: false,
                    drive_type: Some(d.drive_type),
                },
                true,
            );
            if d.drive_type == DRIVE_FIXED && h != 0 {
                let root = d.root.clone();
                let main_hwnd = self.main_hwnd.0 as isize;
                let tx2 = tx.clone();
                let cb = std::sync::Arc::clone(&on_drive_space);
                crate::io_pool::spawn(move || {
                    if let Some(space) = drive_space::get_cached_or_read(&root) {
                        let desc = space.describe();
                        post_ui_callback(main_hwnd, &tx2, move || cb(h, desc));
                    }
                });
            }
        }
        self.expand(self.pc_root);
    }

    pub fn set_tooltip(&mut self, hitem: isize, tip: String) {
        if self.nodes.contains_key(&hitem) {
            self.tooltips.insert(hitem, tip);
        }
    }

    pub fn get_tooltip(&self, hitem: isize) -> Option<&str> {
        self.tooltips.get(&hitem).map(|s| s.as_str())
    }

    pub fn rebuild_favorites(&mut self, favorites: &[String]) {
        if self.fav_root == 0 {
            return;
        }
        self.clear_children(self.fav_root);
        let folder_img = icon_cache::folder_index();
        for f in favorites {
            let name = file_name(f);
            let label = if name.is_empty() { f.as_str() } else { name };
            let h = self.insert_node(
                self.fav_root,
                label,
                folder_img,
                NodeData {
                    path: Some(f.clone()),
                    is_fav_root: false,
                    is_pc_root: false,
                    is_fav_item: true,
                    is_dummy: false,
                    children_loaded: false,
                    drive_type: None,
                },
                true,
            );
            if h != 0 {
                self.tooltips.insert(h, f.clone());
            }
        }
        self.expand(self.fav_root);
    }

    pub fn refresh_icons(&mut self) {
        let folder_img = icon_cache::folder_index();
        let keys: Vec<(isize, i32)> = self
            .nodes
            .iter()
            .filter(|(_, d)| !d.is_dummy)
            .map(|(&h, d)| {
                let img = if d.drive_type == Some(DRIVE_FIXED) {
                    d.path.as_deref().map(icon_cache::for_path).unwrap_or(folder_img)
                } else {
                    folder_img
                };
                (h, img)
            })
            .collect();
        unsafe {
            SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(0), LPARAM(0));
            for (h, img) in keys {
                let item = TVITEMEXW {
                    mask: TVIF_IMAGE | TVIF_SELECTEDIMAGE,
                    hItem: HTREEITEM(h),
                    iImage: img,
                    iSelectedImage: img,
                    ..Default::default()
                };
                SendMessageW(self.hwnd, TVM_SETITEMW, WPARAM(0), LPARAM(&item as *const _ as isize));
            }
            SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(1), LPARAM(0));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, None, true);
        }
    }

    /// 展開時に未読み込みなら子フォルダーを別スレッドで列挙する。
    pub fn request_children(
        &mut self,
        hitem: isize,
        show_hidden: bool,
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_done: impl FnOnce(isize, Vec<String>) + Send + 'static,
    ) {
        let Some(data) = self.nodes.get(&hitem) else { return };
        if data.children_loaded || self.loading.contains(&hitem) {
            return;
        }
        let Some(path) = data.path.clone() else { return };
        if computer::is_computer_path(Some(&path)) {
            return;
        }
        self.loading.insert(hitem);
        // ダミーノードのテキストを「読み込み中...」に変更
        unsafe {
            let child = SendMessageW(self.hwnd, TVM_GETNEXTITEM, WPARAM(TVGN_CHILD as usize), LPARAM(hitem)).0;
            if child != 0 {
                let mut w = to_wide("読み込み中...");
                let item = TVITEMEXW {
                    mask: TVIF_TEXT,
                    hItem: HTREEITEM(child),
                    pszText: windows::core::PWSTR(w.as_mut_ptr()),
                    ..Default::default()
                };
                SendMessageW(self.hwnd, TVM_SETITEMW, WPARAM(0), LPARAM(&item as *const _ as isize));
            }
        }
        let main_hwnd = self.main_hwnd.0 as isize;
        let tx2 = tx.clone();
        crate::io_pool::spawn(move || {
            let dirs = enumerate_subdirs(&path, show_hidden).unwrap_or_default();
            post_ui_callback(main_hwnd, &tx2, move || on_done(hitem, dirs));
        });
    }

    pub fn apply_children(&mut self, hitem: isize, dirs: Vec<String>) {
        self.loading.remove(&hitem);
        if !self.nodes.contains_key(&hitem) {
            return;
        }
        if let Some(d) = self.nodes.get_mut(&hitem) {
            d.children_loaded = true;
        }
        unsafe { SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(0), LPARAM(0)); }
        self.clear_children(hitem);
        let folder_img = icon_cache::folder_index();
        for dir in dirs {
            self.insert_folder(hitem, TVI_LAST, dir, folder_img);
        }
        unsafe {
            SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(1), LPARAM(0));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, None, true);
        }
    }

    fn insert_folder(&mut self, parent: isize, after: HTREEITEM, dir: String, image: i32) -> isize {
        let label = file_name(&dir).to_string();
        let data = NodeData {
            path: Some(dir),
            is_fav_root: false,
            is_pc_root: false,
            is_fav_item: false,
            is_dummy: false,
            children_loaded: false,
            drive_type: None,
        };
        self.insert_node_after(parent, after, &label, image, data, true)
    }

    /// 読み込み済みのフォルダーを列挙し直し、増減した分だけを反映する（展開状態は保つ）。
    pub fn refresh_loaded(
        &self,
        show_hidden: bool,
        tx: &mpsc::Sender<Box<dyn FnOnce() + Send>>,
        on_done: impl FnOnce(Vec<(isize, String, Vec<String>)>) + Send + 'static,
    ) {
        let loaded: Vec<(isize, String)> = self
            .nodes
            .iter()
            .filter(|(_, d)| d.children_loaded && !d.is_dummy)
            .filter_map(|(&h, d)| Some((h, d.path.clone().filter(|p| !computer::is_computer_path(Some(p)))?)))
            .collect();
        let main_hwnd = self.main_hwnd.0 as isize;
        let tx2 = tx.clone();
        crate::io_pool::spawn(move || {
            // 読めなかったフォルダーは今の表示のままにする
            let found = loaded
                .into_iter()
                .filter_map(|(h, path)| enumerate_subdirs(&path, show_hidden).map(|dirs| (h, path, dirs)))
                .collect();
            post_ui_callback(main_hwnd, &tx2, move || on_done(found));
        });
    }

    pub fn apply_refreshed(&mut self, found: Vec<(isize, String, Vec<String>)>) {
        unsafe { SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(0), LPARAM(0)); }
        let folder_img = icon_cache::folder_index();
        for (parent, path, dirs) in found {
            // 親の更新で消えたノードや、作り直されて別の場所を指すノードには反映しない
            if self.nodes.get(&parent).and_then(|d| d.path.as_ref()) != Some(&path) {
                continue;
            }
            let wanted: HashSet<&str> = dirs.iter().map(String::as_str).collect();
            let mut existing: HashMap<String, isize> = HashMap::new();
            for child in self.children(parent) {
                match self.node_path(child).filter(|p| wanted.contains(p.as_str())) {
                    Some(p) => {
                        existing.insert(p, child);
                    }
                    None => {
                        self.remove_subtree_data(child);
                        unsafe { SendMessageW(self.hwnd, TVM_DELETEITEM, WPARAM(0), LPARAM(child)); }
                    }
                }
            }
            let mut after = TVI_FIRST;
            for dir in dirs {
                let h = match existing.get(&dir) {
                    Some(&h) => h,
                    None => self.insert_folder(parent, after, dir, folder_img),
                };
                after = HTREEITEM(h);
            }
        }
        unsafe {
            SendMessageW(self.hwnd, WM_SETREDRAW, WPARAM(1), LPARAM(0));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, None, true);
        }
    }

    fn children(&self, parent: isize) -> Vec<isize> {
        let next = |kind: u32, item: isize| unsafe {
            SendMessageW(self.hwnd, TVM_GETNEXTITEM, WPARAM(kind as usize), LPARAM(item)).0
        };
        std::iter::successors(Some(next(TVGN_CHILD, parent)), |&h| Some(next(TVGN_NEXT, h)))
            .take_while(|&h| h != 0)
            .collect()
    }

    pub fn node_path(&self, hitem: isize) -> Option<String> {
        self.nodes.get(&hitem).and_then(|d| d.path.clone())
    }

    pub fn hit_test_screen(&self, screen_pt: POINT) -> isize {
        let mut pt = screen_pt;
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
            let mut ht = TVHITTESTINFO { pt, ..Default::default() };
            SendMessageW(self.hwnd, TVM_HITTEST, WPARAM(0), LPARAM(&mut ht as *mut _ as isize)).0
        }
    }

    pub fn select_node(&self, hitem: isize) {
        if hitem != 0 {
            unsafe {
                SendMessageW(self.hwnd, TVM_SELECTITEM, WPARAM(TVGN_CARET as usize), LPARAM(hitem));
                SendMessageW(self.hwnd, TVM_ENSUREVISIBLE, WPARAM(0), LPARAM(hitem));
            }
        }
    }

    pub fn set_drop_highlight(&self, hitem: isize) {
        unsafe {
            SendMessageW(self.hwnd, TVM_SELECTITEM, WPARAM(TVGN_DROPHILITE as usize), LPARAM(hitem));
        }
    }

    /// 現在のフォルダーに合わせて PC → ドライブ配下を展開・選択する（同期できる範囲まで進み、未読込ノードがあれば呼び出し側で展開）。
    pub fn find_sync_step(&self, path: &str) -> (isize, Option<isize>) {
        if self.pc_root == 0 || path.is_empty() {
            return (0, None);
        }
        if computer::is_computer_path(Some(path)) {
            return (self.pc_root, None);
        }
        let Some(root) = path_root(path) else { return (0, None) };
        let mut current = self.find_child_by_path(self.pc_root, &root);
        if current == 0 {
            return (0, None);
        }
        let rest = path[root.len()..].trim_matches('\\');
        if rest.is_empty() {
            return (current, None);
        }
        let mut acc = root;
        for seg in rest.split('\\').filter(|s| !s.is_empty()) {
            let loaded = self.nodes.get(&current).map(|d| d.children_loaded).unwrap_or(false);
            if !loaded {
                return (current, Some(current)); // まず current を読み込む必要あり
            }
            acc = combine_path(&acc, seg);
            let next = self.find_child_by_path(current, &acc);
            if next == 0 {
                return (current, None);
            }
            current = next;
        }
        (current, None)
    }

    fn find_child_by_path(&self, parent: isize, target: &str) -> isize {
        unsafe {
            let mut child = SendMessageW(self.hwnd, TVM_GETNEXTITEM, WPARAM(TVGN_CHILD as usize), LPARAM(parent)).0;
            while child != 0 {
                if let Some(d) = self.nodes.get(&child) {
                    if let Some(p) = &d.path {
                        if path_equals(p, target) {
                            return child;
                        }
                    }
                }
                child = SendMessageW(self.hwnd, TVM_GETNEXTITEM, WPARAM(TVGN_NEXT as usize), LPARAM(child)).0;
            }
        }
        0
    }

    /// 右クリックメニュー表示用のノード情報をコピーして返す（TrackPopupMenuEx を借用外で実行するため）。
    pub fn context_menu_node(&self, hitem: isize) -> Option<NodeData> {
        self.nodes.get(&hitem).cloned()
    }

    /// 右クリックメニューを表示して選ばれたアクションを返す（APP 借用外から呼ぶ）。
    pub fn show_context_menu_for(owner: HWND, data: &NodeData, screen_pt: POINT, has_other_pane: bool) -> Option<TreeAction> {
        let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else { return None };
        let add = |id: usize, text: &str| unsafe {
            if text == "-" {
                let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                let w = to_wide(text);
                let _ = AppendMenuW(hmenu, MF_STRING, id, PCWSTR(w.as_ptr()));
            }
        };

        if data.is_pc_root || data.is_fav_root || data.path.is_none() {
            add(7, "ツリーを最新の情報に更新");
        } else {
            add(1, "開く");
            add(2, "新しいタブで開く");
            add(3, "新しいウィンドウで開く");
            if has_other_pane {
                add(4, "もう一方のペインで開く");
            }
            add(0, "-");
            if data.is_fav_item {
                add(6, "お気に入りから削除");
            } else {
                add(5, "お気に入りに追加");
            }
            add(0, "-");
            add(7, "ツリーを最新の情報に更新");
        }

        unsafe { let _ = SetForegroundWindow(owner); }
        let cmd = unsafe {
            TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, screen_pt.x, screen_pt.y, owner, None).0 as u32
        };
        unsafe { let _ = DestroyMenu(hmenu); }

        let path = data.path.clone();
        match cmd {
            1 => path.map(|p| TreeAction::OpenHere(p, true)),
            2 => path.map(|p| TreeAction::OpenInNewTab(p, true)),
            3 => path.map(TreeAction::OpenInNewWindow),
            4 => path.map(TreeAction::OpenInOtherPane),
            5 => path.map(TreeAction::AddFavorite),
            6 => path.map(TreeAction::RemoveFavorite),
            7 => Some(TreeAction::RefreshTree),
            _ => None,
        }
    }
}

fn enumerate_subdirs(path: &str, show_hidden: bool) -> Option<Vec<String>> {
    let dirs = crate::dir_reader::read_subfolders(path, show_hidden).ok()?;
    Some(dirs.iter().map(|e| e.full_path()).collect())
}
