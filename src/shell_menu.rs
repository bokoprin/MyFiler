use std::cell::RefCell;
use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    IContextMenu, IContextMenu2, IContextMenu3, IShellFolder, ILFindLastID, SHBindToParent,
    SHParseDisplayName, CMF_CANRENAME, CMF_EXTENDEDVERBS, CMF_ITEMMENU, CMF_NORMAL,
    CMIC_MASK_CONTROL_DOWN, CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN,
    CMINVOKECOMMANDINFOEX, GCS_VERBW,
};

const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, SetForegroundWindow, TrackPopupMenuEx, HMENU,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};
use crate::computer::is_computer_path;
use crate::winutil::{from_wide_slice, log_error, to_wide};

const EXTRA_BASE: u32 = 0x8000;

pub struct MenuExtra {
    pub text: String,
    pub enabled: bool,
    pub action: Option<Box<dyn FnOnce()>>,
}

impl MenuExtra {
    pub fn item<F: FnOnce() + 'static>(text: &str, enabled: bool, f: F) -> Self {
        Self { text: text.to_string(), enabled, action: Some(Box::new(f)) }
    }
    pub fn separator() -> Self {
        Self { text: "-".to_string(), enabled: true, action: None }
    }
}

thread_local! {
    static ACTIVE_CM2: RefCell<Option<IContextMenu2>> = const { RefCell::new(None) };
    static ACTIVE_CM3: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

/// メニュー表示中のサブメニュー描画メッセージを IContextMenu2/3 へ転送する。
pub fn handle_message(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        return None;
    }
    let handled3 = ACTIVE_CM3.with(|cell| {
        if let Some(cm3) = cell.borrow().as_ref() {
            let mut res = LRESULT(0);
            if unsafe { cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut res)) }.is_ok() {
                return Some(res);
            }
        }
        None
    });
    if handled3.is_some() {
        return handled3;
    }
    ACTIVE_CM2.with(|cell| {
        if let Some(cm2) = cell.borrow().as_ref() {
            if unsafe { cm2.HandleMenuMsg(msg, wparam, lparam) }.is_ok() {
                return Some(if msg == WM_INITMENUPOPUP { LRESULT(0) } else { LRESULT(1) });
            }
        }
        None
    })
}

pub fn show<F>(
    owner: HWND,
    folder: &str,
    items: &[String],
    screen_pos: POINT,
    extended: bool,
    mut extras: Vec<MenuExtra>,
    mut intercept_verb: F,
) -> bool
where
    F: FnMut(&str) -> bool,
{
    let cm = if items.is_empty() {
        get_background_menu(owner, folder)
    } else {
        get_item_menu(owner, items)
    };
    let Some(cm) = cm else { return false };

    let Ok(hmenu) = (unsafe { CreatePopupMenu() }) else { return false };
    struct MenuGuard(HMENU);
    impl Drop for MenuGuard {
        fn drop(&mut self) {
            unsafe { let _ = DestroyMenu(self.0); }
        }
    }
    let _guard = MenuGuard(hmenu);

    let mut flags = CMF_NORMAL | CMF_CANRENAME;
    if !items.is_empty() {
        flags |= CMF_ITEMMENU;
    }
    if extended {
        flags |= CMF_EXTENDEDVERBS;
    }
    if unsafe { cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, flags) }.is_err() {
        return false;
    }

    // 末尾に「MyFiler」サブメニューを追加
    if !extras.is_empty() {
        if let Ok(sub) = unsafe { CreatePopupMenu() } {
            for (i, ex) in extras.iter().enumerate() {
                if ex.text == "-" {
                    unsafe { let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null()); }
                } else {
                    let wt = to_wide(&ex.text);
                    let f = if ex.enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
                    unsafe { let _ = AppendMenuW(sub, f, (EXTRA_BASE + i as u32) as usize, PCWSTR(wt.as_ptr())); }
                }
            }
            let wtitle = to_wide("MyFiler");
            unsafe {
                let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(hmenu, MF_POPUP, sub.0 as usize, PCWSTR(wtitle.as_ptr()));
            }
        }
    }

    ACTIVE_CM2.with(|c| *c.borrow_mut() = cm.cast::<IContextMenu2>().ok());
    ACTIVE_CM3.with(|c| *c.borrow_mut() = cm.cast::<IContextMenu3>().ok());

    unsafe { let _ = SetForegroundWindow(owner); }
    let cmd = unsafe {
        TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, screen_pos.x, screen_pos.y, owner, None)
    };

    ACTIVE_CM2.with(|c| *c.borrow_mut() = None);
    ACTIVE_CM3.with(|c| *c.borrow_mut() = None);

    let cmd = cmd.0 as u32;
    if cmd == 0 {
        return true;
    }

    if cmd >= EXTRA_BASE {
        let idx = (cmd - EXTRA_BASE) as usize;
        if idx < extras.len() {
            if let Some(act) = extras[idx].action.take() {
                act();
            }
        }
        return true;
    }

    let id = cmd - 1;
    if let Some(verb) = get_verb(&cm, id) {
        if intercept_verb(&verb) {
            return true;
        }
    }

    // 「PC」はシェル上の仮想フォルダーなので、作業ディレクトリはシェルに任せる。
    let working_dir = (!folder.is_empty() && !is_computer_path(Some(folder))).then_some(folder);
    if let Err(e) = invoke_command(&cm, owner, id, screen_pos, working_dir) {
        log_error(&format!("ShellContextMenu.InvokeCommand: {}", e));
    }
    true
}

