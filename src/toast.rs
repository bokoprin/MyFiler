//! 短時間だけ表示して自然に消える通知（トースト）。
//! パスのコピーなど、画面に変化が出ない操作の結果を知らせるために使う。
//! 指定したウィンドウ（ファイル一覧など）の下寄り中央に出し、少し経つとフェードアウトして消える。
//! フォーカスは奪わず、クリックするとすぐに閉じる。
use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ui_helpers::{scale_dpi, window_dpi};
use crate::winutil::to_wide;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Error,
}

struct State {
    hwnd: HWND,
    title: String,
    detail: String,
    kind: ToastKind,
    title_font: HFONT,
    detail_font: HFONT,
    alpha: u8,
    pad: i32,
    gap: i32,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

const TIMER_HOLD: usize = 1;
const TIMER_FADE: usize = 2;
const HOLD_MS: u32 = 1600;
const FADE_STEP_MS: u32 = 25;
const FADE_STEP: u8 = 28;
const MAX_ALPHA: u8 = 240;

fn ensure_window(owner: HWND) -> HWND {
    if let Some(h) = STATE.with(|s| s.borrow().as_ref().map(|st| st.hwnd)) {
        return h;
    }
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let cls = w!("MyFilerToast");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(toast_proc),
            hInstance: hinst.into(),
            lpszClassName: cls,
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            cls,
            PCWSTR::null(),
            WS_POPUP,
            0, 0, 0, 0,
            owner,
            None,
            hinst,
            None,
        )
        .unwrap_or_default();
        STATE.with(|s| {
            *s.borrow_mut() = Some(State {
                hwnd,
                title: String::new(),
                detail: String::new(),
                kind: ToastKind::Info,
                title_font: HFONT::default(),
                detail_font: HFONT::default(),
                alpha: MAX_ALPHA,
                pad: 0,
                gap: 0,
            });
        });
        hwnd
    }
}

/// base_font を元に、太さを変えたフォントを作る。
fn derive_font(base_font: HFONT, bold: bool) -> HFONT {
    unsafe {
        let mut lf = LOGFONTW::default();
        let got = GetObjectW(
            HGDIOBJ(base_font.0),
            std::mem::size_of::<LOGFONTW>() as i32,
            Some(&mut lf as *mut _ as *mut core::ffi::c_void),
        );
        if got == 0 {
            return HFONT::default();
        }
        lf.lfWeight = if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 };
        CreateFontIndirectW(&lf)
    }
}

fn text_size(hdc: HDC, font: HFONT, text: &str) -> SIZE {
    let mut sz = SIZE::default();
    if text.is_empty() {
        return sz;
    }
    let w: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let _ = GetTextExtentPoint32W(hdc, &w, &mut sz);
        SelectObject(hdc, old);
    }
    sz
}

