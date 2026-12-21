//! 自绘下拉框：圆角按钮 + 自绘暗色浮层。
//!
//! 原生 `CBS_DROPDOWNLIST` 在 Win10 上必然是尖角、亮灰边框和白色下拉列表，
//! 与面板的深色卡片风格完全脱节，所以这里用 `BS_OWNERDRAW` 按钮当“收起态”，
//! 点击后弹出一个自绘 `WS_POPUP` 浮层（圆角、无白底、无系统蓝高亮）。

use super::*;

use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindow, CS_DROPSHADOW, GW_OWNER, HWND_TOPMOST,
    SWP_SHOWWINDOW, WM_CAPTURECHANGED, WM_KEYDOWN, WM_MOUSEWHEEL, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST,
};

const POPUP_CLASS: &str = "DeskFXComboPopup";
/// 浮层每行高度（逻辑像素）
const ROW_H: i32 = 30;
/// 浮层上下内边距
const PAD_V: i32 = 6;
/// 下拉箭头尺寸
const CHEVRON: f32 = 9.0;

pub struct ComboDef {
    pub id: i32,
    pub items: Vec<String>,
    pub sel: i32,
}

static STATE: OnceLock<Mutex<Vec<ComboDef>>> = OnceLock::new();
static POPUP_HWND: AtomicUsize = AtomicUsize::new(0);
static POPUP_ID: AtomicI32 = AtomicI32::new(0);
static POPUP_HOVER: AtomicI32 = AtomicI32::new(-1);
static POPUP_SCROLL: AtomicI32 = AtomicI32::new(0);
static POPUP_FONT: AtomicUsize = AtomicUsize::new(0);

fn state() -> &'static Mutex<Vec<ComboDef>> {
    STATE.get_or_init(|| Mutex::new(Vec::new()))
}

/// 这些 ID 用自绘下拉框渲染
pub const IDS: [i32; 6] = [
    IDC_MONITOR_SEL,
    IDC_SPEED,
    IDC_FPS,
    IDC_FX_INTENSITY,
    IDC_TB_ALPHA,
    IDC_WIDGET_KIND,
];

pub fn is_combo(id: i32) -> bool {
    IDS.contains(&id)
}

/// 注册（或更新）一个下拉框的选项，尽量保留原有选中项。
pub fn register(id: i32, items: Vec<String>) {
    let mut all = state().lock().unwrap();
    if let Some(d) = all.iter_mut().find(|d| d.id == id) {
        let cur = d.sel.clamp(0, items.len().saturating_sub(1) as i32);
        d.items = items;
        d.sel = if d.items.is_empty() { -1 } else { cur };
    } else {
        all.push(ComboDef {
            id,
            sel: if items.is_empty() { -1 } else { 0 },
            items,
        });
    }
}

pub fn set_items(id: i32, items: Vec<String>) {
    let mut all = state().lock().unwrap();
    if let Some(d) = all.iter_mut().find(|d| d.id == id) {
        if d.items != items {
            d.items = items;
            if d.sel as usize >= d.items.len() {
                d.sel = if d.items.is_empty() { -1 } else { 0 };
            }
        }
    }
}

pub fn set_index(id: i32, idx: i32) {
    let mut all = state().lock().unwrap();
    if let Some(d) = all.iter_mut().find(|d| d.id == id) {
        let max = d.items.len().saturating_sub(1) as i32;
        d.sel = idx.clamp(0, max.max(0));
    }
}

pub fn index_of(id: i32) -> i32 {
    let all = state().lock().unwrap();
    all.iter().find(|d| d.id == id).map(|d| d.sel).unwrap_or(-1)
}

pub fn label_of(id: i32) -> String {
    let all = state().lock().unwrap();
    all.iter()
        .find(|d| d.id == id)
        .and_then(|d| d.items.get(d.sel.max(0) as usize).cloned())
        .unwrap_or_default()
}

fn items_of(id: i32) -> Vec<String> {
    let all = state().lock().unwrap();
    all.iter()
        .find(|d| d.id == id)
        .map(|d| d.items.clone())
        .unwrap_or_default()
}

