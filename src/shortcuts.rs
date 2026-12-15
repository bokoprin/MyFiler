use std::collections::HashMap;
use crate::settings::Settings;

/// 修飾キー＋仮想キーコードのビットマスク表現（settings.json 保存形式と同一）。
pub const KEY_NONE: i32 = 0;
pub const MOD_SHIFT: i32 = 0x10000;
pub const MOD_CONTROL: i32 = 0x20000;
pub const MOD_ALT: i32 = 0x40000;
pub const KEY_CODE_MASK: i32 = 0xFFFF;
pub const MOD_MASK: i32 = !KEY_CODE_MASK;

pub const WHEEL_UP: i32 = 0x1000;
pub const WHEEL_DOWN: i32 = 0x1001;

// Win32 VK コード（下位 16 ビット）
pub const VK_BACK: i32 = 0x08;
pub const VK_TAB: i32 = 0x09;
pub const VK_RETURN: i32 = 0x0D;
pub const VK_SHIFT: i32 = 0x10;
pub const VK_CONTROL: i32 = 0x11;
pub const VK_MENU: i32 = 0x12;
pub const VK_LEFT: i32 = 0x25;
pub const VK_UP: i32 = 0x26;
pub const VK_RIGHT: i32 = 0x27;
pub const VK_DOWN: i32 = 0x28;
pub const VK_DELETE: i32 = 0x2E;
pub const VK_LWIN: i32 = 0x5B;
pub const VK_RWIN: i32 = 0x5C;
pub const VK_MULTIPLY: i32 = 0x6A;
pub const VK_ADD: i32 = 0x6B;
pub const VK_SUBTRACT: i32 = 0x6D;
pub const VK_DECIMAL: i32 = 0x6E;
pub const VK_DIVIDE: i32 = 0x6F;
pub const VK_F1: i32 = 0x70;
pub const VK_F2: i32 = 0x71;
pub const VK_F4: i32 = 0x73;
pub const VK_F5: i32 = 0x74;
pub const VK_F24: i32 = 0x87;
pub const VK_OEM_PLUS: i32 = 0xBB;
pub const VK_OEM_MINUS: i32 = 0xBD;
pub const VK_OEM_CLEAR: i32 = 0xFE;

pub struct ShortcutDef {
    pub id: &'static str,
    pub name: &'static str,
    pub default_key: i32,
    pub list_only: bool,
    pub alternatives: &'static [i32],
}

