//! フォルダーツリーの「固定表示」（エディターのスティッキースクロールと同じもの）。
//! スクロールして親フォルダーが見えなくなったら、ツリーの上端に親フォルダーの並び
//! （例: PC → C: → Users → 自分）を重ねて表示し、今見ている所が何の中かを分かるようにする。
//! ツリーの兄弟ウィンドウとして上に重ね、ツリーが描き直されるたびに内容を更新する。
use std::cell::RefCell;
use std::rc::Rc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

struct State {
    tree: HWND,
    overlay: HWND,
    headers: Vec<isize>,
    first_visible: isize,
    on_click: Rc<dyn Fn(isize)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

const SUBCLASS_ID: usize = 0x5354_4b59; // "STKY"

fn send(tree: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    unsafe { SendMessageW(tree, msg, WPARAM(wp), LPARAM(lp)).0 }
}

/// ツリーに固定表示を付ける。on_click は固定表示の行をクリックしたときに、その行の項目で呼ばれる。
pub fn attach(tree: HWND, on_click: Rc<dyn Fn(isize)>) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls = w!("MyFilerTreeSticky");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: hinst.into(),
            lpszClassName: cls,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let parent = GetParent(tree).unwrap_or_default();
        // ツリーが固定表示の下まで描かないようにする（スクロール時に上書きされないように）。
        let style = GetWindowLongPtrW(tree, GWL_STYLE);
        SetWindowLongPtrW(tree, GWL_STYLE, style | WS_CLIPSIBLINGS.0 as isize);
        let overlay = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            cls,
            PCWSTR::null(),
            WS_CHILD | WS_CLIPSIBLINGS,
            0, 0, 0, 0,
            parent,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();
        STATE.with(|s| {
            *s.borrow_mut() = Some(State { tree, overlay, headers: Vec::new(), first_visible: 0, on_click });
        });
        let _ = SetWindowSubclass(tree, Some(tree_subclass), SUBCLASS_ID, 0);
    }
}

/// 表示中の先頭行から k 行下の項目（無ければ 0）。
fn visible_row(tree: HWND, first: isize, k: usize) -> isize {
    let mut it = first;
    for _ in 0..k {
        if it == 0 { break; }
        it = send(tree, TVM_GETNEXTITEM, TVGN_NEXTVISIBLE as usize, it);
    }
    it
}

/// 項目の親の並び（根に近い順、項目自身は含まない）。
fn ancestors(tree: HWND, item: isize) -> Vec<isize> {
    let mut out = Vec::new();
    let mut it = send(tree, TVM_GETNEXTITEM, TVGN_PARENT as usize, item);
    while it != 0 {
        out.push(it);
        it = send(tree, TVM_GETNEXTITEM, TVGN_PARENT as usize, it);
    }
    out.reverse();
    out
}

/// 固定表示する行。固定表示に隠れる行の分だけ下の項目の親を使う（隠れた先頭行の親ではなく、
/// 固定表示のすぐ下に見えている項目の親を出すため）。
fn compute_headers(tree: HWND, first: isize) -> Vec<isize> {
    if first == 0 {
        return Vec::new();
    }
    let item_h = send(tree, TVM_GETITEMHEIGHT, 0, 0).max(1);
    let mut rc = RECT::default();
    unsafe { let _ = GetClientRect(tree, &mut rc); }
    // ツリーの高さの半分までにする（それ以上は深い側＝近い親を優先して残す）。
    let max_rows = (((rc.bottom - rc.top) as isize / item_h) / 2).max(0) as usize;
    let mut headers = ancestors(tree, first);
    for _ in 0..4 {
        let below = visible_row(tree, first, headers.len().min(max_rows));
        if below == 0 { break; }
        let next = ancestors(tree, below);
        if next == headers { break; }
        headers = next;
    }
    if headers.len() > max_rows {
        headers.drain(..headers.len() - max_rows);
    }
    headers
}

