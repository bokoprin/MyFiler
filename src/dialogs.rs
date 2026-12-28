use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_BTNFACE, HFONT};
const EM_SETSEL: u32 = 0x00B1;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{
    ChooseColorW, GetOpenFileNameW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW,
    OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetKeyState, SetFocus, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::file_ops::msg_box;
use crate::settings::Settings;
use crate::shortcuts::{self, ALL_SHORTCUTS, KEY_NONE, MOD_ALT, MOD_CONTROL, MOD_SHIFT, WHEEL_DOWN, WHEEL_UP};
use crate::ui_helpers::{create_ui_font, delete_font, get_window_text, scale_dpi, set_font, set_window_text, window_dpi};
use crate::winutil::{from_wide_slice, to_wide};

pub fn choose_tab_color(owner: HWND, current: u32) -> Option<u32> {
    let mut custom_colors = [COLORREF(0x00FFFFFF); 16];
    let mut options = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: COLORREF(current),
        lpCustColors: custom_colors.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    unsafe { ChooseColorW(&mut options) }.as_bool().then_some(options.rgbResult.0)
}

// ================= 名前入力ダイアログ =================

struct InputState {
    edit: HWND,
    font: HFONT,
    result: Option<String>,
    done: bool,
}

const ID_INPUT_EDIT: i32 = 101;
const ID_OK: i32 = 1;
const ID_CANCEL: i32 = 2;

static INPUT_CLASS_REG: OnceLock<()> = OnceLock::new();

/// 同名のファイルがあるときに、上書き・スキップ・中止を尋ねる。2 つ目は「以降もすべて同じ」。
pub fn ask_overwrite(owner: HWND, c: &crate::remote::ops::Conflict) -> (crate::remote::ops::Choice, bool) {
    use crate::remote::ops::Choice;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::UI::Controls::{
        TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW, TDF_SIZE_TO_CONTENT,
    };
    type TaskDialogIndirect = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut i32) -> i32;
    const OVERWRITE: i32 = 101;
    const SKIP: i32 = 102;

    let describe = |(size, time): (u64, u64)| {
        let mut s = String::new();
        crate::winutil::write_filetime_local(&mut s, time);
        format!("{}　{}", s, crate::format::format_size(size))
    };
    let head = format!("「{}」は既にあります", c.name);
    let body = format!("場所: {}\n\n新しいファイル: {}\n既にあるファイル: {}\n\n上書きすると、元に戻せません。", c.folder, describe(c.new), describe(c.old));
    // 新しい comctl32 はマニフェストのある exe でしか使えないので、実行時に探す
    let proc = unsafe {
        LoadLibraryW(windows::core::w!("comctl32.dll")).ok().and_then(|m| GetProcAddress(m, windows::core::s!("TaskDialogIndirect")))
    };
    let Some(proc) = proc else {
        let text = format!("{}\n\n{}\n\nはい: 上書き　いいえ: スキップ　キャンセル: 中止", head, body);
        let (w, t) = (to_wide(&text), to_wide("MyFiler"));
        let r = unsafe { MessageBoxW(owner, PCWSTR(w.as_ptr()), PCWSTR(t.as_ptr()), MB_YESNOCANCEL | MB_ICONWARNING | MB_DEFBUTTON2) };
        return (match r { IDYES => Choice::Overwrite, IDNO => Choice::Skip, _ => Choice::Cancel }, false);
    };
    let proc: TaskDialogIndirect = unsafe { std::mem::transmute(proc) };
    let texts = ["MyFiler", &head, &body, "以降の同名ファイルも、すべて同じようにする", "上書き", "スキップ", "中止"].map(to_wide);
    let p = |i: usize| PCWSTR(texts[i].as_ptr());
    let buttons = [
        TASKDIALOG_BUTTON { nButtonID: OVERWRITE, pszButtonText: p(4) },
        TASKDIALOG_BUTTON { nButtonID: SKIP, pszButtonText: p(5) },
        TASKDIALOG_BUTTON { nButtonID: IDCANCEL.0, pszButtonText: p(6) },
    ];
    let cfg = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW | TDF_SIZE_TO_CONTENT,
        pszWindowTitle: p(0),
        pszMainInstruction: p(1),
        pszContent: p(2),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: SKIP,
        pszVerificationText: p(3),
        ..Default::default()
    };
    let (mut button, mut all) = (0, 0);
    unsafe { proc(&cfg, &mut button, std::ptr::null_mut(), &mut all) };
    let choice = match button {
        OVERWRITE => Choice::Overwrite,
        SKIP => Choice::Skip,
        _ => Choice::Cancel,
    };
    (choice, all != 0)
}

