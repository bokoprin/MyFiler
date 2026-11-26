//! アドレスバーのパンくず表示（例: PC › C: › Windows › System32）。
//! アドレス欄（EDIT）と同じ位置に重ねて表示し、区切りごとにクリックでそのフォルダーへ移動できる。
//! 「›」をクリックするとその中のフォルダー一覧のメニュー、空いている所をクリックすると文字入力に切り替わる。
use std::cell::Cell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;
use crate::computer::{COMPUTER_NAME, COMPUTER_PATH};
use crate::winutil::to_wide;

/// パンくずでの操作。
pub enum CrumbAction {
    /// その場所へ移動
    Navigate(String),
    /// 新しいタブで開く（中クリック）
    NewTab(String),
    /// その場所の中のフォルダー一覧メニュー（表示位置はスクリーン座標）
    Children(String, POINT),
    /// 隠れている上位の場所の一覧メニュー
    Hidden(Vec<(String, String)>, POINT),
    /// 文字入力に切り替え
    Edit,
}

thread_local! {
    static HANDLER: Cell<Option<fn(HWND, CrumbAction)>> = const { Cell::new(None) };
}

/// パンくずでの操作を受け取る関数を登録する（UI スレッドで 1 回）。
pub fn set_handler(f: fn(HWND, CrumbAction)) {
    HANDLER.with(|h| h.set(Some(f)));
}

/// パスを（表示名, その場所のパス）の並びに分ける。
pub fn segments(path: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if path.is_empty() {
        return out;
    }
    if path.eq_ignore_ascii_case(COMPUTER_PATH) {
        out.push((COMPUTER_NAME.to_string(), COMPUTER_PATH.to_string()));
        return out;
    }
    let p = path.replace('/', "\\");
    let b = p.as_bytes();
    let (root_label, root_path, rest) = if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        out.push((COMPUTER_NAME.to_string(), COMPUTER_PATH.to_string()));
        let drive = format!("{}:", (b[0] as char).to_ascii_uppercase());
        let rest = p[2..].trim_start_matches('\\').to_string();
        (drive.clone(), format!("{}\\", drive), rest)
    } else if p.starts_with(r"\\") && !p.starts_with(r"\\?\") && !p.starts_with(r"\\.\") {
        let mut parts = p[2..].split('\\').filter(|s| !s.is_empty());
        let (Some(server), Some(share)) = (parts.next(), parts.next()) else {
            out.push((path.to_string(), path.to_string()));
            return out;
        };
        let rest: Vec<&str> = parts.collect();
        let root = format!(r"\\{}\{}", server, share);
        (root.clone(), root, rest.join("\\"))
    } else {
        out.push((path.to_string(), path.to_string()));
        return out;
    };
    out.push((root_label, root_path.clone()));
    let mut cur = root_path;
    for part in rest.split('\\').filter(|s| !s.is_empty()) {
        cur = crate::winutil::combine_path(&cur, part);
        out.push((part.to_string(), cur.clone()));
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Overflow,
    Label(usize),
    Chevron(usize),
    None,
}

struct Item {
    part: Part,
    rc: RECT,
}

struct State {
    font: HFONT,
    segs: Vec<(String, String)>,
    items: Vec<Item>,
    first_shown: usize,
    hover: Part,
    pressed: Part,
    tracking: bool,
}

fn state(hwnd: HWND) -> Option<&'static mut State> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut State;
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

/// パンくずのウィンドウを作る（parent の子、id はコマンド ID）。
pub fn create(parent: HWND, id: isize) -> HWND {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls = w!("MyFilerBreadcrumb");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(crumb_proc),
            hInstance: hinst.into(),
            lpszClassName: cls,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            cls,
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0, 0, 10, 10,
            parent,
            HMENU(id as *mut _),
            hinst,
            None,
        )
        .unwrap_or_default();
        let st = Box::new(State {
            font: HFONT::default(),
            segs: Vec::new(),
            items: Vec::new(),
            first_shown: 0,
            hover: Part::None,
            pressed: Part::None,
            tracking: false,
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(st) as isize);
        hwnd
    }
}

pub fn set_path(hwnd: HWND, path: &str) {
    let Some(st) = state(hwnd) else { return };
    let segs = segments(path);
    if segs != st.segs {
        st.segs = segs;
        st.hover = Part::None;
        relayout(hwnd);
        unsafe { let _ = InvalidateRect(hwnd, None, true); }
    }
}

fn text_width(hdc: HDC, s: &str) -> i32 {
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut sz = windows::Win32::Foundation::SIZE::default();
    unsafe { let _ = GetTextExtentPoint32W(hdc, &w, &mut sz); }
    sz.cx
}

const CHEVRON: &str = "›";
const OVERFLOW: &str = "«";