unsafe fn scale_of(hwnd: HWND) -> f32 {
    let dpi = GetDpiForWindow(hwnd).max(96) as f32;
    dpi / 96.0
}

/// 画“收起态”的下拉框：圆角输入槽 + 左侧当前值 + 右侧矢量箭头。
pub unsafe fn draw(
    g: *mut GpGraphics,
    hdc: HDC,
    rect: &RECT,
    id: i32,
    hover: bool,
    font: HFONT,
    scale: f32,
) {
    let p = pal();
    let x = rect.left as f32 + 0.5;
    let y = rect.top as f32 + 0.5;
    let w = (rect.right - rect.left) as f32 - 1.0;
    let h = (rect.bottom - rect.top) as f32 - 1.0;
    let radius = 7.0 * scale;

    let (bg, border) = if hover {
        (p.argb_btn_pressed, p.argb_accent)
    } else {
        (p.argb_input_bg, p.argb_input_border)
    };
    gdip_fill_round_rect(g, x, y, w, h, radius, bg);
    gdip_stroke_round_rect(g, x, y, w, h, radius, 1.0, border);

    // 右侧矢量箭头
    let cx = rect.right as f32 - 14.0 * scale;
    let cy = rect.top as f32 + h * 0.5 + 1.0;
    let c = CHEVRON * 0.5 * scale;
    let mut pen: *mut GpPen = std::ptr::null_mut();
    if GdipCreatePen1(p.argb_nav_icon, 1.4 * scale, UnitPixel, &mut pen)
        == windows::Win32::Graphics::GdiPlus::Status(0)
        && !pen.is_null()
    {
        let _ = GdipDrawLine(g, pen, cx - c, cy - c * 0.45, cx, cy + c * 0.55);
        let _ = GdipDrawLine(g, pen, cx, cy + c * 0.55, cx + c, cy - c * 0.45);
        let _ = GdipDeletePen(pen);
    }

    let label = label_of(id);
    let text_color = if label.is_empty() {
        p.cr_muted
    } else {
        p.cr_text
    };
    let text_rc = RECT {
        left: rect.left + (12.0 * scale) as i32,
        top: rect.top,
        right: rect.right - (28.0 * scale) as i32,
        bottom: rect.bottom,
    };
    draw_gdi_text(
        hdc,
        &label,
        font,
        text_color,
        text_rc,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
}

/// 在给定按钮下方（空间不足时上方）弹出选项浮层。
pub unsafe fn open(owner: HWND, id: i32, font: HFONT) {
    let items = items_of(id);
    if items.is_empty() {
        return;
    }
    let anchor = dlg(owner, id);
    if anchor.0.is_null() {
        return;
    }
    let mut ar = RECT::default();
    if GetWindowRect(anchor, &mut ar).is_err() {
        return;
    }
    let scale = scale_of(owner);
    let sc = |v: i32| (v as f32 * scale).round() as i32;
    let row_h = sc(ROW_H);
    let pad = sc(PAD_V);

    let hwnd = ensure_popup(owner);
    if hwnd.0.is_null() {
        return;
    }
    POPUP_ID.store(id, Ordering::Relaxed);
    POPUP_HOVER.store(-1, Ordering::Relaxed);
    POPUP_SCROLL.store(0, Ordering::Relaxed);
    POPUP_FONT.store(font.0 as usize, Ordering::Relaxed);

    let max_h = sc(320);
    let want_h = (items.len() as i32 * row_h + pad * 2).min(max_h);
    let w = ar.right - ar.left;
    let mut x = ar.left;
    let mut y = ar.bottom + sc(4);

    // 屏幕工作区夹取：下面放不下就翻到上面，并保证不越界
    let hmon = MonitorFromPoint(
        POINT {
            x: ar.left,
            y: ar.bottom,
        },
        MONITOR_DEFAULTTONEAREST,
    );
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut mi).as_bool() {
        let work = mi.rcWork;
        if y + want_h > work.bottom {
            y = ar.top - want_h - sc(4);
        }
        if y < work.top {
            y = work.top + sc(4);
        }
        if x + w > work.right {
            x = work.right - w - sc(8);
        }
        if x < work.left {
            x = work.left + sc(8);
        }
    }

    let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, want_h, SWP_SHOWWINDOW);
    round_window_region(hwnd, sc(8));
    let _ = InvalidateRect(hwnd, None, BOOL(1));
    let _ = SetCapture(hwnd);
    let _ = UpdateWindow(hwnd);
}

