//! 自绘滑块控件：轨道 + 强调色填充 + 圆钮 + 右侧数值。
//!
//! 拖动 / 点击 / 滚轮都会更新数值，并在鼠标抬起时通过
//! `WM_COMMAND(id | (CMD_SLIDER << 16))` 通知面板落地配置。

use super::*;

use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, UpdateWindow, DT_RIGHT,
};
use windows::Win32::Graphics::GdiPlus::Status;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetDlgCtrlID, GetParent, WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEWHEEL,
};

const CLASS: &str = "DeskFXSlider";

/// 滑块状态：值域、步进、后缀、悬停/拖动状态。
struct State {
    min: f32,
    max: f32,
    value: f32,
    step: f32,
    decimals: usize,
    suffix: String,
    hover: bool,
    drag: bool,
    font: HFONT,
    scale: f32,
}

impl State {
    fn ratio(&self) -> f32 {
        if (self.max - self.min).abs() < f32::EPSILON {
            0.0
        } else {
            ((self.value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
        }
    }

    fn apply_ratio(&mut self, r: f32) {
        let raw = self.min + (self.max - self.min) * r.clamp(0.0, 1.0);
        let stepped = if self.step > 0.0 {
            (raw / self.step).round() * self.step
        } else {
            raw
        };
        self.value = stepped.clamp(self.min, self.max);
    }
}

fn state_of(hwnd: HWND) -> Option<&'static mut State> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut State;
        if ptr.is_null() {
            None
        } else {
            Some(&mut *ptr)
        }
    }
}

pub unsafe fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let cls = wide(CLASS);
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(slider_proc),
            hInstance: crate::win::module_instance(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
    });
}

/// 创建滑块；`suffix` 例如 `"%"`，`decimals` 控制小数位。
#[allow(clippy::too_many_arguments)]
pub unsafe fn create(
    parent: HWND,
    id: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    min: f32,
    max: f32,
    value: f32,
    step: f32,
    decimals: usize,
    suffix: &str,
    font: HFONT,
    scale: f32,
) -> HWND {
    register();
    let state = Box::into_raw(Box::new(State {
        min,
        max,
        value: value.clamp(min, max),
        step,
        decimals,
        suffix: suffix.to_string(),
        hover: false,
        drag: false,
        font,
        scale,
    }));
    let cls = wide(CLASS);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        PCWSTR(cls.as_ptr()),
        PCWSTR::null(),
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
        SetWindowLongPtrW(hwnd, GWL_USERDATA, state as isize);
    }
    hwnd
}

pub unsafe fn set_value(hwnd: HWND, v: f32) {
    if let Some(s) = state_of(hwnd) {
        s.value = v.clamp(s.min, s.max);
        let _ = InvalidateRect(hwnd, None, BOOL(1));
    }
}

pub unsafe fn value_of(hwnd: HWND) -> f32 {
    state_of(hwnd).map(|s| s.value).unwrap_or(0.0)
}

/// 鼠标 x 坐标映射到轨道比例。
fn ratio_from_x(hwnd: HWND, x: i32, scale: f32) -> f32 {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let pad = (10.0 * scale) as i32;
    let text_w = (52.0 * scale) as i32;
    let left = pad as f32;
    let right = (rc.right - text_w - 4) as f32;
    if right <= left {
        return 0.0;
    }
    ((x as f32 - left) / (right - left)).clamp(0.0, 1.0)
}