/// anchor の下寄り中央に通知を出す。title は 1 行目（太字）、detail は 2 行目（空なら出さない）。
/// 表示中に呼ばれたら内容を差し替えて、表示時間を数え直す。
pub fn show(owner: HWND, anchor: HWND, base_font: HFONT, kind: ToastKind, title: &str, detail: &str) {
    let hwnd = ensure_window(owner);
    if hwnd.0.is_null() {
        return;
    }
    let dpi = window_dpi(anchor);
    let pad = scale_dpi(12, dpi);
    let gap = scale_dpi(3, dpi);
    let margin = scale_dpi(16, dpi);
    let title_font = derive_font(base_font, true);
    let detail_font = derive_font(base_font, false);

    unsafe {
        let mut arc = RECT::default();
        let _ = GetWindowRect(anchor, &mut arc);
        let anchor_w = arc.right - arc.left;

        let hdc = GetDC(hwnd);
        let ts = text_size(hdc, title_font, title);
        let ds = text_size(hdc, detail_font, detail);
        ReleaseDC(hwnd, hdc);

        let max_w = (anchor_w - margin * 2).max(scale_dpi(160, dpi));
        let w = (ts.cx.max(ds.cx) + pad * 2).clamp(scale_dpi(200, dpi).min(max_w), max_w);
        let h = pad * 2 + ts.cy + if detail.is_empty() { 0 } else { gap + ds.cy };
        let x = arc.left + (anchor_w - w) / 2;
        let y = (arc.bottom - h - margin).max(arc.top);

        STATE.with(|s| {
            if let Some(st) = s.borrow_mut().as_mut() {
                if !st.title_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(st.title_font.0));
                }
                if !st.detail_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(st.detail_font.0));
                }
                st.title = title.to_string();
                st.detail = detail.to_string();
                st.kind = kind;
                st.title_font = title_font;
                st.detail_font = detail_font;
                st.alpha = MAX_ALPHA;
                st.pad = pad;
                st.gap = gap;
            }
        });

        let r = scale_dpi(10, dpi);
        let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r);
        SetWindowRgn(hwnd, rgn, false);
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), MAX_ALPHA, LWA_ALPHA);
        let _ = KillTimer(hwnd, TIMER_FADE);
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(hwnd, None, true);
        SetTimer(hwnd, TIMER_HOLD, HOLD_MS, None);
    }
}

fn hide(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(hwnd, TIMER_HOLD);
        let _ = KillTimer(hwnd, TIMER_FADE);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

unsafe extern "system" fn toast_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                hide(hwnd);
                return LRESULT(0);
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_HOLD => {
                        let _ = KillTimer(hwnd, TIMER_HOLD);
                        SetTimer(hwnd, TIMER_FADE, FADE_STEP_MS, None);
                    }
                    TIMER_FADE => {
                        let alpha = STATE.with(|s| {
                            let mut s = s.borrow_mut();
                            let st = s.as_mut()?;
                            st.alpha = st.alpha.saturating_sub(FADE_STEP);
                            Some(st.alpha)
                        });
                        match alpha {
                            Some(a) if a > 0 => {
                                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), a, LWA_ALPHA);
                            }
                            _ => hide(hwnd),
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                STATE.with(|s| {
                    let s = s.borrow();
                    let Some(st) = s.as_ref() else { return };
                    let bg = match st.kind {
                        ToastKind::Info => COLORREF(0x0030_3030),  // 濃いグレー
                        ToastKind::Error => COLORREF(0x0022_22A0), // 濃い赤（BGR）
                    };
                    let brush = CreateSolidBrush(bg);
                    FillRect(hdc, &rc, brush);
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                    SetBkMode(hdc, TRANSPARENT);

                    let inner_l = rc.left + st.pad;
                    let inner_r = rc.right - st.pad;
                    let ts = text_size(hdc, st.title_font, &st.title);
                    let mut trc = RECT { left: inner_l, top: rc.top + st.pad, right: inner_r, bottom: rc.top + st.pad + ts.cy };
                    let old = SelectObject(hdc, HGDIOBJ(st.title_font.0));
                    SetTextColor(hdc, COLORREF(0x00FF_FFFF));
                    let mut t = to_wide(&st.title);
                    t.pop();
                    DrawTextW(hdc, &mut t, &mut trc, DT_SINGLELINE | DT_CENTER | DT_END_ELLIPSIS | DT_NOPREFIX);

                    if !st.detail.is_empty() {
                        SelectObject(hdc, HGDIOBJ(st.detail_font.0));
                        SetTextColor(hdc, COLORREF(0x00D8_D8D8));
                        let mut drc = RECT { left: inner_l, top: trc.bottom + st.gap, right: inner_r, bottom: rc.bottom - st.pad };
                        let mut d = to_wide(&st.detail);
                        d.pop();
                        DrawTextW(hdc, &mut d, &mut drc, DT_SINGLELINE | DT_CENTER | DT_PATH_ELLIPSIS | DT_NOPREFIX);
                    }
                    SelectObject(hdc, old);
                });
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}