pub unsafe fn close() {
    let h = HWND(POPUP_HWND.load(Ordering::Relaxed) as *mut c_void);
    if h.0.is_null() {
        return;
    }
    let _ = ReleaseCapture();
    let _ = ShowWindow(h, SW_HIDE);
    POPUP_HOVER.store(-1, Ordering::Relaxed);
}

fn ensure_popup(owner: HWND) -> HWND {
    let existing = POPUP_HWND.load(Ordering::Relaxed);
    if existing != 0 {
        return HWND(existing as *mut c_void);
    }
    unsafe {
        let icon = load_app_icon(0);
        let class = wide(POPUP_CLASS);
        let wc = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(popup_wnd_proc),
            hInstance: crate::win::module_instance(),
            hIcon: icon,
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let title = wide("");
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(WS_POPUP.0),
            0,
            0,
            100,
            100,
            owner,
            None,
            crate::win::module_instance(),
            None,
        )
        .unwrap_or(HWND(std::ptr::null_mut()));
        if !hwnd.0.is_null() {
            POPUP_HWND.store(hwnd.0 as usize, Ordering::Relaxed);
        }
        hwnd
    }
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint_popup(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            // lparam 已经是客户区坐标，不能再做 ScreenToClient
            let pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let idx = row_at(hwnd, pt.x, pt.y);
            if idx != POPUP_HOVER.load(Ordering::Relaxed) {
                POPUP_HOVER.store(idx, Ordering::Relaxed);
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let idx = row_at(hwnd, pt.x, pt.y);
            if idx >= 0 {
                let id = POPUP_ID.load(Ordering::Relaxed);
                set_index(id, idx);
                if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
                    let _ = PostMessageW(
                        owner,
                        WM_COMMAND,
                        WPARAM((id as u32 | ((CMD_COMBO_CHANGED as u32) << 16)) as usize),
                        LPARAM(hwnd.0 as isize),
                    );
                }
            }
            close();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let id = POPUP_ID.load(Ordering::Relaxed);
            let total = items_of(id).len() as i32;
            let visible = visible_rows(hwnd);
            let max_scroll = (total - visible).max(0);
            let mut s = POPUP_SCROLL.load(Ordering::Relaxed);
            s = (s - delta.signum()).clamp(0, max_scroll);
            POPUP_SCROLL.store(s, Ordering::Relaxed);
            let _ = InvalidateRect(hwnd, None, BOOL(0));
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == 0x1B {
                close();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // 点到别处（或被别的窗口抢走捕获）时收起浮层
            let _ = ShowWindow(hwnd, SW_HIDE);
            POPUP_HOVER.store(-1, Ordering::Relaxed);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn row_at(hwnd: HWND, x: i32, y: i32) -> i32 {
    let mut rc = RECT::default();
    if GetClientRect(hwnd, &mut rc).is_err() || x < 0 || x >= rc.right {
        return -1;
    }
    let scale = scale_of(hwnd);
    let row_h = (ROW_H as f32 * scale).round() as i32;
    let pad = (PAD_V as f32 * scale).round() as i32;
    let rel = y - pad;
    if rel < 0 {
        return -1;
    }
    let idx = rel / row_h.max(1) + POPUP_SCROLL.load(Ordering::Relaxed);
    let id = POPUP_ID.load(Ordering::Relaxed);
    let total = items_of(id).len() as i32;
    if idx < total && y < rc.bottom {
        idx
    } else {
        -1
    }
}

unsafe fn visible_rows(hwnd: HWND) -> i32 {
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let scale = scale_of(hwnd);
    let row_h = (ROW_H as f32 * scale).round() as i32;
    let pad = (PAD_V as f32 * scale).round() as i32;
    ((rc.bottom - pad * 2) / row_h.max(1)).max(1)
}

/// 把前景色按比例混进背景色，得到不透明的中间色（浮层不能用半透明色，
/// 因为 WS_POPUP 无法与下层的面板卡片做混合，半透明会直接透出后面的内容）。
fn mix(bg: u32, fg: u32, t: f32) -> u32 {
    let ch = |sh: u32| {
        let a = ((bg >> sh) & 0xFF) as f32;
        let b = ((fg >> sh) & 0xFF) as f32;
        (a + (b - a) * t).round().clamp(0.0, 255.0) as u32
    };
    (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

unsafe fn paint_popup(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let p = pal();
    let scale = scale_of(hwnd);
    // 浮层底色必须完全不透明：比卡片略亮/略深一档，形成“浮起来”的层次
    let light = THEME_LIGHT.load(Ordering::Relaxed) == 1;
    let bg_rgb: u32 = if light { 0x00FF_FFFF } else { 0x001B_2432 };
    let border_rgb: u32 = if light { 0x00D8_E0EA } else { 0x002C_3848 };
    // 调色板里的 cr_* 是 COLORREF（0x00BBGGRR），混色前先转成 0x00RRGGBB
    let cr = p.cr_accent;
    let accent_rgb: u32 = ((cr & 0xFF) << 16) | (cr & 0x00FF_00) | ((cr >> 16) & 0xFF);

    let mut g: *mut GpGraphics = std::ptr::null_mut();
    if GdipCreateFromHDC(hdc, &mut g) == windows::Win32::Graphics::GdiPlus::Status(0) && !g.is_null() {
        let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        let w = rc.right as f32;
        let h = rc.bottom as f32;
        let radius = 8.0 * scale;
        gdip_fill_round_rect(g, 0.5, 0.5, w - 1.0, h - 1.0, radius, 0xFF00_0000 | bg_rgb);
        gdip_stroke_round_rect(g, 0.5, 0.5, w - 1.0, h - 1.0, radius, 1.0, 0xFF00_0000 | border_rgb);
        let _ = GdipDeleteGraphics(g);
    }

    let id = POPUP_ID.load(Ordering::Relaxed);
    let items = items_of(id);
    let sel = index_of(id);
    let hover = POPUP_HOVER.load(Ordering::Relaxed);
    let scroll = POPUP_SCROLL.load(Ordering::Relaxed);
    let row_h = (ROW_H as f32 * scale).round() as i32;
    let pad = (PAD_V as f32 * scale).round() as i32;
    let font = HFONT(POPUP_FONT.load(Ordering::Relaxed) as *mut c_void);
    let visible = visible_rows(hwnd);
    SetBkMode(hdc, TRANSPARENT);

    let mut gg: *mut GpGraphics = std::ptr::null_mut();
    let has_g = GdipCreateFromHDC(hdc, &mut gg) == windows::Win32::Graphics::GdiPlus::Status(0)
        && !gg.is_null();
    if has_g {
        let _ = GdipSetSmoothingMode(gg, SmoothingModeAntiAlias);
    }

    for row in 0..visible {
        let idx = row + scroll;
        let Some(text) = items.get(idx as usize) else {
            break;
        };
        let top = pad + row * row_h;
        if top + row_h > rc.bottom {
            break;
        }
        let is_hover = hover == idx;
        let is_sel = sel == idx;
        if has_g && (is_hover || is_sel) {
            let fill = if is_hover {
                0xFF00_0000 | mix(bg_rgb, accent_rgb, 0.13)
            } else {
                0xFF00_0000 | mix(bg_rgb, accent_rgb, 0.19)
            };
            gdip_fill_round_rect(
                gg,
                5.0 * scale,
                top as f32 + 1.0,
                rc.right as f32 - 10.0 * scale,
                row_h as f32 - 2.0,
                6.0 * scale,
                fill,
            );
        }
        let color = if is_hover || is_sel {
            p.cr_accent
        } else {
            p.cr_text
        };
        let text_rc = RECT {
            left: (16.0 * scale) as i32,
            top,
            right: rc.right - (24.0 * scale) as i32,
            bottom: top + row_h,
        };
        draw_gdi_text(
            hdc,
            text,
            font,
            color,
            text_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
    }
    if has_g {
        let _ = GdipDeleteGraphics(gg);
    }
    let _ = EndPaint(hwnd, &ps);
}