pub const ALL_SHORTCUTS: &[ShortcutDef] = &[
    ShortcutDef { id: "ZoomIn", name: "文字を拡大", default_key: KEY_NONE, list_only: false, alternatives: &[] },
    ShortcutDef { id: "ZoomOut", name: "文字を縮小", default_key: KEY_NONE, list_only: false, alternatives: &[] },
    ShortcutDef { id: "ZoomReset", name: "文字サイズを標準に戻す", default_key: KEY_NONE, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Undo", name: "元に戻す", default_key: MOD_CONTROL | 'Z' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "NewWindow", name: "新しいウィンドウで開く", default_key: MOD_CONTROL | 'N' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "NewTab", name: "新しいタブ", default_key: MOD_CONTROL | 'T' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "CloseTab", name: "タブを閉じる", default_key: MOD_CONTROL | 'W' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "NextTab", name: "次のタブ", default_key: MOD_CONTROL | VK_TAB, list_only: false, alternatives: &[] },
    ShortcutDef { id: "PreviousTab", name: "前のタブ", default_key: MOD_CONTROL | MOD_SHIFT | VK_TAB, list_only: false, alternatives: &[] },
    ShortcutDef { id: "ReopenTab", name: "閉じたタブを開く", default_key: MOD_CONTROL | MOD_SHIFT | 'T' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "OtherPane", name: "もう一方のペインへ", default_key: VK_TAB, list_only: true, alternatives: &[] },
    ShortcutDef { id: "DualPane", name: "2画面表示を切り替え", default_key: MOD_CONTROL | MOD_SHIFT | 'D' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Horizontal", name: "上下・左右の配置を切り替え", default_key: KEY_NONE, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Tree", name: "フォルダーツリーを表示・非表示", default_key: MOD_CONTROL | MOD_SHIFT | 'E' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Hidden", name: "隠しファイルを表示・非表示", default_key: MOD_CONTROL | 'H' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Favorite", name: "お気に入りに追加", default_key: MOD_CONTROL | 'D' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Help", name: "キー操作一覧", default_key: VK_F1, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Everything", name: "Everythingで現在のフォルダーを検索", default_key: MOD_CONTROL | MOD_SHIFT | 'F' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "OpenNeovim", name: "Neovimで現在のフォルダーを開く", default_key: MOD_CONTROL | MOD_ALT | 'N' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "OpenTerminal", name: "ターミナルで現在のフォルダーを開く", default_key: MOD_CONTROL | MOD_ALT | 'T' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "OpenWsl", name: "WSLで現在のフォルダーを開く", default_key: MOD_CONTROL | MOD_ALT | 'W' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Back", name: "戻る", default_key: MOD_ALT | VK_LEFT, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Forward", name: "進む", default_key: MOD_ALT | VK_RIGHT, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Up", name: "上のフォルダー", default_key: MOD_ALT | VK_UP, list_only: false, alternatives: &[] },
    ShortcutDef { id: "UpList", name: "上のフォルダー（一覧上）", default_key: VK_BACK, list_only: true, alternatives: &[] },
    ShortcutDef { id: "Refresh", name: "最新の情報に更新", default_key: VK_F5, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Address", name: "アドレスバーへ", default_key: MOD_CONTROL | 'L' as i32, list_only: false, alternatives: &[MOD_ALT | 'D' as i32, VK_F4] },
    ShortcutDef { id: "Filter", name: "検索・絞り込み", default_key: MOD_CONTROL | 'F' as i32, list_only: false, alternatives: &[] },
    ShortcutDef { id: "Rename", name: "名前の変更", default_key: VK_F2, list_only: true, alternatives: &[] },
    ShortcutDef { id: "Delete", name: "ごみ箱へ削除", default_key: VK_DELETE, list_only: true, alternatives: &[] },
    ShortcutDef { id: "DeletePermanently", name: "完全に削除", default_key: MOD_SHIFT | VK_DELETE, list_only: true, alternatives: &[] },
    ShortcutDef { id: "Copy", name: "コピー", default_key: MOD_CONTROL | 'C' as i32, list_only: true, alternatives: &[] },
    ShortcutDef { id: "Cut", name: "切り取り", default_key: MOD_CONTROL | 'X' as i32, list_only: true, alternatives: &[] },
    ShortcutDef { id: "Paste", name: "貼り付け", default_key: MOD_CONTROL | 'V' as i32, list_only: true, alternatives: &[] },
    ShortcutDef { id: "SelectAll", name: "すべて選択", default_key: MOD_CONTROL | 'A' as i32, list_only: true, alternatives: &[] },
    ShortcutDef { id: "NewFolder", name: "新しいフォルダー", default_key: MOD_CONTROL | MOD_SHIFT | 'N' as i32, list_only: true, alternatives: &[] },
    ShortcutDef { id: "CopyPaths", name: "パスをコピー", default_key: MOD_CONTROL | MOD_SHIFT | 'C' as i32, list_only: true, alternatives: &[] },
    ShortcutDef { id: "CopyWslPaths", name: "WSL形式のパスをコピー", default_key: MOD_CONTROL | MOD_ALT | 'C' as i32, list_only: true, alternatives: &[] },
    ShortcutDef { id: "Properties", name: "プロパティ", default_key: MOD_ALT | VK_RETURN, list_only: true, alternatives: &[] },
];

pub fn find_def(id: &str) -> Option<&'static ShortcutDef> {
    ALL_SHORTCUTS.iter().find(|x| x.id == id)
}

pub fn defaults(item: &ShortcutDef) -> Vec<i32> {
    let mut out = Vec::new();
    if item.default_key != KEY_NONE {
        out.push(item.default_key);
    }
    for &k in item.alternatives {
        if k != KEY_NONE && !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

pub fn keys_for(settings: &Settings, item: &ShortcutDef) -> Vec<i32> {
    if let Some(keys) = settings.shortcut_keys.get(item.id) {
        let mut out = Vec::new();
        for &k in keys {
            if k != KEY_NONE && !out.contains(&k) {
                out.push(k);
            }
        }
        out
    } else {
        defaults(item)
    }
}

pub fn label_key(key: i32) -> String {
    if key == KEY_NONE {
        return String::new();
    }
    let code = key & KEY_CODE_MASK;
    let mods = key & MOD_MASK;
    let mut prefix = String::new();
    if (mods & MOD_CONTROL) != 0 { prefix.push_str("Ctrl+"); }
    if (mods & MOD_ALT) != 0 { prefix.push_str("Alt+"); }
    if (mods & MOD_SHIFT) != 0 { prefix.push_str("Shift+"); }
    let name: String = match code {
        WHEEL_UP => "ホイール上".into(),
        WHEEL_DOWN => "ホイール下".into(),
        VK_OEM_PLUS => "＋".into(),
        VK_OEM_MINUS => "－".into(),
        VK_ADD => "テンキー＋".into(),
        VK_SUBTRACT => "テンキー－".into(),
        VK_MULTIPLY => "テンキー×".into(),
        VK_DIVIDE => "テンキー÷".into(),
        VK_DECIMAL => "テンキー小数点".into(),
        0x41..=0x5A => (code as u8 as char).to_string(),
        0x30..=0x39 => (code as u8 as char).to_string(),
        VK_F1..=VK_F24 => format!("F{}", code - VK_F1 + 1),
        VK_TAB => "Tab".into(),
        VK_RETURN => "Enter".into(),
        VK_BACK => "Backspace".into(),
        VK_DELETE => "Delete".into(),
        VK_LEFT => "Left".into(),
        VK_RIGHT => "Right".into(),
        VK_UP => "Up".into(),
        VK_DOWN => "Down".into(),
        0x20 => "Space".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x2D => "Insert".into(),
        _ => format!("Key(0x{:X})", code),
    };
    format!("{}{}", prefix, name)
}

pub fn label_id(settings: &Settings, id: &str) -> String {
    let Some(def) = find_def(id) else { return String::new() };
    let parts: Vec<String> = keys_for(settings, def).into_iter().map(label_key).collect();
    parts.join(" / ")
}

pub fn menu_zoom_direction(key: i32) -> i32 {
    match key {
        k if k == (MOD_CONTROL | VK_OEM_PLUS)
            || k == (MOD_CONTROL | MOD_SHIFT | VK_OEM_PLUS)
            || k == (MOD_CONTROL | VK_ADD) => 1,
        k if k == (MOD_CONTROL | VK_OEM_MINUS)
            || k == (MOD_CONTROL | VK_SUBTRACT) => -1,
        _ => 0,
    }
}

pub fn is_allowed(key: i32) -> bool {
    if key == KEY_NONE {
        return true;
    }
    if menu_zoom_direction(key) != 0 {
        return false;
    }
    let code = key & KEY_CODE_MASK;
    let mods = key & MOD_MASK;
    if code == WHEEL_UP || code == WHEEL_DOWN {
        return mods != 0 && (mods & !(MOD_CONTROL | MOD_ALT | MOD_SHIFT)) == 0;
    }
    if (key & !(KEY_CODE_MASK | MOD_CONTROL | MOD_SHIFT | MOD_ALT)) != 0
        || matches!(code, KEY_NONE | VK_CONTROL | VK_SHIFT | VK_MENU | VK_LWIN | VK_RWIN)
        || !(VK_BACK..=VK_OEM_CLEAR).contains(&code)
        || key == (MOD_ALT | VK_F4)
        || key == (MOD_ALT | VK_TAB)
        || key == (MOD_CONTROL | MOD_ALT | VK_DELETE)
    {
        return false;
    }
    (mods & (MOD_CONTROL | MOD_ALT)) != 0
        || (VK_F1..=VK_F24).contains(&code)
        || matches!(code, VK_TAB | VK_BACK | VK_DELETE)
}

pub fn validate(settings: &Settings) -> Option<String> {
    let mut assigned: HashMap<i32, &'static str> = HashMap::new();
    for item in ALL_SHORTCUTS {
        for key in keys_for(settings, item) {
            if !is_allowed(key) {
                return Some(format!(
                    "「{}」のキーは使用できません。Ctrl・Altとの組み合わせ、またはファンクションキーを指定してください。",
                    item.name
                ));
            }
            if key == KEY_NONE {
                continue;
            }
            if let Some(prev) = assigned.get(&key) {
                return Some(format!(
                    "{} が「{}」と「{}」で重複しています。",
                    label_key(key),
                    prev,
                    item.name
                ));
            }
            assigned.insert(key, item.name);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_shortcuts_valid() {
        let s = Settings::default();
        assert_eq!(validate(&s), None);
        assert_eq!(label_key(MOD_CONTROL | 'F' as i32), "Ctrl+F");
        assert_eq!(label_key(MOD_CONTROL | MOD_ALT | 'N' as i32), "Ctrl+Alt+N");
    }
}