unsafe fn paint(hwnd: HWND) {
    let Some(s) = state_of(hwnd) else { return };
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);

    // 先用画布色擦底
    let br = CreateSolidBrush(COLORREF(pal().cr_canvas));
    FillRect(hdc, &rc, br);
    let _ = DeleteObject(HGDIOBJ(br.0));

    let mut g: *mut GpGraphics = std::ptr::null_mut();
    if GdipCreateFromHDC(hdc, &mut g) != Status(0) || g.is_null() {
        let _ = EndPaint(hwnd, &ps);
        return;
    }
    let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);

    let sc = |v: f32| v * s.scale;
    let w = rc.right as f32;
    let h = rc.bottom as f32;
    let text_w = sc(52.0);
    let pad = sc(10.0);
    let track_l = pad;
    let track_r = w - text_w - sc(4.0);
    let track_w = (track_r - track_l).max(1.0);
    let cy = h * 0.5;
    let th = sc(6.0);

    // 轨道
    gdip_fill_round_rect(g, track_l, cy - th * 0.5, track_w, th, th * 0.5, pal().argb_btn_bg);
    gdip_stroke_round_rect(g, track_l, cy - th * 0.5, track_w, th, th * 0.5, 1.0, pal().argb_btn_border);
    // 已填充部分
    let fill_w = track_w * s.ratio();
    if fill_w > 1.0 {
        let col = if s.hover || s.drag {
            pal().argb_accent
        } else {
            pal().argb_accent_dark
        };
        gdip_fill_round_rect(g, track_l, cy - th * 0.5, fill_w.max(th), th, th * 0.5, col);
    }
    // 圆钮
    let knob_d = sc(14.0);
    let kx = track_l + fill_w - knob_d * 0.5;
    if s.hover || s.drag {
        gdip_fill_circle(g, kx - sc(3.0), cy - knob_d * 0.5 - sc(3.0), knob_d + sc(6.0), 0x335E9EFF);
    }
    gdip_fill_circle(g, kx, cy - knob_d * 0.5, knob_d, pal().argb_knob);
    gdip_stroke_circle(g, kx, cy - knob_d * 0.5, knob_d, sc(1.0), 0x40000000);

    // 右侧数值
    let label = format!("{:.*}{}", s.decimals, s.value, s.suffix);
    let mut lb = wide(&label);
    let mut tr = RECT {
        left: (w - text_w) as i32,
        top: 0,
        right: (w - sc(2.0)) as i32,
        bottom: h as i32,
    };
    let old = SelectObject(hdc, HGDIOBJ(s.font.0));
    SetTextColor(hdc, COLORREF(pal().cr_text));
    SetBkMode(hdc, TRANSPARENT);
    DrawTextW(hdc, &mut lb, &mut tr, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
    SelectObject(hdc, old);

    let _ = GdipDeleteGraphics(g);
    let _ = EndPaint(hwnd, &ps);
}

unsafe extern "system" fn slider_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            let Some(s) = state_of(hwnd) else {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            };
            let scale = s.scale;
            if !s.hover {
                s.hover = true;
                let _ = InvalidateRect(hwnd, None, BOOL(1));
            }
            if s.drag {
                let r = ratio_from_x(hwnd, x, scale);
                s.apply_ratio(r);
                let _ = InvalidateRect(hwnd, None, BOOL(1));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let Some(s) = state_of(hwnd) else {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            };
            let scale = s.scale;
            s.drag = true;
            let r = ratio_from_x(hwnd, x, scale);
            s.apply_ratio(r);
            let _ = SetCapture(hwnd);
            let _ = InvalidateRect(hwnd, None, BOOL(1));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let Some(s) = state_of(hwnd) else {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            };
            if s.drag {
                s.drag = false;
                let _ = ReleaseCapture();
                let _ = InvalidateRect(hwnd, None, BOOL(1));
                if let Ok(parent) = GetParent(hwnd) {
                    let id = GetDlgCtrlID(hwnd) as usize;
                    let _ = PostMessageW(
                        parent,
                        WM_COMMAND,
                        WPARAM(id | ((super::CMD_SLIDER as usize) << 16)),
                        LPARAM(hwnd.0 as isize),
                    );
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(s) = state_of(hwnd) {
                let delta = ((wparam.0 >> 16) as i16) as f32;
                let unit = if s.step > 0.0 { s.step } else { (s.max - s.min) / 20.0 };
                s.value = (s.value + unit * delta.signum()).clamp(s.min, s.max);
                let _ = InvalidateRect(hwnd, None, BOOL(1));
                if let Ok(parent) = GetParent(hwnd) {
                    let id = GetDlgCtrlID(hwnd) as usize;
                    let _ = PostMessageW(
                        parent,
                        WM_COMMAND,
                        WPARAM(id | ((super::CMD_SLIDER as usize) << 16)),
                        LPARAM(hwnd.0 as isize),
                    );
                }
            }
            let _ = UpdateWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
