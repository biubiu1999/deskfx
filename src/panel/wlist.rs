//! 自绘小部件列表：替代原生 `LISTBOX`，圆角输入槽 + 行内两级文字 + “已隐藏”徽标。
//!
//! 原生 ListBox 选中时是系统蓝整条 + 白底，和卡片风格完全冲突；这里做成
//! 一个自绘子窗口，自己处理 hover / 选中 / 滚轮，选中变化用 WM_COMMAND 通知面板。

use super::*;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    FillRect, GetTextExtentPoint32W, SelectObject, DT_END_ELLIPSIS, DT_SINGLELINE, HGDIOBJ,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetParent, GetWindowLongPtrW, SetWindowLongPtrW, GWL_ID, GWL_USERDATA,
    WM_ERASEBKGND, WM_MOUSEWHEEL, WM_NCDESTROY,
};

pub const CLASS: &str = "DeskFXWidgetList";
/// 通知面板“选中项变了”的 notify code（不走 LBN_SELCHANGE）
pub const CMD_CHANGED: u16 = 2;
/// 行高（逻辑像素）
const ROW_H: i32 = 32;
const PAD: i32 = 6;

#[derive(Clone, Default)]
pub struct Item {
    pub title: String,
    pub sub: String,
    pub hidden: bool,
}

struct State {
    items: Vec<Item>,
    sel: i32,
    hover: i32,
    scroll: i32,
    font: HFONT,
    font_bold: HFONT,
    scale: f32,
    client_h: i32,
}

unsafe fn state(hwnd: HWND) -> Option<&'static mut State> {
    let p = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut State;
    if p.is_null() {
        None
    } else {
        Some(&mut *p)
    }
}

pub unsafe fn create(
    parent: HWND,
    id: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    font: HFONT,
    font_bold: HFONT,
    scale: f32,
) -> HWND {
    register_class();
    let class = wide(CLASS);
    let title = wide("");
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PCWSTR(class.as_ptr()),
        PCWSTR(title.as_ptr()),
        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0),
        x,
        y,
        w,
        h,
        parent,
        HMENU(id as isize as *mut c_void),
        crate::win::module_instance(),
        None,
    )
    .unwrap_or(HWND(std::ptr::null_mut()));
    if !hwnd.0.is_null() {
        let st = Box::new(State {
            items: Vec::new(),
            sel: -1,
            hover: -1,
            scroll: 0,
            font,
            font_bold,
            scale,
            client_h: (h as f32 * 1.0) as i32,
        });
        SetWindowLongPtrW(hwnd, GWL_USERDATA, Box::into_raw(st) as isize);
    }
    hwnd
}

pub unsafe fn set_items(hwnd: HWND, items: Vec<Item>) {
    if let Some(st) = state(hwnd) {
        st.items = items;
        if st.sel >= st.items.len() as i32 {
            st.sel = -1;
        }
        let max_scroll = (st.items.len() as i32 - visible_rows(st)).max(0);
        st.scroll = st.scroll.clamp(0, max_scroll);
        let _ = InvalidateRect(hwnd, None, BOOL(0));
    }
}

pub unsafe fn get_sel(hwnd: HWND) -> i32 {
    state(hwnd).map(|s| s.sel).unwrap_or(-1)
}

pub unsafe fn set_sel(hwnd: HWND, idx: i32) {
    if let Some(st) = state(hwnd) {
        st.sel = idx;
        let vr = visible_rows(st);
        if idx >= 0 {
            if idx < st.scroll {
                st.scroll = idx;
            } else if idx >= st.scroll + vr {
                st.scroll = idx - vr + 1;
            }
        }
        let _ = InvalidateRect(hwnd, None, BOOL(0));
    }
}

fn visible_rows(st: &State) -> i32 {
    let pad = (PAD as f32 * st.scale) as i32;
    let row_h = (ROW_H as f32 * st.scale) as i32;
    // 用窗口高度反推：由 WndProc 传入 client 高度
    let h = st.client_h;
    ((h - pad * 2) / row_h.max(1)).max(1)
}