fn invoke_command(
    cm: &IContextMenu,
    owner: HWND,
    id: u32,
    screen_pos: POINT,
    working_dir: Option<&str>,
) -> windows::core::Result<()> {
    let wdir = working_dir.map(to_wide);
    let mut fmask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
        if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 {
            fmask |= CMIC_MASK_CONTROL_DOWN;
        }
        if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 {
            fmask |= CMIC_MASK_SHIFT_DOWN;
        }
    }
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: fmask,
        hwnd: owner,
        lpVerb: PCSTR(id as usize as *const u8),
        lpVerbW: PCWSTR(id as usize as *const u16),
        lpDirectoryW: wdir.as_ref().map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: screen_pos,
        ..Default::default()
    };
    unsafe { cm.InvokeCommand(&info as *const _ as *const _) }
}

/// 右クリックメニューの準備を別スレッドで先に済ませる。
/// 最初の右クリックでは、エクスプローラーの拡張（TortoiseGit・ウイルス対策・「プログラムから開く」など）の
/// DLL 読み込みと初期化に 1 秒前後かかる。ファイル・フォルダー・背景のメニューを一度作って捨てておくと、
/// DLL がプロセスに読み込まれた状態になり、最初の右クリックも速く出る。メニューは表示も実行もしない。
pub fn warm_up(file: String, folder: String) {
    let _ = std::thread::Builder::new().name("MyFiler menu warm-up".into()).spawn(move || {
        // 起動直後の一覧の読み込みと競合しないよう少し待つ。
        std::thread::sleep(std::time::Duration::from_millis(500));
        unsafe { let _ = windows::Win32::System::Ole::OleInitialize(None); }
        let menus = [
            get_item_menu(HWND::default(), std::slice::from_ref(&file)).map(|m| (m, CMF_ITEMMENU)),
            get_item_menu(HWND::default(), std::slice::from_ref(&folder)).map(|m| (m, CMF_ITEMMENU)),
            get_background_menu(HWND::default(), &folder).map(|m| (m, CMF_NORMAL)),
        ];
        for (cm, extra) in menus.into_iter().flatten() {
            if let Ok(hmenu) = unsafe { CreatePopupMenu() } {
                unsafe {
                    let _ = cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL | CMF_CANRENAME | extra);
                    let _ = DestroyMenu(hmenu);
                }
            }
        }
        unsafe { windows::Win32::System::Ole::OleUninitialize(); }
    });
}

fn get_item_menu(owner: HWND, paths: &[String]) -> Option<IContextMenu> {
    let mut pidls = Vec::with_capacity(paths.len());
    for p in paths {
        let w = to_wide(p);
        let mut pidl = std::ptr::null_mut();
        if unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) }.is_err() || pidl.is_null() {
            for ptr in pidls {
                unsafe { CoTaskMemFree(Some(ptr as *const _)); }
            }
            return None;
        }
        pidls.push(pidl);
    }

    let mut result = None;
    unsafe {
        if let Ok(parent) = SHBindToParent::<IShellFolder>(pidls[0], None) {
            let children: Vec<*const windows::Win32::UI::Shell::Common::ITEMIDLIST> = pidls
                .iter()
                .map(|&p| ILFindLastID(p) as *const _)
                .collect();
            if let Ok(cm) = parent.GetUIObjectOf::<_, IContextMenu>(owner, &children, None) {
                result = Some(cm);
            }
        }
        for ptr in pidls {
            CoTaskMemFree(Some(ptr as *const _));
        }
    }
    result
}

fn get_background_menu(owner: HWND, folder: &str) -> Option<IContextMenu> {
    let w = to_wide(folder);
    let mut pidl = std::ptr::null_mut();
    if unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) }.is_err() || pidl.is_null() {
        return None;
    }
    let mut result = None;
    unsafe {
        let mut last = std::ptr::null_mut();
        if let Ok(parent) = SHBindToParent::<IShellFolder>(pidl, Some(&mut last)) {
            if let Ok(sf) = parent.BindToObject::<_, IShellFolder>(last, None) {
                if let Ok(cm) = sf.CreateViewObject::<_, IContextMenu>(owner) {
                    result = Some(cm);
                }
            }
        }
        CoTaskMemFree(Some(pidl as *const _));
    }
    result
}

fn get_verb(cm: &IContextMenu, id: u32) -> Option<String> {
    let mut buf = [0u16; 256];
    let hr = unsafe {
        cm.GetCommandString(id as usize, GCS_VERBW, None, windows::core::PSTR(buf.as_mut_ptr() as *mut u8), 256)
    };
    if hr.is_ok() {
        let s = from_wide_slice(&buf);
        if !s.is_empty() { return Some(s); }
    }
    None
}