/// 区切りの位置を計算する。幅が足りないときは左側の区切りを「«」にまとめる。
fn relayout(hwnd: HWND) {
    let Some(st) = state(hwnd) else { return };
    let mut rc = RECT::default();
    unsafe { let _ = GetClientRect(hwnd, &mut rc); }
    let h = rc.bottom - rc.top;
    let hdc = unsafe { GetDC(hwnd) };
    let old = unsafe { SelectObject(hdc, st.font) };
    let pad = (text_width(hdc, "M") / 2).max(4);
    let chev_w = text_width(hdc, CHEVRON) + pad * 2;
    let over_w = text_width(hdc, OVERFLOW) + pad * 2;
    let label_w: Vec<i32> = st.segs.iter().map(|(l, _)| text_width(hdc, l) + pad * 2).collect();
    unsafe {
        SelectObject(hdc, old);
        ReleaseDC(hwnd, hdc);
    }
    let avail = rc.right - rc.left - pad;
    let total = |from: usize| -> i32 { (from..st.segs.len()).map(|i| label_w[i] + chev_w).sum() };
    let mut first = 0;
    while first + 1 < st.segs.len() && total(first) + if first > 0 { over_w } else { 0 } > avail {
        first += 1;
    }
    st.first_shown = first;
    st.items.clear();
    let mut x = 1;
    if first > 0 {
        st.items.push(Item { part: Part::Overflow, rc: RECT { left: x, top: 1, right: x + over_w, bottom: h - 1 } });
        x += over_w;
    }
    for i in first..st.segs.len() {
        st.items.push(Item { part: Part::Label(i), rc: RECT { left: x, top: 1, right: x + label_w[i], bottom: h - 1 } });
        x += label_w[i];
        st.items.push(Item { part: Part::Chevron(i), rc: RECT { left: x, top: 1, right: x + chev_w, bottom: h - 1 } });
        x += chev_w;
    }
}

fn hit(st: &State, x: i32, y: i32) -> Part {
    for it in &st.items {
        if x >= it.rc.left && x < it.rc.right && y >= it.rc.top && y < it.rc.bottom {
            return it.part;
        }
    }
    Part::None
}

fn fire(hwnd: HWND, act: CrumbAction) {
    if let Some(f) = HANDLER.with(|h| h.get()) {
        f(hwnd, act);
    }
}

fn below_point(hwnd: HWND, rc: RECT) -> POINT {
    let mut pt = POINT { x: rc.left, y: rc.bottom };
    unsafe { let _ = ClientToScreen(hwnd, &mut pt); }
    pt
}