unsafe fn register_class() {
    let class = wide(CLASS);
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: crate::win::module_instance(),
        hbrBackground: HBRUSH(std::ptr::null_mut()),
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    let _ = RegisterClassW(&wc);
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            let Some(st) = state(hwnd) else {
                return LRESULT(0);
            };
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let idx = row_at(st, y);
            if idx != st.hover {
                st.hover = idx;
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(hwnd);
            let Some(st) = state(hwnd) else {
                return LRESULT(0);
            };
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let idx = row_at(st, y);
            if idx >= 0 && idx != st.sel {
                st.sel = idx;
                let _ = InvalidateRect(hwnd, None, BOOL(0));
                let id = GetWindowLongPtrW(hwnd, GWL_ID) as i32;
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = PostMessageW(
                        parent,
                        WM_COMMAND,
                        WPARAM((id as u32 | ((CMD_CHANGED as u32) << 16)) as usize),
                        LPARAM(hwnd.0 as isize),
                    );
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let Some(st) = state(hwnd) else {
                return LRESULT(0);
            };
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let max_scroll = (st.items.len() as i32 - visible_rows(st)).max(0);
            st.scroll = (st.scroll - delta.signum() * 2).clamp(0, max_scroll);
            let _ = InvalidateRect(hwnd, None, BOOL(0));
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let p = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut State;
            if !p.is_null() {
                drop(Box::from_raw(p));
                SetWindowLongPtrW(hwnd, GWL_USERDATA, 0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn row_at(st: &State, y: i32) -> i32 {
    let pad = (PAD as f32 * st.scale) as i32;
    let row_h = (ROW_H as f32 * st.scale) as i32;
    let rel = y - pad;
    if rel < 0 {
        return -1;
    }
    let idx = rel / row_h.max(1) + st.scroll;
    if idx < st.items.len() as i32 {
        idx
    } else {
        -1
    }
}

unsafe fn text_width(hdc: HDC, text: &str, font: HFONT) -> i32 {
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    let w = wide(text);
    let mut sz = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &w[..w.len().saturating_sub(1)], &mut sz);
    SelectObject(hdc, old);
    sz.cx
}

unsafe fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let Some(st) = state(hwnd) else {
        let _ = EndPaint(hwnd, &ps);
        return;
    };
    st.client_h = rc.bottom;
    let p = pal();
    let scale = st.scale;
    let pad = (PAD as f32 * scale) as i32;
    let row_h = (ROW_H as f32 * scale) as i32;

    // 先铺卡片底色，避免圆角外露出异色
    let bg_brush = CreateSolidBrush(COLORREF(p.cr_card));
    let _ = FillRect(hdc, &rc, bg_brush);
    let _ = DeleteObject(bg_brush);

    let mut g: *mut GpGraphics = std::ptr::null_mut();
    let has_g = GdipCreateFromHDC(hdc, &mut g) == windows::Win32::Graphics::GdiPlus::Status(0)
        && !g.is_null();
    if has_g {
        let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        gdip_fill_round_rect(
            g,
            0.5,
            0.5,
            rc.right as f32 - 1.0,
            rc.bottom as f32 - 1.0,
            8.0 * scale,
            p.argb_input_bg,
        );
        gdip_stroke_round_rect(
            g,
            0.5,
            0.5,
            rc.right as f32 - 1.0,
            rc.bottom as f32 - 1.0,
            8.0 * scale,
            1.0,
            p.argb_input_border,
        );
    }
    SetBkMode(hdc, TRANSPARENT);

    let vr = visible_rows(st);
    let mut y = pad;
    for i in 0..vr {
        let idx = st.scroll + i;
        let Some(item) = st.items.get(idx as usize) else {
            break;
        };
        let is_sel = st.sel == idx;
        let is_hover = st.hover == idx;
        if has_g && (is_sel || is_hover) {
            gdip_fill_round_rect(
                g,
                4.0 * scale,
                y as f32 + 1.0,
                rc.right as f32 - 8.0 * scale,
                row_h as f32 - 2.0,
                6.0 * scale,
                if is_sel { p.argb_accent_soft } else { p.argb_btn_pressed },
            );
        }
        // 左侧序号
        let num_rc = RECT {
            left: (12.0 * scale) as i32,
            top: y,
            right: (36.0 * scale) as i32,
            bottom: y + row_h,
        };
        draw_gdi_text(
            hdc,
            &format!("{}", idx + 1),
            st.font,
            if is_sel { p.cr_accent } else { p.cr_muted },
            num_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        // 主体：类型名（加粗）+ 细节（弱化）
        let title_rc = RECT {
            left: (40.0 * scale) as i32,
            top: y,
            right: rc.right - (72.0 * scale) as i32,
            bottom: y + row_h,
        };
        draw_gdi_text(
            hdc,
            &item.title,
            st.font_bold,
            if is_sel { p.cr_accent } else { p.cr_text },
            title_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        let tw = text_width(hdc, &item.title, st.font_bold);
        let sub_rc = RECT {
            left: title_rc.left + tw + (8.0 * scale) as i32,
            top: y,
            right: rc.right - (72.0 * scale) as i32,
            bottom: y + row_h,
        };
        draw_gdi_text(
            hdc,
            &item.sub,
            st.font,
            if is_sel { p.cr_accent } else { p.cr_muted },
            sub_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        // 右侧“已隐藏”徽标
        if item.hidden {
            let bw = (52.0 * scale) as i32;
            let bh = (18.0 * scale) as i32;
            let bx = rc.right - bw - (10.0 * scale) as i32;
            let by = y + (row_h - bh) / 2;
            if has_g {
                gdip_fill_round_rect(
                    g,
                    bx as f32,
                    by as f32,
                    bw as f32,
                    bh as f32,
                    bh as f32 * 0.5,
                    p.argb_btn_pressed,
                );
            }
            let badge_rc = RECT {
                left: bx,
                top: by,
                right: bx + bw,
                bottom: by + bh,
            };
            draw_gdi_text(
                hdc,
                "已隐藏",
                st.font,
                p.cr_muted,
                badge_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        y += row_h;
    }
    if has_g {
        let _ = GdipDeleteGraphics(g);
    }
    let _ = EndPaint(hwnd, &ps);
}