pub fn show_input_dialog(owner: HWND, title: &str, prompt: &str, initial: &str) -> Option<String> {
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let cls = to_wide("MyFilerInputDlg");
    INPUT_CLASS_REG.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(input_dlg_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH((COLOR_BTNFACE.0 + 1) as *mut _),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });

    let dpi = window_dpi(owner);
    let w = scale_dpi(420, dpi);
    let h = scale_dpi(145, dpi);
    let mut orc = RECT::default();
    unsafe { let _ = GetWindowRect(owner, &mut orc); }
    let x = orc.left + (orc.right - orc.left - w) / 2;
    let y = orc.top + (orc.bottom - orc.top - h) / 2;

    let state = Box::new(RefCell::new(InputState {
        edit: HWND::default(),
        font: create_ui_font(dpi, 100),
        result: None,
        done: false,
    }));
    let state_ptr = &*state as *const RefCell<InputState>;

    let wtitle = to_wide(title);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(cls.as_ptr()),
            PCWSTR(wtitle.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            x, y, w, h,
            owner,
            None,
            hinst,
            Some(state_ptr as *const _),
        )
        .unwrap_or_default()
    };
    if hwnd.is_invalid() {
        delete_font(&mut state.borrow_mut().font);
        return None;
    }

    let pad = scale_dpi(12, dpi);
    let inner_w = scale_dpi(380, dpi);
    let wstatic = to_wide("STATIC");
    let wedit = to_wide("EDIT");
    let wbtn = to_wide("BUTTON");
    let wprompt = to_wide(prompt);
    let winit = to_wide(initial);
    let wok = to_wide("OK");
    let wcancel = to_wide("キャンセル");

    unsafe {
        let font = state.borrow().font;
        let lbl = CreateWindowExW(
            WINDOW_EX_STYLE(0), PCWSTR(wstatic.as_ptr()), PCWSTR(wprompt.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            pad, pad, inner_w, scale_dpi(20, dpi), hwnd, None, hinst, None,
        ).unwrap_or_default();
        set_font(lbl, font, false);

        let edit = CreateWindowExW(
            WS_EX_CLIENTEDGE, PCWSTR(wedit.as_ptr()), PCWSTR(winit.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            pad, scale_dpi(36, dpi), inner_w, scale_dpi(26, dpi),
            hwnd, HMENU(ID_INPUT_EDIT as isize as *mut _), hinst, None,
        ).unwrap_or_default();
        set_font(edit, font, false);
        state.borrow_mut().edit = edit;

        let bw = scale_dpi(84, dpi);
        let bh = scale_dpi(28, dpi);
        let by = scale_dpi(72, dpi);
        let btn_ok = CreateWindowExW(
            WINDOW_EX_STYLE(0), PCWSTR(wbtn.as_ptr()), PCWSTR(wok.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            pad + inner_w - bw * 2 - scale_dpi(8, dpi), by, bw, bh,
            hwnd, HMENU(ID_OK as isize as *mut _), hinst, None,
        ).unwrap_or_default();
        set_font(btn_ok, font, false);

        let btn_cancel = CreateWindowExW(
            WINDOW_EX_STYLE(0), PCWSTR(wbtn.as_ptr()), PCWSTR(wcancel.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            pad + inner_w - bw, by, bw, bh,
            hwnd, HMENU(ID_CANCEL as isize as *mut _), hinst, None,
        ).unwrap_or_default();
        set_font(btn_cancel, font, false);

        let _ = EnableWindow(owner, false);
        let _ = SetFocus(edit);
        let sel_end = initial.rfind('.').filter(|&i| i > 0).map(|i| initial[..i].encode_utf16().count()).unwrap_or(initial.encode_utf16().count());
        SendMessageW(edit, EM_SETSEL, WPARAM(0), LPARAM(sel_end as isize));

        let mut msg = MSG::default();
        while !state.borrow().done {
            let has_msg = GetMessageW(&mut msg, None, 0, 0).as_bool();
            if !has_msg {
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            if msg.message == WM_KEYDOWN {
                if msg.wParam.0 == 0x0D {
                    let _ = SendMessageW(hwnd, WM_COMMAND, WPARAM(ID_OK as usize), LPARAM(0));
                    continue;
                } else if msg.wParam.0 == 0x1B {
                    let _ = SendMessageW(hwnd, WM_COMMAND, WPARAM(ID_CANCEL as usize), LPARAM(0));
                    continue;
                }
            }
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let _ = EnableWindow(owner, true);
        let _ = DestroyWindow(hwnd);
        let _ = SetForegroundWindow(owner);
    }

    let mut st = state.borrow_mut();
    delete_font(&mut st.font);
    st.result.take()
}

unsafe extern "system" fn input_dlg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize); }
        return LRESULT(1);
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<InputState>;
    if !ptr.is_null() {
        let cell = unsafe { &*ptr };
        if let Ok(mut st) = cell.try_borrow_mut() {
            match msg {
                WM_COMMAND => {
                    let id = (wparam.0 & 0xFFFF) as i32;
                    if id == ID_OK {
                        st.result = Some(get_window_text(st.edit));
                        st.done = true;
                        return LRESULT(0);
                    } else if id == ID_CANCEL {
                        st.result = None;
                        st.done = true;
                        return LRESULT(0);
                    }
                }
                WM_CLOSE => {
                    st.result = None;
                    st.done = true;
                    return LRESULT(0);
                }
                _ => {}
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

// ================= ショートカットキー設定ダイアログ =================

pub struct ShortcutDialogResult {
    pub bindings: HashMap<String, Vec<i32>>,
    pub everything_path: String,
    pub neovim_path: String,
}

const ID_SC_LIST: i32 = 201;
const ID_SC_KEYS: i32 = 202;
const ID_SC_CAPTURE: i32 = 203;
const ID_SC_ADD: i32 = 204;
const ID_SC_REMOVE: i32 = 205;
const ID_SC_CLEAR: i32 = 206;
const ID_SC_RESET: i32 = 207;
const ID_SC_EVERYTHING: i32 = 208;
const ID_SC_BROWSE_EV: i32 = 209;
const ID_SC_NEOVIM: i32 = 210;
const ID_SC_BROWSE_NV: i32 = 211;
const ID_SC_OK: i32 = 212;
const ID_SC_CANCEL: i32 = 213;

struct ShortcutDlgState {
    font: HFONT,
    lb_actions: HWND,
    lb_keys: HWND,
    ed_capture: HWND,
    ed_everything: HWND,
    ed_neovim: HWND,
    bindings: HashMap<String, Vec<i32>>,
    captured_key: i32,
    selected_idx: usize,
    ok: bool,
    done: bool,
}

static SC_CLASS_REG: OnceLock<()> = OnceLock::new();

pub fn show_shortcut_dialog(owner: HWND, settings: &Settings) -> Option<ShortcutDialogResult> {
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let cls = to_wide("MyFilerShortcutDlg");
    SC_CLASS_REG.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(sc_dlg_proc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH((COLOR_BTNFACE.0 + 1) as *mut _),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });

    let dpi = window_dpi(owner);
    let w = scale_dpi(660, dpi);
    let h = scale_dpi(540, dpi);
    let mut orc = RECT::default();
    unsafe { let _ = GetWindowRect(owner, &mut orc); }
    let x = orc.left + (orc.right - orc.left - w) / 2;
    let y = orc.top + (orc.bottom - orc.top - h) / 2;

    let state = Box::new(RefCell::new(ShortcutDlgState {
        font: create_ui_font(dpi, 100),
        lb_actions: HWND::default(),
        lb_keys: HWND::default(),
        ed_capture: HWND::default(),
        ed_everything: HWND::default(),
        ed_neovim: HWND::default(),
        bindings: settings.shortcut_keys.clone(),
        captured_key: KEY_NONE,
        selected_idx: 0,
        ok: false,
        done: false,
    }));
    let state_ptr = &*state as *const RefCell<ShortcutDlgState>;
    let wtitle = to_wide("ショートカットキーの設定");

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(cls.as_ptr()),
            PCWSTR(wtitle.as_ptr()),
            WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            x, y, w, h,
            owner, None, hinst, Some(state_ptr as *const _),
        )
        .unwrap_or_default()
    };
    if hwnd.is_invalid() {
        delete_font(&mut state.borrow_mut().font);
        return None;
    }

    let pad = scale_dpi(12, dpi);
    let wstatic = to_wide("STATIC");
    let wlistbox = to_wide("LISTBOX");
    let wedit = to_wide("EDIT");
    let wbtn = to_wide("BUTTON");

    unsafe {
        let font = state.borrow().font;
        let mk = |cls_w: &[u16], text: &str, ex: WINDOW_EX_STYLE, style: WINDOW_STYLE, cx, cy, cw, ch, id: i32| -> HWND {
            let wt = to_wide(text);
            let h = CreateWindowExW(
                ex, PCWSTR(cls_w.as_ptr()), PCWSTR(wt.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                cx, cy, cw, ch, hwnd,
                if id > 0 { HMENU(id as isize as *mut _) } else { HMENU::default() },
                hinst, None,
            ).unwrap_or_default();
            set_font(h, font, false);
            h
        };

        let left_w = scale_dpi(310, dpi);
        let right_x = pad + left_w + scale_dpi(12, dpi);
        let right_w = scale_dpi(300, dpi);

        mk(&wstatic, "機能一覧:", WINDOW_EX_STYLE(0), WINDOW_STYLE(0), pad, pad, left_w, scale_dpi(20, dpi), 0);
        let lb_actions = mk(
            &wlistbox, "", WS_EX_CLIENTEDGE,
            WS_VSCROLL | WS_TABSTOP | WINDOW_STYLE((LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32),
            pad, scale_dpi(34, dpi), left_w, scale_dpi(310, dpi), ID_SC_LIST,
        );

        mk(&wstatic, "割り当て済みのキー:", WINDOW_EX_STYLE(0), WINDOW_STYLE(0), right_x, pad, right_w, scale_dpi(20, dpi), 0);
        let lb_keys = mk(
            &wlistbox, "", WS_EX_CLIENTEDGE,
            WS_VSCROLL | WS_TABSTOP | WINDOW_STYLE((LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32),
            right_x, scale_dpi(34, dpi), right_w, scale_dpi(120, dpi), ID_SC_KEYS,
        );

        mk(&wstatic, "新しいキー（押す／Ctrl+ホイール）:", WINDOW_EX_STYLE(0), WINDOW_STYLE(0), right_x, scale_dpi(164, dpi), right_w, scale_dpi(20, dpi), 0);
        let ed_capture = mk(
            &wedit, "", WS_EX_CLIENTEDGE,
            WS_TABSTOP | WINDOW_STYLE((ES_READONLY | ES_AUTOHSCROLL) as u32),
            right_x, scale_dpi(186, dpi), right_w, scale_dpi(26, dpi), ID_SC_CAPTURE,
        );
        let cue = to_wide("ここをクリックしてキーを押す／Ctrl+ホイール");
        SendMessageW(
            ed_capture,
            windows::Win32::UI::Controls::EM_SETCUEBANNER,
            WPARAM(1),
            LPARAM(cue.as_ptr() as isize),
        );

        let bh = scale_dpi(28, dpi);
        mk(&wbtn, "追加", WINDOW_EX_STYLE(0), WS_TABSTOP, right_x, scale_dpi(220, dpi), scale_dpi(90, dpi), bh, ID_SC_ADD);
        mk(&wbtn, "選択を削除", WINDOW_EX_STYLE(0), WS_TABSTOP, right_x + scale_dpi(98, dpi), scale_dpi(220, dpi), scale_dpi(100, dpi), bh, ID_SC_REMOVE);
        mk(&wbtn, "すべて解除", WINDOW_EX_STYLE(0), WS_TABSTOP, right_x, scale_dpi(256, dpi), scale_dpi(140, dpi), bh, ID_SC_CLEAR);
        mk(&wbtn, "すべて初期値に戻す", WINDOW_EX_STYLE(0), WS_TABSTOP, right_x, scale_dpi(292, dpi), scale_dpi(160, dpi), bh, ID_SC_RESET);

        let ey = scale_dpi(358, dpi);
        mk(&wstatic, "Everything.exe（空欄で自動検出）:", WINDOW_EX_STYLE(0), WINDOW_STYLE(0), pad, ey, scale_dpi(260, dpi), scale_dpi(20, dpi), 0);
        let ed_everything = mk(&wedit, &settings.everything_path, WS_EX_CLIENTEDGE, WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32), pad, ey + scale_dpi(22, dpi), scale_dpi(540, dpi), scale_dpi(24, dpi), ID_SC_EVERYTHING);
        mk(&wbtn, "参照...", WINDOW_EX_STYLE(0), WS_TABSTOP, pad + scale_dpi(548, dpi), ey + scale_dpi(21, dpi), scale_dpi(74, dpi), scale_dpi(26, dpi), ID_SC_BROWSE_EV);

        let ny = scale_dpi(412, dpi);
        mk(&wstatic, "nvim.exe（空欄で自動検出）:", WINDOW_EX_STYLE(0), WINDOW_STYLE(0), pad, ny, scale_dpi(260, dpi), scale_dpi(20, dpi), 0);
        let ed_neovim = mk(&wedit, &settings.neovim_path, WS_EX_CLIENTEDGE, WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32), pad, ny + scale_dpi(22, dpi), scale_dpi(540, dpi), scale_dpi(24, dpi), ID_SC_NEOVIM);
        mk(&wbtn, "参照...", WINDOW_EX_STYLE(0), WS_TABSTOP, pad + scale_dpi(548, dpi), ny + scale_dpi(21, dpi), scale_dpi(74, dpi), scale_dpi(26, dpi), ID_SC_BROWSE_NV);

        let by = scale_dpi(466, dpi);
        mk(&wbtn, "OK", WINDOW_EX_STYLE(0), WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32), pad + scale_dpi(446, dpi), by, scale_dpi(84, dpi), bh, ID_SC_OK);
        mk(&wbtn, "キャンセル", WINDOW_EX_STYLE(0), WS_TABSTOP, pad + scale_dpi(538, dpi), by, scale_dpi(84, dpi), bh, ID_SC_CANCEL);

        {
            let mut st = state.borrow_mut();
            st.lb_actions = lb_actions;
            st.lb_keys = lb_keys;
            st.ed_capture = ed_capture;
            st.ed_everything = ed_everything;
            st.ed_neovim = ed_neovim;
            refresh_action_list(&st);
            SendMessageW(lb_actions, LB_SETCURSEL, WPARAM(0), LPARAM(0));
            refresh_key_list(&st);
        }

        let _ = EnableWindow(owner, false);
        let mut msg = MSG::default();
        while !state.borrow().done {
            let has_msg = GetMessageW(&mut msg, None, 0, 0).as_bool();
            if !has_msg {
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            let focused = windows::Win32::UI::Input::KeyboardAndMouse::GetFocus();
            let capture_focused = focused == ed_capture;
            if capture_focused && (msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN) {
                let vk = msg.wParam.0 as i32;
                let mut mods = 0i32;
                if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 { mods |= MOD_CONTROL; }
                if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 { mods |= MOD_SHIFT; }
                if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 { mods |= MOD_ALT; }
                let key = vk | mods;
                let is_mod_only = matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C);
                if vk != 0x1B && !is_mod_only {
                    if shortcuts::is_allowed(key) {
                        state.borrow_mut().captured_key = key;
                        set_window_text(ed_capture, &shortcuts::label_key(key));
                    } else {
                        state.borrow_mut().captured_key = KEY_NONE;
                        let hint = if shortcuts::zoom_direction(key) != 0 {
                            "Ctrl+＋/－ は文字の拡大縮小専用です"
                        } else {
                            "Ctrl / Alt / F1〜F24 等を指定してください"
                        };
                        set_window_text(ed_capture, hint);
                    }
                    continue;
                }
            } else if (capture_focused || msg.hwnd == ed_capture) && msg.message == WM_MOUSEWHEEL {
                let delta = ((msg.wParam.0 >> 16) as u16) as i16;
                let mk_bits = (msg.wParam.0 & 0xFFFF) as u32;
                let mut mods = 0i32;
                if (mk_bits & 0x0008) != 0 || (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 { mods |= MOD_CONTROL; }
                if (mk_bits & 0x0004) != 0 || (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 { mods |= MOD_SHIFT; }
                if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 { mods |= MOD_ALT; }
                let key = (if delta > 0 { WHEEL_UP } else { WHEEL_DOWN }) | mods;
                if shortcuts::is_allowed(key) {
                    state.borrow_mut().captured_key = key;
                    set_window_text(ed_capture, &shortcuts::label_key(key));
                    continue;
                } else {
                    state.borrow_mut().captured_key = KEY_NONE;
                    set_window_text(ed_capture, "ホイールは Ctrl 等の修飾キーと一緒に回してください");
                    continue;
                }
            }
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let _ = EnableWindow(owner, true);
        let res = {
            let st = state.borrow();
            if st.ok {
                Some(ShortcutDialogResult {
                    bindings: st.bindings.clone(),
                    everything_path: get_window_text(st.ed_everything).trim().to_string(),
                    neovim_path: get_window_text(st.ed_neovim).trim().to_string(),
                })
            } else {
                None
            }
        };
        let _ = DestroyWindow(hwnd);
        let _ = SetForegroundWindow(owner);
        delete_font(&mut state.borrow_mut().font);
        res
    }
}

fn try_add_captured(st: &mut ShortcutDlgState) -> bool {
    if st.captured_key == KEY_NONE {
        return false;
    }
    let def = &ALL_SHORTCUTS[st.selected_idx];
    let mut list = current_keys(st, st.selected_idx);
    if !list.contains(&st.captured_key) {
        list.push(st.captured_key);
        st.bindings.insert(def.id.to_string(), list);
        refresh_action_list(st);
        refresh_key_list(st);
    }
    st.captured_key = KEY_NONE;
    set_window_text(st.ed_capture, "");
    true
}

fn current_keys(st: &ShortcutDlgState, idx: usize) -> Vec<i32> {
    let def = &ALL_SHORTCUTS[idx];
    let tmp = Settings { shortcut_keys: st.bindings.clone(), ..Settings::default() };
    shortcuts::keys_for(&tmp, def)
}

fn refresh_action_list(st: &ShortcutDlgState) {
    let tmp = Settings { shortcut_keys: st.bindings.clone(), ..Settings::default() };
    unsafe {
        SendMessageW(st.lb_actions, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for def in ALL_SHORTCUTS {
            let lbl = shortcuts::label_id(&tmp, def.id);
            let line = if lbl.is_empty() {
                format!("{}{}", def.name, if def.list_only { "（一覧上）" } else { "" })
            } else {
                format!("{}{}  [{}]", def.name, if def.list_only { "（一覧上）" } else { "" }, lbl)
            };
            let w = to_wide(&line);
            SendMessageW(st.lb_actions, LB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
        }
        SendMessageW(st.lb_actions, LB_SETCURSEL, WPARAM(st.selected_idx), LPARAM(0));
    }
}

fn refresh_key_list(st: &ShortcutDlgState) {
    let keys = current_keys(st, st.selected_idx);
    unsafe {
        SendMessageW(st.lb_keys, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for k in keys {
            let w = to_wide(&shortcuts::label_key(k));
            SendMessageW(st.lb_keys, LB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
        }
    }
}

fn browse_exe(owner: HWND, filter_label: &str) -> Option<String> {
    let mut file_buf = [0u16; 1024];
    let mut filter: Vec<u16> = Vec::new();
    filter.extend(filter_label.encode_utf16());
    filter.push(0);
    filter.extend("*.exe".encode_utf16());
    filter.push(0);
    filter.extend("すべてのファイル (*.*)".encode_utf16());
    filter.push(0);
    filter.extend("*.*".encode_utf16());
    filter.push(0);
    filter.push(0);

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        let s = from_wide_slice(&file_buf);
        if !s.is_empty() { return Some(s); }
    }
    None
}

unsafe extern "system" fn sc_dlg_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize); }
        return LRESULT(1);
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<ShortcutDlgState>;
    if !ptr.is_null() {
        let cell = unsafe { &*ptr };
        match msg {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                enum ModalAction {
                    None,
                    BrowseEverything(HWND),
                    BrowseNeovim(HWND),
                    ShowError(String),
                }
                let modal = {
                    let Ok(mut st) = cell.try_borrow_mut() else { return LRESULT(0) };
                    match id {
                        ID_SC_LIST if code == LBN_SELCHANGE => {
                            let sel = unsafe { SendMessageW(st.lb_actions, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                            if sel >= 0 && (sel as usize) < ALL_SHORTCUTS.len() {
                                st.selected_idx = sel as usize;
                                refresh_key_list(&st);
                            }
                            ModalAction::None
                        }
                        ID_SC_ADD => {
                            if !try_add_captured(&mut st) {
                                unsafe { let _ = SetFocus(st.ed_capture); }
                            }
                            ModalAction::None
                        }
                        ID_SC_REMOVE => {
                            let ksel = unsafe { SendMessageW(st.lb_keys, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                            let mut list = current_keys(&st, st.selected_idx);
                            if ksel >= 0 && (ksel as usize) < list.len() {
                                list.remove(ksel as usize);
                                let key_id = ALL_SHORTCUTS[st.selected_idx].id.to_string();
                                st.bindings.insert(key_id, list);
                                refresh_action_list(&st);
                                refresh_key_list(&st);
                            }
                            ModalAction::None
                        }
                        ID_SC_CLEAR => {
                            let key_id = ALL_SHORTCUTS[st.selected_idx].id.to_string();
                            st.bindings.insert(key_id, Vec::new());
                            refresh_action_list(&st);
                            refresh_key_list(&st);
                            ModalAction::None
                        }
                        ID_SC_RESET => {
                            st.bindings.clear();
                            refresh_action_list(&st);
                            refresh_key_list(&st);
                            ModalAction::None
                        }
                        ID_SC_BROWSE_EV => ModalAction::BrowseEverything(st.ed_everything),
                        ID_SC_BROWSE_NV => ModalAction::BrowseNeovim(st.ed_neovim),
                        ID_SC_OK => {
                            let _ = try_add_captured(&mut st);
                            let tmp = Settings { shortcut_keys: st.bindings.clone(), ..Settings::default() };
                            if let Some(err) = shortcuts::validate(&tmp) {
                                ModalAction::ShowError(err)
                            } else {
                                st.ok = true;
                                st.done = true;
                                ModalAction::None
                            }
                        }
                        ID_SC_CANCEL => {
                            st.ok = false;
                            st.done = true;
                            ModalAction::None
                        }
                        _ => ModalAction::None,
                    }
                };
                match modal {
                    ModalAction::None => {}
                    ModalAction::BrowseEverything(ed) => {
                        if let Some(p) = browse_exe(hwnd, "Everything (Everything.exe)") {
                            set_window_text(ed, &p);
                        }
                    }
                    ModalAction::BrowseNeovim(ed) => {
                        if let Some(p) = browse_exe(hwnd, "Neovim (nvim.exe)") {
                            set_window_text(ed, &p);
                        }
                    }
                    ModalAction::ShowError(err) => {
                        msg_box(hwnd, &err, "ショートカットキーの設定", MB_OK | MB_ICONWARNING);
                    }
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.ok = false;
                    st.done = true;
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

pub fn show_help_dialog(owner: HWND, settings: &Settings) {
    let mut lines: Vec<String> = ALL_SHORTCUTS
        .iter()
        .map(|x| {
            format!(
                "{:<22} {}{}",
                shortcuts::label_id(settings, x.id),
                x.name,
                if x.list_only { "（一覧上）" } else { "" }
            )
        })
        .collect();
    lines.push("Ctrl+＋                文字を拡大".into());
    lines.push("Ctrl+－                文字を縮小".into());
    let text = format!(
        "{}\n\nEnter / ダブルクリック：開く\nフォルダーを中クリック：新しいタブ\nタブを中クリック：閉じる\n\nキーの変更：オプション → ショートカットキーの設定",
        lines.join("\n")
    );
    msg_box(owner, &text, "キー操作一覧", MB_OK);
}