fn paint(hwnd: HWND) {
    let Some(st) = state(hwnd) else { return };
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        // ちらつかないように裏で描いてから転送する
        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
        let old_bmp = SelectObject(mem, bmp);
        let bg = CreateSolidBrush(COLORREF(GetSysColor(COLOR_WINDOW)));
        FillRect(mem, &rc, bg);
        let _ = DeleteObject(bg);

        let old_font = SelectObject(mem, st.font);
        SetBkMode(mem, TRANSPARENT);
        let hot_fill = CreateSolidBrush(COLORREF(0x00FFF3E5)); // RGB(229,243,255)
        let hot_edge = CreateSolidBrush(COLORREF(0x00FFE8CC)); // RGB(204,232,255)
        let down_fill = CreateSolidBrush(COLORREF(0x00F7E4CC)); // RGB(204,228,247)
        for it in &st.items {
            let active = it.part == st.hover || (it.part == st.pressed && st.pressed != Part::None);
            if active {
                let fill = if it.part == st.pressed { down_fill } else { hot_fill };
                FillRect(mem, &it.rc, fill);
                FrameRect(mem, &it.rc, hot_edge);
            }
            let (text, color) = match it.part {
                Part::Overflow => (OVERFLOW.to_string(), COLOR_GRAYTEXT),
                Part::Label(i) => (st.segs[i].0.clone(), COLOR_WINDOWTEXT),
                Part::Chevron(_) => (CHEVRON.to_string(), COLOR_GRAYTEXT),
                Part::None => continue,
            };
            SetTextColor(mem, COLORREF(GetSysColor(color)));
            let mut w = to_wide(&text);
            w.pop();
            let mut r = it.rc;
            DrawTextW(mem, &mut w, &mut r, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
        }
        let _ = DeleteObject(hot_fill);
        let _ = DeleteObject(hot_edge);
        let _ = DeleteObject(down_fill);
        SelectObject(mem, old_font);

        let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old_bmp);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn crumb_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let x = (lp.0 & 0xFFFF) as i16 as i32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
    match msg {
        WM_PAINT => {
            paint(hwnd);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            relayout(hwnd);
            unsafe { let _ = InvalidateRect(hwnd, None, false); }
            return LRESULT(0);
        }
        WM_SETFONT => {
            if let Some(st) = state(hwnd) {
                st.font = HFONT(wp.0 as *mut _);
            }
            relayout(hwnd);
            if lp.0 != 0 {
                unsafe { let _ = InvalidateRect(hwnd, None, false); }
            }
            return LRESULT(0);
        }
        WM_GETFONT => {
            return LRESULT(state(hwnd).map(|s| s.font.0 as isize).unwrap_or(0));
        }
        WM_MOUSEMOVE => {
            if let Some(st) = state(hwnd) {
                if !st.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe { let _ = TrackMouseEvent(&mut tme); }
                    st.tracking = true;
                }
                let h = hit(st, x, y);
                if h != st.hover {
                    st.hover = h;
                    unsafe { let _ = InvalidateRect(hwnd, None, false); }
                }
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            if let Some(st) = state(hwnd) {
                st.tracking = false;
                if st.hover != Part::None {
                    st.hover = Part::None;
                    unsafe { let _ = InvalidateRect(hwnd, None, false); }
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            let Some(st) = state(hwnd) else { return LRESULT(0) };
            let h = hit(st, x, y);
            let rc = st.items.iter().find(|it| it.part == h).map(|it| it.rc).unwrap_or_default();
            match h {
                Part::None => fire(hwnd, CrumbAction::Edit),
                Part::Label(_) => {
                    // 離したときに移動する（押したまま外へ出たら取り消し）
                    st.pressed = h;
                    unsafe {
                        SetCapture(hwnd);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                Part::Chevron(i) => {
                    let path = st.segs[i].1.clone();
                    st.pressed = h;
                    unsafe { let _ = InvalidateRect(hwnd, None, false); let _ = UpdateWindow(hwnd); }
                    fire(hwnd, CrumbAction::Children(path, below_point(hwnd, rc)));
                    if let Some(st) = state(hwnd) {
                        st.pressed = Part::None;
                        st.hover = Part::None;
                    }
                    unsafe { let _ = InvalidateRect(hwnd, None, false); }
                }
                Part::Overflow => {
                    let hidden: Vec<(String, String)> = st.segs[..st.first_shown].to_vec();
                    fire(hwnd, CrumbAction::Hidden(hidden, below_point(hwnd, rc)));
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let Some(st) = state(hwnd) else { return LRESULT(0) };
            let pressed = std::mem::replace(&mut st.pressed, Part::None);
            if let Part::Label(i) = pressed {
                unsafe { let _ = ReleaseCapture(); }
                let path = st.segs[i].1.clone();
                let inside = hit(st, x, y) == pressed;
                unsafe { let _ = InvalidateRect(hwnd, None, false); }
                if inside {
                    fire(hwnd, CrumbAction::Navigate(path));
                }
            }
            return LRESULT(0);
        }
        WM_MBUTTONUP => {
            let Some(st) = state(hwnd) else { return LRESULT(0) };
            if let Part::Label(i) = hit(st, x, y) {
                let path = st.segs[i].1.clone();
                fire(hwnd, CrumbAction::NewTab(path));
            }
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut State;
            if !p.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(p));
                }
            }
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// 文字列の一覧をポップアップメニューで出し、選ばれた番号を返す。
pub fn popup_list(owner: HWND, items: &[String], pt: POINT) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        for (i, s) in items.iter().enumerate() {
            let w = to_wide(&s.replace('&', "&&"));
            // 長い一覧は画面の高さで折り返す
            let flags = if i > 0 && i % 40 == 0 { MF_STRING | MF_MENUBARBREAK } else { MF_STRING };
            let _ = AppendMenuW(hmenu, flags, i + 1, PCWSTR(w.as_ptr()));
        }
        let cmd = TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0, pt.x, pt.y, owner, None).0 as usize;
        let _ = DestroyMenu(hmenu);
        if cmd == 0 { None } else { Some(cmd - 1) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_path() {
        let s = segments(r"C:\Windows\System32");
        let labels: Vec<&str> = s.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(labels, vec!["PC", "C:", "Windows", "System32"]);
        assert_eq!(s[1].1, r"C:\");
        assert_eq!(s[3].1, r"C:\Windows\System32");
    }

    #[test]
    fn drive_root() {
        let s = segments(r"d:\");
        assert_eq!(s.len(), 2);
        assert_eq!(s[1], ("D:".to_string(), r"D:\".to_string()));
    }

    #[test]
    fn unc_path() {
        let s = segments(r"\\wsl.localhost\Ubuntu\home\user");
        let labels: Vec<&str> = s.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(labels, vec![r"\\wsl.localhost\Ubuntu", "home", "user"]);
        assert_eq!(s[2].1, r"\\wsl.localhost\Ubuntu\home\user");
    }

    #[test]
    fn computer() {
        let s = segments(COMPUTER_PATH);
        assert_eq!(s, vec![("PC".to_string(), COMPUTER_PATH.to_string())]);
    }
}
