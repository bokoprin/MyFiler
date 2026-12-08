use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use crate::shortcuts::{self, MOD_ALT, MOD_CONTROL, VK_F4};
use crate::winutil::{combine_path, log_error, settings_dir, to_wide};

pub const ZOOM_STEPS: &[i32] = &[10, 20, 25, 50];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PaneState {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub sort_column: i32,
    #[serde(default = "default_true")]
    pub sort_ascending: bool,
}

impl Default for PaneState {
    fn default() -> Self {
        Self { path: None, sort_column: 0, sort_ascending: true }
    }
}

fn default_true() -> bool { true }
fn default_tree_width() -> i32 { 220 }
fn default_pane_ratio() -> f64 { 0.5 }
fn default_zoom_percent() -> i32 { 100 }
fn default_zoom_step() -> i32 { 10 }
fn default_active_tab_color() -> u32 { 0x00D6F9FF } // COLORREF for #FFF9D6

/// `%APPDATA%\MyFiler\settings.json` の設定構造体。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Settings {
    #[serde(default)]
    pub tabs1: Option<Vec<PaneState>>,
    #[serde(default)]
    pub tab_index1: i32,
    #[serde(default)]
    pub tabs2: Option<Vec<PaneState>>,
    #[serde(default)]
    pub tab_index2: i32,
    #[serde(default)]
    pub pane1: Option<PaneState>,
    #[serde(default)]
    pub pane2: Option<PaneState>,
    #[serde(default = "default_true")]
    pub dual_pane: bool,
    #[serde(default)]
    pub horizontal: bool,
    #[serde(default)]
    pub show_hidden: bool,
    #[serde(default = "default_true")]
    pub show_tree: bool,
    #[serde(default = "default_true")]
    pub explorer_context_menu: bool,
    #[serde(default = "default_true")]
    pub show_overlays: bool,
    #[serde(default)]
    pub window_bounds: Option<Vec<i32>>,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default = "default_tree_width")]
    pub tree_width: i32,
    #[serde(default = "default_pane_ratio")]
    pub pane_ratio: f64,
    #[serde(default)]
    pub list_column_widths: Option<Vec<i32>>,
    #[serde(
        default,
        deserialize_with = "de_shortcut_keys",
        serialize_with = "ser_shortcut_keys"
    )]
    pub shortcut_keys: HashMap<String, Vec<i32>>,
    #[serde(default)]
    pub shortcut_version: i32,
    #[serde(default = "default_zoom_percent")]
    pub content_zoom_percent: i32,
    #[serde(default = "default_zoom_percent")]
    pub menu_zoom_percent: i32,
    #[serde(default = "default_active_tab_color")]
    pub active_tab_color: u32,
    #[serde(default = "default_zoom_step")]
    pub zoom_step: i32,
    #[serde(default)]
    pub everything_path: String,
    #[serde(default)]
    pub neovim_path: String,
    #[serde(default)]
    pub favorites: Vec<String>,
    #[serde(default)]
    pub search_case_sensitive: bool,
    #[serde(default)]
    pub search_regex: bool,
    #[serde(default)]
    pub search_grep: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            tabs1: None,
            tab_index1: 0,
            tabs2: None,
            tab_index2: 0,
            pane1: None,
            pane2: None,
            dual_pane: true,
            horizontal: false,
            show_hidden: false,
            show_tree: true,
            explorer_context_menu: true,
            show_overlays: true,
            window_bounds: None,
            maximized: false,
            tree_width: 220,
            pane_ratio: 0.5,
            list_column_widths: None,
            shortcut_keys: HashMap::new(),
            shortcut_version: 2,
            content_zoom_percent: 100,
            menu_zoom_percent: 100,
            active_tab_color: default_active_tab_color(),
            zoom_step: 10,
            everything_path: String::new(),
            neovim_path: String::new(),
            favorites: Vec::new(),
            search_case_sensitive: false,
            search_regex: false,
            search_grep: false,
        }
    }
}

fn de_shortcut_keys<'de, D>(deserializer: D) -> Result<HashMap<String, Vec<i32>>, D::Error>
where
    D: Deserializer<'de>,
{
    struct MapVisitor;
    impl<'de> Visitor<'de> for MapVisitor {
        type Value = HashMap<String, Vec<i32>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("shortcut key map")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = HashMap::new();
            while let Some((k, v)) = map.next_entry::<String, serde_json::Value>()? {
                let mut keys = Vec::new();
                match v {
                    serde_json::Value::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            if i != 0 { keys.push(i as i32); }
                        }
                    }
                    serde_json::Value::Array(arr) => {
                        for item in arr {
                            if let Some(i) = item.as_i64() {
                                let i = i as i32;
                                if i != 0 && !keys.contains(&i) {
                                    keys.push(i);
                                }
                            }
                        }
                    }
                    serde_json::Value::Null => {}
                    _ => return Err(de::Error::custom("ショートカットの形式が不正です。")),
                }
                out.insert(k, keys);
            }
            Ok(out)
        }
    }
    deserializer.deserialize_any(MapVisitor)
}

fn ser_shortcut_keys<S>(map: &HashMap<String, Vec<i32>>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let mut s = serializer.serialize_map(Some(map.len()))?;
    for (k, v) in map {
        let mut dedup = Vec::new();
        for &x in v {
            if x != 0 && !dedup.contains(&x) {
                dedup.push(x);
            }
        }
        s.serialize_entry(k, &dedup)?;
    }
    s.end()
}

impl Settings {
    pub fn file_path() -> String {
        combine_path(&settings_dir(), "settings.json")
    }