/// ツリーの状態に合わせて固定表示の位置と内容を更新する。
fn refresh() {
    let update = STATE.with(|s| {
        // ツリーへの問い合わせ中に再入したときは何もしない。
        let Ok(mut s) = s.try_borrow_mut() else { return None };
        let st = s.as_mut()?;
        let tree = st.tree;
        let visible = unsafe { IsWindowVisible(tree) }.as_bool();
        let first = if visible { send(tree, TVM_GETNEXTITEM, TVGN_FIRSTVISIBLE as usize, 0) } else { 0 };
        let headers = if visible { compute_headers(tree, first) } else { Vec::new() };
        let changed = headers != st.headers || first != st.first_visible;
        st.headers = headers;
        st.first_visible = first;
        Some((tree, st.overlay, st.headers.len(), changed))
    });
    let Some((tree, overlay, rows, changed)) = update else { return };
    unsafe {
        if rows == 0 {
            if IsWindowVisible(overlay).as_bool() {
                let _ = ShowWindow(overlay, SW_HIDE);
            }
            return;
        }
        let item_h = send(tree, TVM_GETITEMHEIGHT, 0, 0) as i32;
        let mut rc = RECT::default();
        let _ = GetClientRect(tree, &mut rc);
        let mut pt = POINT { x: 0, y: 0 };
        let _ = ClientToScreen(tree, &mut pt);
        let parent = GetParent(tree).unwrap_or_default();
        let _ = ScreenToClient(parent, &mut pt);
        let h = item_h * rows as i32 + 1;
        let _ = SetWindowPos(overlay, HWND_TOP, pt.x, pt.y, rc.right - rc.left, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        if changed {
            let _ = InvalidateRect(overlay, None, false);
        }
    }
}

unsafe extern "system" fn tree_subclass(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    let r = unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
    match msg {
        // 描き直し・移動・表示切替のたびに更新する（スクロール・展開・文字サイズ変更はどれも描き直しを伴う）。
        WM_PAINT | WM_WINDOWPOSCHANGED | WM_SHOWWINDOW | WM_SETFONT => refresh(),
        _ => {}
    }
    r
}

fn sys_color(i: SYS_COLOR_INDEX) -> COLORREF {
    COLORREF(unsafe { GetSysColor(i) })
}

fn paint(overlay: HWND) {
    let Some((tree, headers)) = STATE.with(|s| s.try_borrow().ok()?.as_ref().map(|st| (st.tree, st.headers.clone()))) else { return };
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(overlay, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(overlay, &mut rc);

        let bk = send(tree, TVM_GETBKCOLOR, 0, 0);
        let bk = if bk == -1 { sys_color(COLOR_WINDOW) } else { COLORREF(bk as u32) };
        let fg = send(tree, TVM_GETTEXTCOLOR, 0, 0);
        let fg = if fg == -1 { sys_color(COLOR_WINDOWTEXT) } else { COLORREF(fg as u32) };
        let brush = CreateSolidBrush(bk);
        FillRect(hdc, &rc, brush);
        let _ = DeleteObject(brush);

        let item_h = send(tree, TVM_GETITEMHEIGHT, 0, 0) as i32;
        let indent = send(tree, TVM_GETINDENT, 0, 0) as i32;
        let himl = HIMAGELIST(send(tree, TVM_GETIMAGELIST, TVSIL_NORMAL as usize, 0));
        let (mut icon_w, mut icon_h) = (0, 0);
        if !himl.is_invalid() {
            let _ = ImageList_GetIconSize(himl, Some(&mut icon_w), Some(&mut icon_h));
        }
        // 文字の左端は、見えている先頭行の位置と深さから求める（横スクロールにも追従する）。
        let first = send(tree, TVM_GETNEXTITEM, TVGN_FIRSTVISIBLE as usize, 0);
        let mut frc = RECT::default();
        // RECT は 4 バイト境界なので、項目ハンドルは境界を仮定せずに書く
        (&mut frc as *mut RECT as *mut isize).write_unaligned(first);
        let have_first = first != 0 && send(tree, TVM_GETITEMRECT, 1, &mut frc as *mut _ as isize) != 0;
        let first_depth = ancestors(tree, first).len() as i32;
        let gap = 3;

        let font = HFONT(send(tree, WM_GETFONT, 0, 0) as *mut _);
        let old_font = SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, fg);

        for (row, &item) in headers.iter().enumerate() {
            let depth = ancestors(tree, item).len() as i32;
            let text_left = if have_first { frc.left + (depth - first_depth) * indent } else { depth * indent + icon_w + 24 };
            let top = row as i32 * item_h;

            let mut buf = [0u16; 260];
            let mut tvi = TVITEMW {
                mask: TVIF_TEXT | TVIF_IMAGE | TVIF_HANDLE,
                hItem: HTREEITEM(item),
                pszText: windows::core::PWSTR(buf.as_mut_ptr()),
                cchTextMax: buf.len() as i32,
                ..Default::default()
            };
            send(tree, TVM_GETITEMW, 0, &mut tvi as *mut _ as isize);

            if !himl.is_invalid() && tvi.iImage >= 0 {
                let x = text_left - gap - icon_w;
                let y = top + (item_h - icon_h) / 2;
                let _ = ImageList_Draw(himl, tvi.iImage, hdc, x, y, ILD_TRANSPARENT);
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
            let mut trc = RECT { left: text_left + gap, top, right: rc.right - 2, bottom: top + item_h };
            DrawTextW(hdc, &mut buf[..len], &mut trc, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        }
        SelectObject(hdc, old_font);

        // 下端の区切り線
        let pen = CreatePen(PS_SOLID, 1, sys_color(COLOR_3DSHADOW));
        let old_pen = SelectObject(hdc, pen);
        let _ = MoveToEx(hdc, 0, rc.bottom - 1, None);
        let _ = LineTo(hdc, rc.right, rc.bottom - 1);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(pen);

        let _ = EndPaint(overlay, &ps);
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_LBUTTONUP => {
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            let hit = STATE.with(|s| {
                let s = s.try_borrow().ok()?;
                let st = s.as_ref()?;
                let item_h = send(st.tree, TVM_GETITEMHEIGHT, 0, 0).max(1) as i32;
                st.headers.get((y / item_h) as usize).copied().map(|it| (st.tree, it))
            });
            if let Some((tree, item)) = hit {
                // その項目が先頭に来るようにスクロールしてから、クリックと同じ処理をする。
                send(tree, TVM_SELECTITEM, TVGN_FIRSTVISIBLE as usize, item);
                let cb = STATE.with(|s| s.try_borrow().ok()?.as_ref().map(|st| st.on_click.clone()));
                if let Some(cb) = cb {
                    cb(item);
                }
                refresh();
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // 固定表示の上でのホイールはツリーに渡す。
            if let Some(tree) = STATE.with(|s| s.try_borrow().ok()?.as_ref().map(|st| st.tree)) {
                return LRESULT(send(tree, msg, wp.0, lp.0));
            }
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}