    pub fn load() -> Self {
        Self::try_load().unwrap_or_default()
    }

    fn try_load() -> Option<Self> {
        let path = Self::file_path();
        let bytes = fs::read(&path).ok()?;
        match serde_json::from_slice::<Settings>(&bytes) {
            Ok(mut s) => {
                s.normalize();
                Some(s)
            }
            Err(e) => {
                log_error(&format!("Settings.load: {}", e));
                None
            }
        }
    }

    pub fn normalize(&mut self) {
        if !self.shortcut_keys.is_empty() {
            if self.shortcut_version < 2 {
                if self.shortcut_keys.contains_key("Address")
                    || self.shortcut_keys.contains_key("AddressAlt")
                    || self.shortcut_keys.contains_key("AddressF4")
                {
                    let mut merged = Vec::new();
                    for (id, def_key) in [
                        ("Address", MOD_CONTROL | 'L' as i32),
                        ("AddressAlt", MOD_ALT | 'D' as i32),
                        ("AddressF4", VK_F4),
                    ] {
                        let list = self.shortcut_keys.get(id).cloned().unwrap_or_else(|| vec![def_key]);
                        for k in list {
                            if k != 0 && !merged.contains(&k) {
                                merged.push(k);
                            }
                        }
                    }
                    self.shortcut_keys.insert("Address".into(), merged);
                }
                self.shortcut_keys.remove("AddressAlt");
                self.shortcut_keys.remove("AddressF4");
            }
            for keys in self.shortcut_keys.values_mut() {
                keys.retain(|&k| shortcuts::menu_zoom_direction(k) == 0);
            }
            let explicit: HashSet<i32> = self.shortcut_keys.values().flatten().copied().collect();
            for item in shortcuts::ALL_SHORTCUTS {
                if !self.shortcut_keys.contains_key(item.id) {
                    let defs = shortcuts::defaults(item);
                    if defs.iter().any(|k| explicit.contains(k)) {
                        let filtered: Vec<i32> = defs.into_iter().filter(|k| !explicit.contains(k)).collect();
                        self.shortcut_keys.insert(item.id.to_string(), filtered);
                    }
                }
            }
            if shortcuts::validate(self).is_some() {
                self.shortcut_keys.clear();
            }
        }
        self.shortcut_version = 2;
        if let Some(w) = &self.list_column_widths {
            if w.len() != 4 || w.iter().any(|&x| !(0..=5000).contains(&x)) {
                self.list_column_widths = None;
            }
        }
        self.content_zoom_percent = self.content_zoom_percent.clamp(50, 300);
        self.menu_zoom_percent = self.menu_zoom_percent.clamp(50, 300);
        if self.active_tab_color > 0x00FFFFFF {
            self.active_tab_color = default_active_tab_color();
        }
        if !ZOOM_STEPS.contains(&self.zoom_step) {
            self.zoom_step = 10;
        }
    }

    pub fn save(&mut self, save_shortcuts: bool, save_column_widths: bool, save_zoom: bool) {
        self.save_with_tab_color(save_shortcuts, save_column_widths, save_zoom, false);
    }

    pub fn set_active_tab_color(&mut self, color: u32) {
        self.active_tab_color = color;
        self.save_with_tab_color(false, false, false, true);
    }

    fn save_with_tab_color(
        &mut self,
        save_shortcuts: bool,
        save_column_widths: bool,
        save_zoom: bool,
        save_tab_color: bool,
    ) {
        self.shortcut_version = 2;
        let path = Self::file_path();
        let mut to_save = self.clone();
        if Path::new(&path).exists() {
            if let Some(latest) = Self::try_load() {
                if !save_shortcuts {
                    to_save.shortcut_keys = latest.shortcut_keys;
                    to_save.shortcut_version = 2;
                    to_save.everything_path = latest.everything_path;
                    to_save.neovim_path = latest.neovim_path;
                }
                if !save_zoom {
                    to_save.content_zoom_percent = latest.content_zoom_percent;
                    to_save.menu_zoom_percent = latest.menu_zoom_percent;
                }
                if !save_column_widths {
                    to_save.list_column_widths = latest.list_column_widths;
                }
                if !save_tab_color {
                    to_save.active_tab_color = latest.active_tab_color;
                }
            } else {
                // 既存ファイルが壊れている／読めない場合は自前のメモリ値で無条件上書きしない
                return;
            }
        }
        let dir = settings_dir();
        if let Err(e) = fs::create_dir_all(&dir) {
            log_error(&format!("Settings.save mkdir: {}", e));
            return;
        }
        let tmp = combine_path(&dir, &format!("settings-{}-{}.tmp", std::process::id(), crate::winutil::tick_ms()));
        match serde_json::to_string_pretty(&to_save) {
            Ok(json) => {
                if let Err(e) = fs::write(&tmp, json.as_bytes()) {
                    log_error(&format!("Settings.save write: {}", e));
                    let _ = fs::remove_file(&tmp);
                    return;
                }
                let wtmp = to_wide(&tmp);
                let wpath = to_wide(&path);
                let ok = unsafe {
                    MoveFileExW(
                        PCWSTR(wtmp.as_ptr()),
                        PCWSTR(wpath.as_ptr()),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                };
                if let Err(e) = ok {
                    let _ = fs::remove_file(&tmp);
                    log_error(&format!("Settings.save MoveFileExW: {}", e));
                }
            }
            Err(e) => log_error(&format!("Settings.save serialize: {}", e)),
        }
    }
}
