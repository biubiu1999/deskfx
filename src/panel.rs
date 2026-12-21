//! 设置面板（极简现代 Light 风格）。
//!
//! 左侧图标导航栏 + 右侧柔和阴影白卡片：
//! - 动态壁纸（多屏独立配置 + 原速/倍速调节 + 分段切换 + 取色器）
//! - 鼠标互动（滑动开关 + 分段样式 + 取色器）
//! - 任务栏美化（分段风格 + 取色器 + 透明度）
//! - 桌面小部件（列表管理 + 强调色/透明度/待办编辑）
//! - 常规设置（滑动开关）

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ScreenToClient, SelectObject,
    SetWindowRgn,
    SetBkColor, SetBkMode, SetTextColor, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, HBRUSH, HDC, HFONT, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeWinding, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath,
    GdipDeletePen, GdipDrawEllipse, GdipDrawLine, GdipDrawPath, GdipFillEllipse, GdipFillPath,
    GdipSetSmoothingMode, GdipTranslateWorldTransform, GdiplusStartup, GdiplusStartupInput, GpBrush,
    GpGraphics, GpPath, GpPen, GpSolidFill, MatrixOrderAppend, SmoothingModeAntiAlias, UnitPixel,
};
use windows::Win32::UI::Controls::Dialogs::{
    ChooseColorW, GetOpenFileNameW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, OFN_FILEMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{
    SetWindowTheme, DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DrawIconEx, GetCursorPos, GetDlgItem, GetWindowLongPtrW, GetWindowRect, GetWindowTextW,
    PostMessageW, RegisterClassW, SendMessageW, SetClassLongPtrW, SetDlgItemTextW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, BS_OWNERDRAW, CB_ADDSTRING, CB_GETCURSEL,
    CB_RESETCONTENT, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, CS_HREDRAW, CS_VREDRAW,
    DI_NORMAL, ES_AUTOHSCROLL, GCLP_HBRBACKGROUND, GWL_USERDATA, HMENU, HTCLIENT, HTCAPTION,
    LB_ADDSTRING, LB_GETCURSEL,
    LB_RESETCONTENT, LB_SETCURSEL, LBN_SELCHANGE, LBS_NOTIFY, SWP_NOZORDER, SW_HIDE,
    SW_MINIMIZE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_PAINT, WM_PRINTCLIENT,
    WM_SETFONT, WNDCLASSW, WS_CHILD, WS_EX_APPWINDOW, WS_EX_CONTROLPARENT, WS_POPUP,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::config::{
    Config, MonitorWallpaperConfig, MouseEffectKind, ScaleMode, TaskbarStyle, UiTheme,
    WallpaperConfig, WallpaperMode, WidgetConfig, WidgetKind,
};
use crate::logger::{log_info, log_warn};
use crate::taskbar::TaskbarManager;
use crate::wallpaper::WallpaperLayer;
use crate::win::{enumerate_monitors, load_app_icon, wide, MonitorInfo};

const PANEL_CLASS: &str = "DeskFXSettingsPanelModern";

// 窗口逻辑尺寸（96 DPI 基准）
const WIN_W: i32 = 840;
const WIN_H: i32 = 600;
const SIDEBAR_W: i32 = 192;
/// 自绘标题栏高度（客户区覆盖整个窗口，标题栏由面板自己画）
const TITLE_H: i32 = 44;

// 导航页签 ID（顺序对应 5 个侧边栏页签）
const IDC_NAV_WALLPAPER: i32 = 1001;
const IDC_NAV_GENERAL: i32 = 1005;

// Tab 0: 动态壁纸
const IDC_MONITOR_SEL: i32 = 100;
const IDC_MONITOR_RESET: i32 = 108;
const IDC_PER_MONITOR: i32 = 109;
const IDC_MODE_IMG: i32 = 110;
const IDC_MODE_VID: i32 = 111;
const IDC_MODE_WEB: i32 = 117;
const IDC_MODE_SOLID: i32 = 112;
const IDC_SCALE_FILL: i32 = 113;
const IDC_SCALE_FIT: i32 = 114;
const IDC_SCALE_STRETCH: i32 = 115;
const IDC_PATH: i32 = 103;
const IDC_BROWSE: i32 = 104;
const IDC_SPEED: i32 = 116;
const IDC_FPS: i32 = 105;
const IDC_COLOR_BTN: i32 = 106;
const IDC_PAUSE_FS: i32 = 107;

// Tab 1: 鼠标互动
const IDC_FX_ENABLE: i32 = 151;
const IDC_FX_RIPPLE: i32 = 152;
const IDC_FX_GLOW: i32 = 153;
const IDC_FX_SPARKLE: i32 = 154;
const IDC_FX_COLOR_BTN: i32 = 155;
const IDC_FX_INTENSITY: i32 = 156;

// Tab 2: 任务栏美化
const IDC_TB_NORMAL: i32 = 201;
const IDC_TB_CLEAR: i32 = 202;
const IDC_TB_BLUR: i32 = 203;
const IDC_TB_ACRYLIC: i32 = 204;
const IDC_TB_OPAQUE: i32 = 205;
const IDC_TB_COLOR_BTN: i32 = 206;
const IDC_TB_ALPHA: i32 = 207;
const IDC_TB_MAX_OPAQUE: i32 = 208;

// Tab 3: 桌面小部件
const IDC_WIDGET_LIST: i32 = 301;
const IDC_WIDGET_KIND: i32 = 302;
const IDC_ADD_WIDGET: i32 = 303;
const IDC_REMOVE_WIDGET: i32 = 304;
const IDC_W_OPACITY: i32 = 305;
const IDC_W_ACCENT_BTN: i32 = 306;
const IDC_W_TODO: i32 = 307;
const IDC_W_UPDATE: i32 = 308;
const IDC_W_HEADER_BTN: i32 = 309;
const IDC_W_BORDER_BTN: i32 = 310;
const IDC_W_COLOR_RESET: i32 = 311;
const IDC_W_BG_BTN: i32 = 312;
const IDC_W_APPLY_KIND: i32 = 313;
const IDC_W_APPLY_ALL: i32 = 314;

// Tab 4: 常规设置
const IDC_AUTOSTART: i32 = 401;
const IDC_START_MIN: i32 = 402;

// 底部栏
const IDC_STATUS: i32 = 499;
const IDC_APPLY: i32 = 403;
const IDC_CLOSE: i32 = 404;

// 主题选择（Tab 4）
const IDC_THEME_DARK: i32 = 410;
const IDC_THEME_LIGHT: i32 = 411;

// Tab 3 额外按钮
const IDC_W_TOGGLE_HIDE: i32 = 315;

/// 设置面板配色板：深色 Graphite Ink / 浅色 Paper Mist 两套，运行时可切换。
/// `cr_*` 为 COLORREF（0x00BBGGRR，GDI 用），`argb_*` 为 GDI+ 的 0xAARRGGBB。
#[derive(Clone, Copy)]
struct Pal {
    cr_canvas: u32,
    cr_sidebar: u32,
    cr_card: u32,
    cr_text: u32,
    cr_muted: u32,
    cr_accent: u32,
    cr_disabled_text: u32,
    cr_danger_text: u32,
    cr_input: u32,
    argb_sidebar: u32,
    argb_divider: u32,
    argb_row_sep: u32,
    argb_card_bg: u32,
    argb_card_border: u32,
    argb_card_shadow: u32,
    argb_card_hilite: u32,
    argb_input_bg: u32,
    argb_input_border: u32,
    argb_seg_track: u32,
    argb_accent: u32,
    argb_accent_dark: u32,
    argb_accent_soft: u32,
    argb_toggle_off: u32,
    argb_btn_bg: u32,
    argb_btn_pressed: u32,
    argb_btn_border: u32,
    argb_danger_bg: u32,
    argb_danger_border: u32,
    argb_danger_pressed: u32,
    argb_btn_disabled_bg: u32,
    argb_btn_disabled_border: u32,
    argb_swatch_ring: u32,
    argb_knob: u32,
    argb_nav_icon: u32,
    /// 标题栏底色（DWM DWMWA_CAPTION_COLOR，COLORREF）
    caption: u32,
    /// 窗口描边（DWM DWMWA_BORDER_COLOR，COLORREF）
    border: u32,
}

/// 深色 Graphite Ink
const PAL_DARK: Pal = Pal {
    cr_canvas: 0x001E_1610,        // #10161E 画布
    cr_sidebar: 0x0026_1C14,       // #141C26 侧栏
    cr_card: 0x0028_1E16,          // #161E28 卡片
    cr_text: 0x00F6_EFE9,          // #E9EFF6 主文字
    cr_muted: 0x00C7_B6A7,         // #A7B6C7 次文字
    cr_accent: 0x00FF_9E5E,        // #5E9EFF 强调色
    cr_disabled_text: 0x009A_8878, // #78889A
    cr_danger_text: 0x0094_8AF0,   // #F08A94
    cr_input: 0x001D_150F,         // #0F151D 输入框底色
    argb_sidebar: 0xFF14_1C26,
    argb_divider: 0xFF21_2B38,
    argb_row_sep: 0xFF1F_2937,
    argb_card_bg: 0xFF16_1E28,
    argb_card_border: 0xFF2A_3546,
    argb_card_shadow: 0x1A00_0000,
    argb_card_hilite: 0x12FF_FFFF,
    argb_input_bg: 0xFF0F_151D,
    argb_input_border: 0xFF30_3D4F,
    argb_seg_track: 0xFF11_1821,
    argb_accent: 0xFF5E_9EFF,
    argb_accent_dark: 0xFF46_82F0,
    argb_accent_soft: 0xFF1F_2C41,
    argb_toggle_off: 0xFF3A_4757,
    argb_btn_bg: 0xFF1B_2431,
    argb_btn_pressed: 0xFF27_323F,
    argb_btn_border: 0xFF2E_3A4B,
    argb_danger_bg: 0xFF2B_1A20,
    argb_danger_border: 0xFF5C_2A33,
    argb_danger_pressed: 0xFF3A_2229,
    argb_btn_disabled_bg: 0xFF17_1F29,
    argb_btn_disabled_border: 0xFF23_2E3C,
    argb_swatch_ring: 0x40FF_FFFF,
    argb_knob: 0xFFF2_F6FA,
    argb_nav_icon: 0xFF8C_9CAC,
    caption: 0x0020_1710,          // #101720（标题栏比画布略亮）
    border: 0x0046_352A,           // #2A3546
};

/// 浅色 Paper Mist
const PAL_LIGHT: Pal = Pal {
    cr_canvas: 0x00FC_FAF7,        // #F7FAFC 画布（极浅灰蓝）
    cr_sidebar: 0x00FA_F6F3,       // #F3F6FA 侧栏
    cr_card: 0x00FF_FFFF,          // #FFFFFF 卡片
    cr_text: 0x0028_1810,          // #101828 主文字
    cr_muted: 0x0070_5A4A,         // #4A5A70 次文字
    cr_accent: 0x00EB_6F2F,        // #2F6FEB 强调色
    cr_disabled_text: 0x00A0_8A7B, // #7B8AA0
    cr_danger_text: 0x003E_2BD0,   // #D02B3E
    cr_input: 0x00FC_F9F7,         // #F7F9FC 输入框底色
    argb_sidebar: 0xFFF3_F6FA,
    argb_divider: 0xFFE1_E8F0,
    argb_row_sep: 0xFFEC_F1F6,
    argb_card_bg: 0xFFFF_FFFF,
    argb_card_border: 0xFFD9_E2EC,
    argb_card_shadow: 0x1400_0000,
    argb_card_hilite: 0x00FF_FFFF,
    argb_input_bg: 0xFFF7_F9FC,
    argb_input_border: 0xFFCF_D9E5,
    argb_seg_track: 0xFFEA_EFF5,
    argb_accent: 0xFF2F_6FEB,
    argb_accent_dark: 0xFF1F_5AD0,
    argb_accent_soft: 0xFFE3_EDFF,
    argb_toggle_off: 0xFFC6_D1DE,
    argb_btn_bg: 0xFFFF_FFFF,
    argb_btn_pressed: 0xFFEA_F0F7,
    argb_btn_border: 0xFFD6_E0EA,
    argb_danger_bg: 0xFFFD_ECEE,
    argb_danger_border: 0xFFF3_C3C8,
    argb_danger_pressed: 0xFFF7_D2D6,
    argb_btn_disabled_bg: 0xFFF1_F4F8,
    argb_btn_disabled_border: 0xFFE4_EBF2,
    argb_swatch_ring: 0x3300_0000,
    argb_knob: 0xFFFF_FFFF,
    argb_nav_icon: 0xFF6B_7B90,
    caption: 0x00FA_F6F3,          // #F3F6FA
    border: 0x00EC_E2D9,           // #D9E2EC
};

/// 当前生效的主题（0 = 深色，1 = 浅色），由 `apply_theme` 维护。
static THEME_LIGHT: AtomicUsize = AtomicUsize::new(0);

/// 读取当前配色板（Copy，无锁）。
fn pal() -> Pal {
    if THEME_LIGHT.load(Ordering::Relaxed) == 1 {
        PAL_LIGHT
    } else {
        PAL_DARK
    }
}

fn palette_of(light: bool) -> Pal {
    if light {
        PAL_LIGHT
    } else {
        PAL_DARK
    }
}

const SPEED_VALUES: [f32; 7] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
const SPEED_LABELS: [&str; 7] = [
    "0.25x（极慢）",
    "0.5x（慢速）",
    "0.75x（舒缓）",
    "1.0x（原速）",
    "1.25x（轻快）",
    "1.5x（加速）",
    "2.0x（倍速）",
];

const NAV_LABELS: [&str; 5] = [
    "动态壁纸",
    "鼠标互动",
    "任务栏美化",
    "桌面小部件",
    "常规设置",
];

const TAB_TITLES: [(&str, &str); 5] = [
    (
        "动态壁纸",
        "支持按显示器独立指定图片、视频、HTML 交互网页或纯色，精准同步原速并可调倍速",
    ),
    (
        "鼠标互动",
        "鼠标在桌面滑过时实时叠加涟漪、流光或星尘特效，静止自动省电休眠",
    ),
    (
        "任务栏美化",
        "自定义任务栏透明、磨砂或亚克力质感，退出时自动还原系统默认",
    ),
    (
        "桌面小部件",
        "管理桌面记事本、图标收纳盒（支持拖拽缩放）、时钟、天气与待办",
    ),
    ("常规设置", "配置开机自启与启动后的托盘静默行为"),
];

struct TabControls {
    pages: [Vec<HWND>; 5],
    card_labels: Vec<HWND>,
    muted_labels: Vec<HWND>,
}

/// 界面实时交互状态（供滑动开关、分段胶囊、取色按钮直接读写与重绘）。
struct UiState {
    per_monitor: bool,
    pause_fs: bool,
    wall_mode: WallpaperMode,
    wall_scale: ScaleMode,
    wall_color: u32,
    fx_enabled: bool,
    fx_kind: MouseEffectKind,
    fx_color: u32,
    tb_style: TaskbarStyle,
    tb_color_rgb: u32,
    tb_max_opaque: bool,
    w_accent_rgb: u32,
    w_header_rgb: u32,
    w_border_rgb: u32,
    w_bg_rgb: u32,
    autostart: bool,
    start_min: bool,
    ui_theme: UiTheme,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            per_monitor: true,
            pause_fs: true,
            wall_mode: WallpaperMode::Solid,
            wall_scale: ScaleMode::Fill,
            wall_color: 0x181A20,
            fx_enabled: true,
            fx_kind: MouseEffectKind::Ripple,
            fx_color: 0x60A5FA,
            tb_style: TaskbarStyle::Clear,
            tb_color_rgb: 0x181A20,
            tb_max_opaque: true,
            w_accent_rgb: 0x4EA1FF,
            w_header_rgb: 0,
            w_border_rgb: 0,
            w_bg_rgb: 0,
            autostart: false,
            start_min: false,
            ui_theme: UiTheme::Dark,
        }
    }
}

pub struct SettingsPanel {
    hwnd: AtomicUsize,
    dpi: AtomicI32,
    active_tab: AtomicI32,
    /// 标题栏悬停的按钮（0 = 无，1 = 最小化，2 = 关闭）
    title_hover: AtomicI32,
    shared: Arc<Mutex<Config>>,
    wallpaper: Arc<Mutex<Option<Arc<WallpaperLayer>>>>,
    taskbar: Arc<TaskbarManager>,
    draft_wallpaper: Mutex<WallpaperConfig>,
    monitors: Mutex<Vec<MonitorInfo>>,
    selected_mon_idx: AtomicI32,
    ui: Mutex<UiState>,
    controls: Mutex<TabControls>,
    custom_colors: Mutex<[COLORREF; 16]>,
    canvas_brush: AtomicUsize,
    card_brush: AtomicUsize,
    input_brush: AtomicUsize,
    font: HFONT,
    font_bold: HFONT,
    title_font: HFONT,
    brand_font: HFONT,
    small_font: HFONT,
}

unsafe impl Send for SettingsPanel {}
unsafe impl Sync for SettingsPanel {}

fn ensure_gdiplus() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| unsafe {
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let mut token: usize = 0;
        let _ = GdiplusStartup(&mut token, &input, std::ptr::null_mut());
    });
}

impl SettingsPanel {
    pub fn new(
        shared: Arc<Mutex<Config>>,
        wallpaper: Arc<Mutex<Option<Arc<WallpaperLayer>>>>,
        taskbar: Arc<TaskbarManager>,
    ) -> Result<Box<Self>, String> {
        ensure_gdiplus();
        let initial_wall = shared
            .lock()
            .map(|c| c.wallpaper.clone())
            .unwrap_or_default();
        let initial_monitors = enumerate_monitors();
        let initial_light = shared
            .lock()
            .map(|c| matches!(c.general.ui_theme, UiTheme::Light))
            .unwrap_or(false);
        THEME_LIGHT.store(if initial_light { 1 } else { 0 }, Ordering::Relaxed);
        let p0 = palette_of(initial_light);

        unsafe {
            let canvas_brush = CreateSolidBrush(COLORREF(p0.cr_canvas));
            let card_brush = CreateSolidBrush(COLORREF(p0.cr_card));
            let input_brush = CreateSolidBrush(COLORREF(p0.cr_input));
            let app_icon = load_app_icon(0);

            let cls_name = wide(PANEL_CLASS);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(panel_wnd_proc),
                hInstance: crate::win::module_instance(),
                hIcon: app_icon,
                hbrBackground: canvas_brush,
                lpszClassName: PCWSTR(cls_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let title = wide("DeskFX 设置");
            // 无边框弹窗：没有系统标题栏/边框，DWM 不会在顶部再画一条浅色标题栏，
            // 整个窗口（含圆角）都由面板自己绘制。WS_EX_APPWINDOW 保证它仍在任务栏和 Alt-Tab 里。
            let style = WS_POPUP.0;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0 | WS_EX_APPWINDOW.0),
                PCWSTR(cls_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(style),
                140,
                70,
                WIN_W,
                WIN_H,
                HWND(std::ptr::null_mut()),
                None,
                crate::win::module_instance(),
                None,
            )
            .map_err(|e| format!("创建设置面板失败: {e:?}"))?;

            // 标题栏与边框全部自绘（WM_NCCALCSIZE 把非客户区归零），
            // DWM 的深色标题栏/标题颜色/边框颜色在这里已经没有意义，只保留圆角兜底。
            let dark: u32 = if initial_light { 0 } else { 1 };
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );

            let dpi = (GetDpiForWindow(hwnd) as i32).max(96);
            let sc = |v: i32| v * dpi / 96;
            // 客户区覆盖整个窗口，所以窗口尺寸 = 面板尺寸 + 自绘标题栏
            let outer_w = sc(WIN_W);
            let outer_h = sc(WIN_H + TITLE_H);
            // 定位到鼠标所在显示器的中央，避免多屏时总弹在“别的那块屏的左上角”
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (mut px, mut py) = (140, 70);
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let work = mi.rcWork;
                px = work.left + ((work.right - work.left) - outer_w) / 2;
                py = work.top + ((work.bottom - work.top) - outer_h) / 2;
            }
            let _ = SetWindowPos(
                hwnd,
                HWND(std::ptr::null_mut()),
                px,
                py,
                outer_w,
                outer_h,
                SWP_NOZORDER,
            );

            // 客户区就是整窗，圆角半径可以直接等于想要的视觉圆角
            round_window_region(hwnd, sc(12));

            let font = make_font(-sc(14), 400);
            let font_bold = make_font(-sc(14), 600);
            let title_font = make_font(-sc(21), 600);
            let brand_font = make_font(-sc(18), 700);
            let small_font = make_font(-sc(12), 400);

            let mut panel = Box::new(Self {
                hwnd: AtomicUsize::new(hwnd.0 as usize),
                dpi: AtomicI32::new(dpi),
                active_tab: AtomicI32::new(0),
                title_hover: AtomicI32::new(0),
                shared,
                wallpaper,
                taskbar,
                draft_wallpaper: Mutex::new(initial_wall),
                monitors: Mutex::new(initial_monitors),
                selected_mon_idx: AtomicI32::new(0),
                ui: Mutex::new(UiState::default()),
                controls: Mutex::new(TabControls {
                    pages: Default::default(),
                    card_labels: Vec::new(),
                    muted_labels: Vec::new(),
                }),
                custom_colors: Mutex::new([COLORREF(0x00FF_FFFF); 16]),
                canvas_brush: AtomicUsize::new(canvas_brush.0 as usize),
                card_brush: AtomicUsize::new(card_brush.0 as usize),
                input_brush: AtomicUsize::new(input_brush.0 as usize),
                font,
                font_bold,
                title_font,
                brand_font,
                small_font,
            });

            SetWindowLongPtrW(
                hwnd,
                GWL_USERDATA,
                &mut *panel as *mut SettingsPanel as isize,
            );

            panel.build_controls(hwnd);
            panel.sync_from_config();
            panel.switch_tab(0);
            Ok(panel)
        }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd.load(Ordering::Relaxed) as *mut c_void)
    }


    fn canvas_brush(&self) -> HBRUSH {
        HBRUSH(self.canvas_brush.load(Ordering::Relaxed) as *mut c_void)
    }

    fn card_brush(&self) -> HBRUSH {
        HBRUSH(self.card_brush.load(Ordering::Relaxed) as *mut c_void)
    }

    fn input_brush(&self) -> HBRUSH {
        HBRUSH(self.input_brush.load(Ordering::Relaxed) as *mut c_void)
    }

    fn sc(&self, v: i32) -> i32 {
        v * self.dpi.load(Ordering::Relaxed) / 96
    }

    /// 自绘标题栏按钮命中测试（0 = 非按钮，1 = 最小化，2 = 关闭）。
    fn title_button_at(&self, x: i32, y: i32) -> i32 {
        if y < 0 || y >= self.sc(TITLE_H) {
            return 0;
        }
        let bw = self.sc(46);
        let close_right = self.sc(WIN_W) - self.sc(4);
        let close_left = close_right - bw;
        let min_left = close_left - bw;
        if x >= close_left && x < close_right {
            2
        } else if x >= min_left && x < close_left {
            1
        } else {
            0
        }
    }

    /// 更新标题栏悬停按钮，返回是否发生变化（变化时调用方负责重绘）。
    fn set_title_hover(&self, v: i32) -> bool {
        self.title_hover.swap(v, Ordering::Relaxed) != v
    }

    /// 切换界面主题：重建画刷、重设标题栏与原生控件主题，并整体重绘。
    pub fn apply_theme(&self, light: bool) {
        THEME_LIGHT.store(if light { 1 } else { 0 }, Ordering::Relaxed);
        let p = palette_of(light);
        let h = self.hwnd();
        if h.0.is_null() {
            return;
        }
        unsafe {
            let nb_canvas = CreateSolidBrush(COLORREF(p.cr_canvas));
            let nb_card = CreateSolidBrush(COLORREF(p.cr_card));
            let nb_input = CreateSolidBrush(COLORREF(p.cr_input));
            let old_canvas = self.canvas_brush();
            let old_card = self.card_brush();
            let old_input = self.input_brush();
            self.canvas_brush.store(nb_canvas.0 as usize, Ordering::Relaxed);
            self.card_brush.store(nb_card.0 as usize, Ordering::Relaxed);
            self.input_brush.store(nb_input.0 as usize, Ordering::Relaxed);
            // 窗口类背景刷同步换新，避免用到已删除的画刷
            let _ = SetClassLongPtrW(h, GCLP_HBRBACKGROUND, nb_canvas.0 as isize);
            if !old_canvas.0.is_null() {
                let _ = DeleteObject(old_canvas);
            }
            if !old_card.0.is_null() {
                let _ = DeleteObject(old_card);
            }
            if !old_input.0.is_null() {
                let _ = DeleteObject(old_input);
            }

            let dark: u32 = if light { 0 } else { 1 };
            let _ = DwmSetWindowAttribute(
                h,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let caption_color: u32 = p.caption;
            let _ = DwmSetWindowAttribute(
                h,
                DWMWA_CAPTION_COLOR,
                &caption_color as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let border_color: u32 = p.border;
            let _ = DwmSetWindowAttribute(
                h,
                DWMWA_BORDER_COLOR,
                &border_color as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );

            self.apply_control_themes(light);
            self.repaint_all();
        }
    }

    /// 让原生控件（下拉框 / 输入框 / 列表框）跟随当前主题。
    unsafe fn apply_control_themes(&self, light: bool) {
        let parent = self.hwnd();
        if parent.0.is_null() {
            return;
        }
        let (combo_theme, edit_theme) = if light {
            ("", "")
        } else {
            ("DarkMode_CFD", "DarkMode_Explorer")
        };
        for id in [
            IDC_MONITOR_SEL,
            IDC_SPEED,
            IDC_FPS,
            IDC_FX_INTENSITY,
            IDC_TB_ALPHA,
            IDC_WIDGET_KIND,
        ] {
            dark_control_theme(dlg(parent, id), combo_theme);
        }
        for id in [IDC_PATH, IDC_W_OPACITY, IDC_W_TODO, IDC_WIDGET_LIST] {
            dark_control_theme(dlg(parent, id), edit_theme);
        }
    }

    /// 主题切换后整体重绘（窗口 + 全部子控件）。
    fn repaint_all(&self) {
        let h = self.hwnd();
        unsafe {
            let list: Vec<HWND> = {
                let c = self.controls.lock().unwrap();
                c.pages
                    .iter()
                    .flatten()
                    .copied()
                    .chain(c.card_labels.iter().copied())
                    .chain(c.muted_labels.iter().copied())
                    .collect()
            };
            for c in list {
                let _ = InvalidateRect(c, None, BOOL(1));
            }
            for id in [IDC_STATUS, IDC_APPLY, IDC_CLOSE] {
                let _ = InvalidateRect(dlg(h, id), None, BOOL(1));
            }
            let _ = InvalidateRect(h, None, BOOL(1));
        }
    }

    pub fn show(&self) {
        self.sync_from_config();
        let h = self.hwnd();
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
            let _ = InvalidateRect(h, None, BOOL(1));
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_HIDE);
        }
    }

    fn switch_tab(&self, tab: i32) {
        let tab = tab.clamp(0, 4);
        self.active_tab.store(tab, Ordering::Relaxed);
        let controls = self.controls.lock().unwrap();
        unsafe {
            for (idx, list) in controls.pages.iter().enumerate() {
                let cmd = if idx as i32 == tab { SW_SHOW } else { SW_HIDE };
                for &child in list {
                    let _ = ShowWindow(child, cmd);
                }
            }
            let h = self.hwnd();
            for i in 0..5 {
                let btn = dlg(h, IDC_NAV_WALLPAPER + i);
                if !btn.0.is_null() {
                    let _ = InvalidateRect(btn, None, BOOL(1));
                }
            }
            let _ = InvalidateRect(h, None, BOOL(1));
        }
    }

    fn set_status(&self, msg: &str) {
        unsafe {
            set_text(self.hwnd(), IDC_STATUS, msg);
        }
    }

    fn sync_from_config(&self) {
        let cfg = match self.shared.lock() {
            Ok(c) => c.clone(),
            Err(_) => return,
        };
        let monitors = enumerate_monitors();
        *self.monitors.lock().unwrap() = monitors.clone();
        *self.draft_wallpaper.lock().unwrap() = cfg.wallpaper.clone();
        self.selected_mon_idx.store(0, Ordering::Relaxed);
        let theme = cfg.general.ui_theme;

        {
            let mut ui = self.ui.lock().unwrap();
            ui.per_monitor = cfg.wallpaper.per_monitor;
            ui.pause_fs = cfg.general.pause_when_fullscreen;
            ui.fx_enabled = cfg.wallpaper.mouse_effect.enabled;
            ui.fx_kind = cfg.wallpaper.mouse_effect.kind;
            ui.fx_color = cfg.wallpaper.mouse_effect.color & 0x00FF_FFFF;
            ui.tb_style = cfg.taskbar.style;
            ui.tb_color_rgb = cfg.taskbar.color & 0x00FF_FFFF;
            ui.tb_max_opaque = cfg.taskbar.opaque_when_maximized;
            ui.autostart = cfg.general.autostart;
            ui.start_min = cfg.general.start_minimized;
            ui.ui_theme = cfg.general.ui_theme;
        }

        // 配置中的界面主题与当前生效主题不一致时同步切换
        if (THEME_LIGHT.load(Ordering::Relaxed) == 1) != matches!(theme, UiTheme::Light) {
            self.apply_theme(matches!(theme, UiTheme::Light));
        }

        let h = self.hwnd();
        unsafe {
            let mon_cb = dlg(h, IDC_MONITOR_SEL);
            SendMessageW(mon_cb, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
            let default_label = wide("全部显示器（默认规则）");
            SendMessageW(
                mon_cb,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(default_label.as_ptr() as isize),
            );
            for m in &monitors {
                let mut label = m.display_label();
                if cfg.wallpaper.monitors.contains_key(&m.device) {
                    label.push_str("  [已自定义]");
                }
                let w = wide(&label);
                SendMessageW(mon_cb, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
            }
            SendMessageW(mon_cb, CB_SETCURSEL, WPARAM(0), LPARAM(0));

            self.load_monitor_fields(0);

            // 鼠标互动强度
            let int_idx = if cfg.wallpaper.mouse_effect.intensity < 0.6 {
                0
            } else if cfg.wallpaper.mouse_effect.intensity < 1.0 {
                1
            } else {
                2
            };
            SendMessageW(dlg(h, IDC_FX_INTENSITY), CB_SETCURSEL, WPARAM(int_idx), LPARAM(0));

            // 任务栏透明度
            let alpha_pct = ((cfg.taskbar.color >> 24) * 100 / 255).min(100);
            let alpha_idx = match alpha_pct {
                0..=30 => 0,
                31..=55 => 1,
                56..=78 => 2,
                79..=92 => 3,
                _ => 4,
            };
            SendMessageW(dlg(h, IDC_TB_ALPHA), CB_SETCURSEL, WPARAM(alpha_idx), LPARAM(0));

            self.refresh_widget_list(&cfg);
            self.invalidate_all_ownerdraw();
        }
    }

    unsafe fn invalidate_all_ownerdraw(&self) {
        let h = self.hwnd();
        let ids = [
            IDC_PER_MONITOR,
            IDC_PAUSE_FS,
            IDC_MODE_IMG,
            IDC_MODE_VID,
            IDC_MODE_WEB,
            IDC_MODE_SOLID,
            IDC_SCALE_FILL,
            IDC_SCALE_FIT,
            IDC_SCALE_STRETCH,
            IDC_COLOR_BTN,
            IDC_FX_ENABLE,
            IDC_FX_RIPPLE,
            IDC_FX_GLOW,
            IDC_FX_SPARKLE,
            IDC_FX_COLOR_BTN,
            IDC_TB_NORMAL,
            IDC_TB_CLEAR,
            IDC_TB_BLUR,
            IDC_TB_ACRYLIC,
            IDC_TB_OPAQUE,
            IDC_TB_COLOR_BTN,
            IDC_TB_MAX_OPAQUE,
            IDC_W_ACCENT_BTN,
            IDC_AUTOSTART,
            IDC_START_MIN,
        ];
        for id in ids {
            let c = dlg(h, id);
            if !c.0.is_null() {
                let _ = InvalidateRect(c, None, BOOL(1));
            }
        }
    }

    unsafe fn load_monitor_fields(&self, mon_idx: i32) {
        let (src, has_override) = {
            let draft = self.draft_wallpaper.lock().unwrap();
            let monitors = self.monitors.lock().unwrap();
            if mon_idx <= 0 {
                (draft.default_source(), false)
            } else if let Some(m) = monitors.get((mon_idx - 1) as usize) {
                let has_ov = draft.monitors.contains_key(&m.device);
                (draft.effective_for_monitor(&m.device), has_ov)
            } else {
                (draft.default_source(), false)
            }
        };

        {
            let mut ui = self.ui.lock().unwrap();
            ui.wall_mode = src.mode;
            ui.wall_scale = src.scale;
            ui.wall_color = src.color & 0x00FF_FFFF;
        }

        let h = self.hwnd();
        set_text(h, IDC_PATH, &src.path);

        let speed_idx = SPEED_VALUES
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                ((*a) - src.speed)
                    .abs()
                    .partial_cmp(&((*b) - src.speed).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(3);
        SendMessageW(dlg(h, IDC_SPEED), CB_SETCURSEL, WPARAM(speed_idx), LPARAM(0));

        let fps_idx = match src.fps {
            15 => 0,
            24 => 1,
            30 => 2,
            60 => 3,
            _ => 2,
        };
        SendMessageW(dlg(h, IDC_FPS), CB_SETCURSEL, WPARAM(fps_idx), LPARAM(0));

        let _ = EnableWindow(
            dlg(h, IDC_MONITOR_RESET),
            BOOL::from(mon_idx > 0 && has_override),
        );
        for id in [
            IDC_MODE_IMG,
            IDC_MODE_VID,
            IDC_MODE_WEB,
            IDC_MODE_SOLID,
            IDC_SCALE_FILL,
            IDC_SCALE_FIT,
            IDC_SCALE_STRETCH,
            IDC_COLOR_BTN,
            IDC_MONITOR_RESET,
        ] {
            let _ = InvalidateRect(dlg(h, id), None, BOOL(1));
        }
    }

    unsafe fn stash_current_monitor_fields(&self, mon_idx: i32) {
        let h = self.hwnd();
        let path = read_text(dlg(h, IDC_PATH));
        let speed_idx = SendMessageW(dlg(h, IDC_SPEED), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
        let speed = SPEED_VALUES.get(speed_idx).copied().unwrap_or(1.0);
        let fps = match SendMessageW(dlg(h, IDC_FPS), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 {
            0 => 15,
            1 => 24,
            2 => 30,
            3 => 60,
            _ => 30,
        };
        let (mode, scale, color, per_monitor) = {
            let ui = self.ui.lock().unwrap();
            (
                ui.wall_mode,
                ui.wall_scale,
                0xFF00_0000 | (ui.wall_color & 0x00FF_FFFF),
                ui.per_monitor,
            )
        };

        let mut draft = self.draft_wallpaper.lock().unwrap();
        draft.per_monitor = per_monitor;

        if mon_idx == 0 {
            draft.mode = mode;
            draft.scale = scale;
            draft.path = path;
            draft.fps = fps;
            draft.speed = speed;
            draft.color = color;
        } else if let Some(m) = self.monitors.lock().unwrap().get((mon_idx - 1) as usize) {
            let base = draft.default_source();
            let candidate = MonitorWallpaperConfig {
                mode,
                path,
                color,
                scale,
                fps,
                speed,
                paused: false,
            };
            if candidate == base {
                draft.monitors.remove(&m.device);
            } else {
                draft.monitors.insert(m.device.clone(), candidate);
            }
        }
    }

    unsafe fn refresh_monitor_combo_labels(&self) {
        let h = self.hwnd();
        let mon_cb = dlg(h, IDC_MONITOR_SEL);
        let sel = self.selected_mon_idx.load(Ordering::Relaxed);
        let monitors = self.monitors.lock().unwrap().clone();
        let draft = self.draft_wallpaper.lock().unwrap().clone();
        SendMessageW(mon_cb, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let default_label = wide("全部显示器（默认规则）");
        SendMessageW(
            mon_cb,
            CB_ADDSTRING,
            WPARAM(0),
            LPARAM(default_label.as_ptr() as isize),
        );
        for m in &monitors {
            let mut label = m.display_label();
            if draft.monitors.contains_key(&m.device) {
                label.push_str("  [已自定义]");
            }
            let w = wide(&label);
            SendMessageW(mon_cb, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
        }
        SendMessageW(mon_cb, CB_SETCURSEL, WPARAM(sel.max(0) as usize), LPARAM(0));
    }

    unsafe fn pick_color_dialog(&self, current_rgb: u32) -> Option<u32> {
        let mut custom = self.custom_colors.lock().unwrap();
        // COLORREF = 0x00BBGGRR
        let r = (current_rgb >> 16) & 0xFF;
        let g = (current_rgb >> 8) & 0xFF;
        let b = current_rgb & 0xFF;
        let mut cc = CHOOSECOLORW {
            lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
            hwndOwner: self.hwnd(),
            rgbResult: COLORREF(r | (g << 8) | (b << 16)),
            lpCustColors: custom.as_mut_ptr(),
            Flags: CC_FULLOPEN | CC_RGBINIT,
            ..Default::default()
        };
        if ChooseColorW(&mut cc).as_bool() {
            let cr = cc.rgbResult.0;
            let nr = cr & 0xFF;
            let ng = (cr >> 8) & 0xFF;
            let nb = (cr >> 16) & 0xFF;
            Some((nr << 16) | (ng << 8) | nb)
        } else {
            None
        }
    }

    unsafe fn refresh_widget_list(&self, cfg: &Config) {
        let h = self.hwnd();
        let lb = dlg(h, IDC_WIDGET_LIST);
        let prev_sel = SendMessageW(lb, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
        SendMessageW(lb, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for (i, w) in cfg.widgets.iter().enumerate() {
            let extra = match w.kind {
                WidgetKind::Note => format!("「{}」", w.title),
                WidgetKind::Folder => format!("「{}」{} 项", w.title, w.items.len()),
                WidgetKind::Dirs => {
                    let view = match w.dir_view {
                        crate::config::DirViewMode::Grid => "图标",
                        crate::config::DirViewMode::List => "列表",
                    };
                    if w.note.trim().is_empty() {
                        format!("未绑定 ({view})")
                    } else {
                        format!("「{}」({view})", w.title)
                    }
                }
                WidgetKind::Todo => format!("{} 项", w.items.len()),
                _ => format!("{}×{}", w.w, w.h),
            };
            let text = format!("#{}  {}  ·  {}", i + 1, w.kind.label(), extra);
            let text = if w.hidden {
                format!("{text}   [已隐藏]")
            } else {
                text
            };
            let ws = wide(&text);
            SendMessageW(lb, LB_ADDSTRING, WPARAM(0), LPARAM(ws.as_ptr() as isize));
        }
        if !cfg.widgets.is_empty() {
            let sel = if prev_sel >= 0 && (prev_sel as usize) < cfg.widgets.len() {
                prev_sel as usize
            } else {
                0
            };
            SendMessageW(lb, LB_SETCURSEL, WPARAM(sel), LPARAM(0));
            self.load_widget_editor(&cfg.widgets[sel]);
        } else {
            set_text(h, IDC_W_OPACITY, "75");
            set_text(h, IDC_W_TODO, "");
        }
        self.refresh_hide_button();
    }

    /// 根据列表当前选中项，把“隐藏 / 恢复”按钮改成正确的动作文案。
    unsafe fn refresh_hide_button(&self) {
        let h = self.hwnd();
        if h.0.is_null() {
            return;
        }
        let idx = SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
        let hidden = if idx >= 0 {
            self.shared
                .lock()
                .map(|c| c.widgets.get(idx as usize).map(|w| w.hidden).unwrap_or(false))
                .unwrap_or(false)
        } else {
            false
        };
        set_text(h, IDC_W_TOGGLE_HIDE, if hidden { "恢复" } else { "隐藏" });
        let _ = InvalidateRect(dlg(h, IDC_W_TOGGLE_HIDE), None, BOOL(1));
    }

    unsafe fn load_widget_editor(&self, w: &WidgetConfig) {
        let h = self.hwnd();
        let pct = (w.opacity.clamp(0.0, 1.0) * 100.0).round() as i32;
        set_text(h, IDC_W_OPACITY, &pct.to_string());
        {
            let mut ui = self.ui.lock().unwrap();
            ui.w_accent_rgb = w.accent & 0x00FF_FFFF;
            ui.w_header_rgb = if w.header_color != 0 {
                w.header_color
            } else {
                0
            };
            ui.w_border_rgb = if w.border_color != 0 {
                w.border_color
            } else {
                0
            };
            ui.w_bg_rgb = if w.bg_color != 0 { w.bg_color } else { 0 };
        }
        for bid in [
            IDC_W_ACCENT_BTN,
            IDC_W_HEADER_BTN,
            IDC_W_BORDER_BTN,
            IDC_W_BG_BTN,
        ] {
            let _ = InvalidateRect(dlg(h, bid), None, BOOL(1));
        }
        let field = match w.kind {
            WidgetKind::Note | WidgetKind::Folder => w.title.clone(),
            WidgetKind::Dirs => w.note.clone(),
            WidgetKind::Todo => w.items.join("；"),
            _ => String::new(),
        };
        set_text(h, IDC_W_TODO, &field);
    }

    unsafe fn on_command(&self, id: i32, notify: u16) {
        let h = self.hwnd();
        match id {
            IDC_NAV_WALLPAPER..=IDC_NAV_GENERAL => {
                self.switch_tab(id - IDC_NAV_WALLPAPER);
            }
            IDC_PER_MONITOR => {
                let mut ui = self.ui.lock().unwrap();
                ui.per_monitor = !ui.per_monitor;
                drop(ui);
                let _ = InvalidateRect(dlg(h, IDC_PER_MONITOR), None, BOOL(1));
            }
            IDC_PAUSE_FS => {
                let mut ui = self.ui.lock().unwrap();
                ui.pause_fs = !ui.pause_fs;
                drop(ui);
                let _ = InvalidateRect(dlg(h, IDC_PAUSE_FS), None, BOOL(1));
            }
            IDC_MODE_IMG | IDC_MODE_VID | IDC_MODE_WEB | IDC_MODE_SOLID => {
                let mode = match id {
                    IDC_MODE_IMG => WallpaperMode::Image,
                    IDC_MODE_VID => WallpaperMode::Video,
                    IDC_MODE_WEB => WallpaperMode::Web,
                    _ => WallpaperMode::Solid,
                };
                self.ui.lock().unwrap().wall_mode = mode;
                for bid in [IDC_MODE_IMG, IDC_MODE_VID, IDC_MODE_WEB, IDC_MODE_SOLID] {
                    let _ = InvalidateRect(dlg(h, bid), None, BOOL(1));
                }
            }
            IDC_SCALE_FILL | IDC_SCALE_FIT | IDC_SCALE_STRETCH => {
                let scale = match id {
                    IDC_SCALE_FILL => ScaleMode::Fill,
                    IDC_SCALE_FIT => ScaleMode::Fit,
                    _ => ScaleMode::Stretch,
                };
                self.ui.lock().unwrap().wall_scale = scale;
                for bid in [IDC_SCALE_FILL, IDC_SCALE_FIT, IDC_SCALE_STRETCH] {
                    let _ = InvalidateRect(dlg(h, bid), None, BOOL(1));
                }
            }
            IDC_COLOR_BTN => {
                let cur = self.ui.lock().unwrap().wall_color;
                if let Some(rgb) = self.pick_color_dialog(cur) {
                    self.ui.lock().unwrap().wall_color = rgb;
                    let _ = InvalidateRect(dlg(h, IDC_COLOR_BTN), None, BOOL(1));
                }
            }
            IDC_FX_ENABLE => {
                let mut ui = self.ui.lock().unwrap();
                ui.fx_enabled = !ui.fx_enabled;
                drop(ui);
                let _ = InvalidateRect(dlg(h, IDC_FX_ENABLE), None, BOOL(1));
            }
            IDC_FX_RIPPLE | IDC_FX_GLOW | IDC_FX_SPARKLE => {
                let kind = match id {
                    IDC_FX_RIPPLE => MouseEffectKind::Ripple,
                    IDC_FX_GLOW => MouseEffectKind::Glow,
                    _ => MouseEffectKind::Sparkle,
                };
                self.ui.lock().unwrap().fx_kind = kind;
                for bid in [IDC_FX_RIPPLE, IDC_FX_GLOW, IDC_FX_SPARKLE] {
                    let _ = InvalidateRect(dlg(h, bid), None, BOOL(1));
                }
            }
            IDC_FX_COLOR_BTN => {
                let cur = self.ui.lock().unwrap().fx_color;
                if let Some(rgb) = self.pick_color_dialog(cur) {
                    self.ui.lock().unwrap().fx_color = rgb;
                    let _ = InvalidateRect(dlg(h, IDC_FX_COLOR_BTN), None, BOOL(1));
                }
            }
            IDC_TB_NORMAL | IDC_TB_CLEAR | IDC_TB_BLUR | IDC_TB_ACRYLIC | IDC_TB_OPAQUE => {
                let style = match id {
                    IDC_TB_NORMAL => TaskbarStyle::Normal,
                    IDC_TB_CLEAR => TaskbarStyle::Clear,
                    IDC_TB_BLUR => TaskbarStyle::Blur,
                    IDC_TB_ACRYLIC => TaskbarStyle::Acrylic,
                    _ => TaskbarStyle::Opaque,
                };
                self.ui.lock().unwrap().tb_style = style;
                for bid in [
                    IDC_TB_NORMAL,
                    IDC_TB_CLEAR,
                    IDC_TB_BLUR,
                    IDC_TB_ACRYLIC,
                    IDC_TB_OPAQUE,
                ] {
                    let _ = InvalidateRect(dlg(h, bid), None, BOOL(1));
                }
            }
            IDC_TB_COLOR_BTN => {
                let cur = self.ui.lock().unwrap().tb_color_rgb;
                if let Some(rgb) = self.pick_color_dialog(cur) {
                    self.ui.lock().unwrap().tb_color_rgb = rgb;
                    let _ = InvalidateRect(dlg(h, IDC_TB_COLOR_BTN), None, BOOL(1));
                }
            }
            IDC_TB_MAX_OPAQUE => {
                let mut ui = self.ui.lock().unwrap();
                ui.tb_max_opaque = !ui.tb_max_opaque;
                drop(ui);
                let _ = InvalidateRect(dlg(h, IDC_TB_MAX_OPAQUE), None, BOOL(1));
            }
            IDC_W_ACCENT_BTN => {
                let cur = self.ui.lock().unwrap().w_accent_rgb;
                if let Some(rgb) = self.pick_color_dialog(cur) {
                    self.ui.lock().unwrap().w_accent_rgb = rgb;
                    let _ = InvalidateRect(dlg(h, IDC_W_ACCENT_BTN), None, BOOL(1));
                }
            }
            IDC_W_HEADER_BTN => {
                let cur = {
                    let v = self.ui.lock().unwrap().w_header_rgb;
                    if v != 0 { v & 0x00FF_FFFF } else { 0xF4F7FB }
                };
                if let Some(rgb) = self.pick_color_dialog(cur) {
                    self.ui.lock().unwrap().w_header_rgb = 0xFF00_0000 | (rgb & 0x00FF_FFFF);
                    let _ = InvalidateRect(dlg(h, IDC_W_HEADER_BTN), None, BOOL(1));
                }
            }
            IDC_W_BORDER_BTN => {
                let cur = {
                    let v = self.ui.lock().unwrap().w_border_rgb;
                    if v != 0 { v & 0x00FF_FFFF } else { 0xF8FAFC }
                };
                if let Some(rgb) = self.pick_color_dialog(cur) {
                    self.ui.lock().unwrap().w_border_rgb = 0xFF00_0000 | (rgb & 0x00FF_FFFF);
                    let _ = InvalidateRect(dlg(h, IDC_W_BORDER_BTN), None, BOOL(1));
                }
            }
            IDC_W_BG_BTN => {
                let cur = {
                    let v = self.ui.lock().unwrap().w_bg_rgb;
                    if v != 0 { v & 0x00FF_FFFF } else { 0xF8FAFC }
                };
                if let Some(rgb) = self.pick_color_dialog(cur) {
                    self.ui.lock().unwrap().w_bg_rgb = 0xFF00_0000 | (rgb & 0x00FF_FFFF);
                    let _ = InvalidateRect(dlg(h, IDC_W_BG_BTN), None, BOOL(1));
                }
            }
            IDC_W_COLOR_RESET => {
                {
                    let mut ui = self.ui.lock().unwrap();
                    ui.w_header_rgb = 0;
                    ui.w_border_rgb = 0;
                    ui.w_bg_rgb = 0;
                }
                for bid in [IDC_W_HEADER_BTN, IDC_W_BORDER_BTN, IDC_W_BG_BTN] {
                    let _ = InvalidateRect(dlg(h, bid), None, BOOL(1));
                }
            }
            IDC_THEME_DARK | IDC_THEME_LIGHT => {
                let theme = if id == IDC_THEME_LIGHT {
                    UiTheme::Light
                } else {
                    UiTheme::Dark
                };
                self.ui.lock().unwrap().ui_theme = theme;
                {
                    let mut cfg = self.shared.lock().unwrap();
                    cfg.general.ui_theme = theme;
                }
                crate::app::save_config();
                self.apply_theme(theme == UiTheme::Light);
                for bid in [IDC_THEME_DARK, IDC_THEME_LIGHT] {
                    let _ = InvalidateRect(dlg(h, bid), None, BOOL(1));
                }
                self.set_status(if theme == UiTheme::Light {
                    "已切换到浅色主题（可随时切回深色）"
                } else {
                    "已切换到深色主题"
                });
            }
            IDC_AUTOSTART => {
                let mut ui = self.ui.lock().unwrap();
                ui.autostart = !ui.autostart;
                drop(ui);
                let _ = InvalidateRect(dlg(h, IDC_AUTOSTART), None, BOOL(1));
            }
            IDC_START_MIN => {
                let mut ui = self.ui.lock().unwrap();
                ui.start_min = !ui.start_min;
                drop(ui);
                let _ = InvalidateRect(dlg(h, IDC_START_MIN), None, BOOL(1));
            }
            IDC_MONITOR_SEL if notify == CBN_SELCHANGE as u16 => {
                let old_idx = self.selected_mon_idx.load(Ordering::Relaxed);
                let new_idx =
                    SendMessageW(dlg(h, IDC_MONITOR_SEL), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0
                        as i32;
                if new_idx >= 0 && new_idx != old_idx {
                    self.stash_current_monitor_fields(old_idx);
                    self.selected_mon_idx.store(new_idx, Ordering::Relaxed);
                    self.refresh_monitor_combo_labels();
                    self.load_monitor_fields(new_idx);
                }
            }
            IDC_MONITOR_RESET => {
                let cur_idx = self.selected_mon_idx.load(Ordering::Relaxed);
                if cur_idx > 0 {
                    if let Some(m) = self.monitors.lock().unwrap().get((cur_idx - 1) as usize) {
                        self.draft_wallpaper.lock().unwrap().monitors.remove(&m.device);
                    }
                    self.refresh_monitor_combo_labels();
                    self.load_monitor_fields(cur_idx);
                    self.set_status("已恢复该显示器使用默认壁纸");
                }
            }
            IDC_BROWSE => {
                if let Some(path) = open_file_dialog(h) {
                    set_text(h, IDC_PATH, &path);
                    let ext = std::path::Path::new(&path)
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let mode = if matches!(ext.as_str(), "mp4" | "mkv" | "webm" | "mov" | "avi") {
                        WallpaperMode::Video
                    } else if matches!(ext.as_str(), "html" | "htm") {
                        WallpaperMode::Web
                    } else {
                        WallpaperMode::Image
                    };
                    self.ui.lock().unwrap().wall_mode = mode;
                    for bid in [IDC_MODE_IMG, IDC_MODE_VID, IDC_MODE_WEB, IDC_MODE_SOLID] {
                        let _ = InvalidateRect(dlg(h, bid), None, BOOL(1));
                    }
                }
            }
            IDC_ADD_WIDGET => {
                let kind_idx =
                    SendMessageW(dlg(h, IDC_WIDGET_KIND), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0
                        as usize;
                let kind = WidgetKind::ALL.get(kind_idx).copied().unwrap_or(WidgetKind::Note);
                let mut cfg = self.shared.lock().unwrap();
                let n = cfg.widgets.len() as i32;
                cfg.widgets
                    .push(WidgetConfig::new(kind, 80 + n * 28, 80 + n * 28));
                let snapshot = cfg.clone();
                drop(cfg);
                crate::app::save_config();
                crate::app::notify_config_changed();
                self.refresh_widget_list(&snapshot);
                self.set_status(&format!("已添加「{}」到桌面", kind.label()));
            }
            IDC_REMOVE_WIDGET => {
                let idx =
                    SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                if idx >= 0 {
                    let mut cfg = self.shared.lock().unwrap();
                    let mut vault_items = Vec::new();
                    if (idx as usize) < cfg.widgets.len() {
                        let removed = cfg.widgets.remove(idx as usize);
                        if removed.kind == WidgetKind::Folder {
                            if removed.collapsed && !removed.items.is_empty() {
                                let rect = windows::Win32::Foundation::RECT {
                                    left: removed.x,
                                    top: removed.y,
                                    right: removed.x + removed.w,
                                    bottom: removed.y + removed.h.max(120),
                                };
                                let _ = crate::widget::desktop_icons::recall_items_to_fence(
                                    &removed.items,
                                    rect,
                                    crate::widget::kinds::FOLDER_HEADER_H,
                                );
                            }
                            vault_items = removed
                                .items
                                .into_iter()
                                .filter(|s| s.contains("\\DeskFX\\vault\\"))
                                .collect();
                        }
                    }
                    let snapshot = cfg.clone();
                    drop(cfg);
                    for p in vault_items {
                        crate::widget::window::restore_from_vault(&p);
                    }
                    crate::app::save_config();
                    crate::app::notify_config_changed();
                    self.refresh_widget_list(&snapshot);
                    self.set_status("已移除所选桌面小部件");
                }
            }
            IDC_WIDGET_LIST if notify == LBN_SELCHANGE as u16 => {
                let idx =
                    SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                if idx >= 0 {
                    if let Ok(cfg) = self.shared.lock() {
                        if let Some(w) = cfg.widgets.get(idx as usize) {
                            self.load_widget_editor(w);
                        }
                    }
                }
                self.refresh_hide_button();
            }
            IDC_W_UPDATE => {
                let idx =
                    SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                if idx >= 0 {
                    let mut cfg = self.shared.lock().unwrap();
                    let (accent_rgb, header_argb, border_argb, bg_argb) = {
                        let ui = self.ui.lock().unwrap();
                        (ui.w_accent_rgb, ui.w_header_rgb, ui.w_border_rgb, ui.w_bg_rgb)
                    };
                    if let Some(w) = cfg.widgets.get_mut(idx as usize) {
                        if let Ok(pct) = read_text(dlg(h, IDC_W_OPACITY)).trim().parse::<f32>() {
                            w.opacity = (pct / 100.0).clamp(0.1, 1.0);
                        }
                        w.accent = 0xFF00_0000 | (accent_rgb & 0x00FF_FFFF);
                        w.header_color = header_argb;
                        w.border_color = border_argb;
                        w.bg_color = bg_argb;
                        let raw = read_text(dlg(h, IDC_W_TODO));
                        match w.kind {
                            WidgetKind::Note | WidgetKind::Folder => {
                                if !raw.trim().is_empty() {
                                    w.title = raw.trim().to_string();
                                }
                            }
                            WidgetKind::Dirs => {
                                let trimmed = raw.trim().trim_matches('"').to_string();
                                if !trimmed.is_empty() {
                                    w.note = trimmed.clone();
                                    if let Some(name) = std::path::Path::new(&trimmed)
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        w.title = name.to_string();
                                    }
                                }
                            }
                            WidgetKind::Todo => {
                                w.items = raw
                                    .split([';', '；', '\n'])
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                w.done.resize(w.items.len(), false);
                            }
                            _ => {}
                        }
                    }
                    let snapshot = cfg.clone();
                    drop(cfg);
                    crate::app::save_config();
                    crate::app::notify_config_changed();
                    self.refresh_widget_list(&snapshot);
                    self.set_status("已更新当前小部件属性与配色");
                }
            }
            IDC_W_APPLY_KIND | IDC_W_APPLY_ALL => {
                let apply_all = id == IDC_W_APPLY_ALL;
                let idx =
                    SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                let mut cfg = self.shared.lock().unwrap();
                let target_kind = if apply_all {
                    None
                } else {
                    cfg.widgets.get(idx.max(0) as usize).map(|w| w.kind)
                };
                if apply_all || target_kind.is_some() {
                    let (accent_rgb, header_argb, border_argb, bg_argb) = {
                        let ui = self.ui.lock().unwrap();
                        (ui.w_accent_rgb, ui.w_header_rgb, ui.w_border_rgb, ui.w_bg_rgb)
                    };
                    let opacity_opt = read_text(dlg(h, IDC_W_OPACITY))
                        .trim()
                        .parse::<f32>()
                        .ok()
                        .map(|pct| (pct / 100.0).clamp(0.1, 1.0));
                    let mut count = 0usize;
                    for w in &mut cfg.widgets {
                        if target_kind.map(|k| w.kind == k).unwrap_or(true) {
                            w.accent = 0xFF00_0000 | (accent_rgb & 0x00FF_FFFF);
                            w.header_color = header_argb;
                            w.border_color = border_argb;
                            w.bg_color = bg_argb;
                            if let Some(op) = opacity_opt {
                                w.opacity = op;
                            }
                            count += 1;
                        }
                    }
                    let snapshot = cfg.clone();
                    drop(cfg);
                    crate::app::save_config();
                    crate::app::notify_config_changed();
                    self.refresh_widget_list(&snapshot);
                    if let Some(kind) = target_kind {
                        self.set_status(&format!(
                            "已将配色统一应用到 {} 个「{}」",
                            count,
                            kind.label()
                        ));
                    } else {
                        self.set_status(&format!("已将配色统一应用到全部 {} 个小部件", count));
                    }
                }
            }
            IDC_W_TOGGLE_HIDE => {
                let idx =
                    SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                if idx >= 0 {
                    let (snapshot, now_hidden, label) = {
                        let mut cfg = self.shared.lock().unwrap();
                        let mut now_hidden = false;
                        let mut label = String::new();
                        if let Some(w) = cfg.widgets.get_mut(idx as usize) {
                            w.hidden = !w.hidden;
                            now_hidden = w.hidden;
                            label = w.kind.label().to_string();
                        }
                        (cfg.clone(), now_hidden, label)
                    };
                    crate::app::save_config();
                    crate::app::notify_config_changed();
                    self.refresh_widget_list(&snapshot);
                    let msg = if now_hidden {
                        format!("已隐藏「{label}」，可在本列表选中后点“恢复”重新显示")
                    } else {
                        format!("已重新显示「{label}」")
                    };
                    self.set_status(&msg);
                }
            }
            IDC_APPLY => self.apply_from_ui(),
            IDC_CLOSE => self.hide(),
            _ => {}
        }
    }

    unsafe fn apply_from_ui(&self) {
        let h = self.hwnd();
        let cur_mon_idx = self.selected_mon_idx.load(Ordering::Relaxed);
        self.stash_current_monitor_fields(cur_mon_idx);
        self.refresh_monitor_combo_labels();

        let fx_intensity = match SendMessageW(dlg(h, IDC_FX_INTENSITY), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 {
            0 => 0.45,
            2 => 1.25,
            _ => 0.85,
        };
        let tb_alpha: u32 = match SendMessageW(dlg(h, IDC_TB_ALPHA), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 {
            0 => 0x33,
            1 => 0x66,
            2 => 0x99,
            3 => 0xCC,
            _ => 0xFF,
        };

        let (pause_fs, fx_enabled, fx_kind, fx_color, tb_style, tb_rgb, tb_max_opaque, autostart, start_min) = {
            let ui = self.ui.lock().unwrap();
            (
                ui.pause_fs,
                ui.fx_enabled,
                ui.fx_kind,
                ui.fx_color,
                ui.tb_style,
                ui.tb_color_rgb,
                ui.tb_max_opaque,
                ui.autostart,
                ui.start_min,
            )
        };

        let mut new_wall = self.draft_wallpaper.lock().unwrap().clone();
        new_wall.mouse_effect.enabled = fx_enabled;
        new_wall.mouse_effect.kind = fx_kind;
        new_wall.mouse_effect.color = 0xFF00_0000 | (fx_color & 0x00FF_FFFF);
        new_wall.mouse_effect.intensity = fx_intensity;

        let (wall_cfg, tb_cfg) = {
            let mut cfg = self.shared.lock().unwrap();
            cfg.wallpaper = new_wall;
            cfg.general.pause_when_fullscreen = pause_fs;
            cfg.general.autostart = autostart;
            cfg.general.start_minimized = start_min;
            cfg.taskbar.style = tb_style;
            cfg.taskbar.color = (tb_alpha << 24) | (tb_rgb & 0x00FF_FFFF);
            cfg.taskbar.opaque_when_maximized = tb_max_opaque;
            (cfg.wallpaper.clone(), cfg.taskbar.clone())
        };

        if let Err(e) = crate::win::set_autostart(autostart) {
            log_warn(&format!("更新开机自启失败: {e}"));
        }
        crate::app::save_config();

        if let Ok(guard) = self.wallpaper.lock() {
            if let Some(layer) = guard.as_ref() {
                layer.apply(wall_cfg, pause_fs);
            }
        }
        crate::app::sync_web_wallpaper();
        self.taskbar.apply(tb_cfg);
        log_info("设置面板配置已应用");
        self.set_status("✓ 所有更改已保存并生效");
    }

    /// 绘制整体布局：左侧柔灰导航栏 + 品牌图标、右侧柔和阴影白卡片、卡片内分割线与圆角输入框边框。
    unsafe fn on_paint(&self) {
        let h = self.hwnd();
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(h, &mut ps);
        self.paint_into(hdc);
        let _ = EndPaint(h, &ps);
    }

    /// 画自绘标题栏：左侧沿用侧栏底色、右侧沿用画布底色（两栏色块一直通到窗口顶部），
    /// 右上角是自绘的最小化/关闭按钮。调用时世界坐标已下移 title_h，这里按 0..title_h 画即可。
    unsafe fn paint_title_bar(&self, g: *mut GpGraphics, title_h: f32) {
        let sc = |v: i32| self.sc(v);
        let p = pal();
        // 整条先铺画布底色，再把左侧沿侧栏色块铺满（两栏配色一直通到窗口顶部）
        gdip_fill_rect(g, 0.0, 0.0, sc(WIN_W) as f32, title_h, cr_to_argb(p.cr_canvas));
        gdip_fill_rect(g, 0.0, 0.0, sc(SIDEBAR_W) as f32, title_h, p.argb_sidebar);
        gdip_fill_rect(g, sc(SIDEBAR_W) as f32, 0.0, 1.0, title_h, p.argb_divider);

        let hover = self.title_hover.load(Ordering::Relaxed);
        let bw = sc(46) as f32;
        let cy = title_h / 2.0;
        let close_cx = sc(WIN_W) as f32 - bw / 2.0 - sc(4) as f32;
        let min_cx = close_cx - bw;

        for (idx, cx) in [(1, min_cx), (2, close_cx)] {
            let hovered = hover == idx;
            if hovered {
                let bg = if idx == 2 {
                    p.argb_danger_bg
                } else {
                    p.argb_btn_pressed
                };
                gdip_fill_round_rect(
                    g,
                    cx - bw / 2.0 + sc(5) as f32,
                    sc(8) as f32,
                    bw - sc(10) as f32,
                    title_h - sc(16) as f32,
                    sc(6) as f32,
                    bg,
                );
            }
            let color = if hovered && idx == 2 {
                cr_to_argb(p.cr_danger_text)
            } else {
                cr_to_argb(p.cr_muted)
            };
            let mut pen: *mut GpPen = std::ptr::null_mut();
            let width = (sc(1) as f32).max(1.0) * 1.2;
            if GdipCreatePen1(color, width, UnitPixel, &mut pen)
                == windows::Win32::Graphics::GdiPlus::Status(0)
                && !pen.is_null()
            {
                let d = sc(4) as f32;
                if idx == 1 {
                    let _ = GdipDrawLine(g, pen, cx - d, cy, cx + d, cy);
                } else {
                    let _ = GdipDrawLine(g, pen, cx - d, cy - d, cx + d, cy + d);
                    let _ = GdipDrawLine(g, pen, cx + d, cy - d, cx - d, cy + d);
                }
                let _ = GdipDeletePen(pen);
            }
        }
    }

    /// 把整块面板底板/卡片/文字画到任意 HDC（WM_PAINT 与 WM_PRINTCLIENT 共用）。
    unsafe fn paint_into(&self, hdc: HDC) {
        let sc = |v: i32| self.sc(v);
        let tab = self.active_tab.load(Ordering::Relaxed).clamp(0, 4) as usize;

        let mut g: *mut GpGraphics = std::ptr::null_mut();
        if GdipCreateFromHDC(hdc, &mut g) == windows::Win32::Graphics::GdiPlus::Status(0)
            && !g.is_null()
        {
            let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);

            // 自绘标题栏（两栏色块一直延伸到窗口顶部），之后所有原有内容整体下移
            let title_h = sc(TITLE_H) as f32;
            self.paint_title_bar(g, title_h);
            // 整窗 1px 描边：窗口区域圆角没有抗锯齿，这圈描边把小卡片边缘“勾”干净
            gdip_stroke_round_rect(
                g,
                0.5,
                0.5,
                sc(WIN_W) as f32 - 1.0,
                sc(WIN_H + TITLE_H) as f32 - 1.0,
                sc(12) as f32,
                1.0,
                pal().argb_card_border,
            );
            let _ = GdipTranslateWorldTransform(g, 0.0, title_h, MatrixOrderAppend);

            // 左侧导航栏底色 + 分隔线
            gdip_fill_rect(g, 0.0, 0.0, sc(SIDEBAR_W) as f32, sc(WIN_H) as f32, pal().argb_sidebar);
            gdip_fill_rect(
                g,
                sc(SIDEBAR_W) as f32,
                0.0,
                1.0,
                sc(WIN_H) as f32,
                pal().argb_divider,
            );
            // 底部操作栏上分隔线
            gdip_fill_rect(
                g,
                sc(SIDEBAR_W + 1) as f32,
                sc(496) as f32,
                sc(WIN_W - SIDEBAR_W) as f32,
                1.0,
                pal().argb_divider,
            );

            // 顶部品牌区与内容区之间的细分割线
            gdip_fill_rect(
                g,
                0.0,
                sc(68) as f32,
                sc(SIDEBAR_W) as f32,
                1.0,
                pal().argb_divider,
            );
            gdip_fill_rect(
                g,
                sc(SIDEBAR_W + 1) as f32,
                sc(76) as f32,
                sc(WIN_W - SIDEBAR_W) as f32,
                1.0,
                pal().argb_divider,
            );
            // 页签标题左侧的强调色竖条
            gdip_fill_round_rect(
                g,
                sc(SIDEBAR_W + 12) as f32,
                sc(23) as f32,
                sc(3) as f32,
                sc(18) as f32,
                1.5,
                pal().argb_accent,
            );

            // 右侧主区域白卡片
            let cx = sc(SIDEBAR_W + 24) as f32;
            let cw = sc(586) as f32;
            let r = sc(12) as f32;
            match tab {
                0 => {
                    // 卡片1：显示器与多屏策略
                    gdip_elevated_card(g, cx, sc(84) as f32, cw, sc(112) as f32, r);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(142) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    // 卡片2：壁纸源与播放参数
                    gdip_elevated_card(g, cx, sc(208) as f32, cw, sc(272) as f32, r);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(260) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(312) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(366) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(422) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    // 路径圆角输入槽
                    gdip_input_box(
                        g,
                        sc(SIDEBAR_W + 126) as f32,
                        sc(324) as f32,
                        sc(372) as f32,
                        sc(30) as f32,
                        sc(7) as f32,
                    );
                }
                1 => {
                    gdip_elevated_card(g, cx, sc(84) as f32, cw, sc(248) as f32, r);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(144) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(204) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(266) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                }
                2 => {
                    gdip_elevated_card(g, cx, sc(84) as f32, cw, sc(224) as f32, r);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(162) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(228) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                }
                3 => {
                    gdip_elevated_card(g, cx, sc(84) as f32, cw, sc(196) as f32, r);
                    gdip_elevated_card(g, cx, sc(290) as f32, cw, sc(198) as f32, r);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(382) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    // 不透明度 + 标题/路径输入槽
                    gdip_input_box(
                        g,
                        sc(SIDEBAR_W + 264) as f32,
                        sc(340) as f32,
                        sc(56) as f32,
                        sc(26) as f32,
                        sc(7) as f32,
                    );
                    gdip_input_box(
                        g,
                        sc(SIDEBAR_W + 124) as f32,
                        sc(396) as f32,
                        sc(358) as f32,
                        sc(28) as f32,
                        sc(7) as f32,
                    );
                }
                _ => {
                    gdip_elevated_card(g, cx, sc(84) as f32, cw, sc(238) as f32, r);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(156) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                    gdip_fill_rect(g, cx + sc(18) as f32, sc(228) as f32, cw - sc(36) as f32, 1.0, pal().argb_row_sep);
                }
            }
            let _ = GdipDeleteGraphics(g);
        }

        // GDI（图标/文字）不吃 GDI+ 世界变换，这里统一加一个标题栏高度的偏移
        let ty = sc(TITLE_H);

        // 绘制品牌图标 + 标题
        let icon = load_app_icon(sc(32));
        let _ = DrawIconEx(
            hdc,
            sc(20),
            sc(22) + ty,
            icon,
            sc(32),
            sc(32),
            0,
            None,
            DI_NORMAL,
        );

        SetBkMode(hdc, TRANSPARENT);
        draw_gdi_text(
            hdc,
            "DeskFX",
            self.brand_font,
            pal().cr_text,
            RECT {
                left: sc(60),
                top: sc(18) + ty,
                right: sc(SIDEBAR_W - 10),
                bottom: sc(42) + ty,
            },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        draw_gdi_text(
            hdc,
            "桌面美学工作室",
            self.small_font,
            pal().cr_muted,
            RECT {
                left: sc(60),
                top: sc(40) + ty,
                right: sc(SIDEBAR_W - 10),
                bottom: sc(58) + ty,
            },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        // 侧边栏底部版本信息
        draw_gdi_text(
            hdc,
            "DeskFX v0.1.0",
            self.small_font,
            pal().cr_muted,
            RECT {
                left: sc(20),
                top: sc(552) + ty,
                right: sc(SIDEBAR_W - 10),
                bottom: sc(572) + ty,
            },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        // 页签标题与简介
        let (page_title, page_desc) = TAB_TITLES[tab];
        draw_gdi_text(
            hdc,
            page_title,
            self.title_font,
            pal().cr_text,
            RECT {
                left: sc(SIDEBAR_W + 26),
                top: sc(18) + ty,
                right: sc(WIN_W - 24),
                bottom: sc(46) + ty,
            },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        draw_gdi_text(
            hdc,
            page_desc,
            self.small_font,
            pal().cr_muted,
            RECT {
                left: sc(SIDEBAR_W + 26),
                top: sc(48) + ty,
                right: sc(WIN_W - 24),
                bottom: sc(68) + ty,
            },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
    }

    /// 自绘现代控件：侧边栏导航（含矢量图标）、滑动开关、分段胶囊、取色块、主/次按钮。
    unsafe fn on_draw_item(&self, dis: &DRAWITEMSTRUCT) {
        let id = dis.CtlID as i32;
        let rc = dis.rcItem;
        let hdc = dis.hDC;
        let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
        let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
        let sc = |v: i32| self.sc(v);

        let is_nav = (IDC_NAV_WALLPAPER..=IDC_NAV_GENERAL).contains(&id);
        let bg_brush = if is_nav {
            CreateSolidBrush(COLORREF(pal().cr_sidebar))
        } else if id == IDC_APPLY || id == IDC_CLOSE {
            self.canvas_brush()
        } else {
            self.card_brush()
        };
        let _ = FillRect(hdc, &rc, bg_brush);
        if is_nav {
            let _ = DeleteObject(bg_brush);
        }

        let mut g: *mut GpGraphics = std::ptr::null_mut();
        let has_g = GdipCreateFromHDC(hdc, &mut g) == windows::Win32::Graphics::GdiPlus::Status(0)
            && !g.is_null();
        if has_g {
            let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        }

        let x = rc.left as f32 + 0.5;
        let y = rc.top as f32 + 0.5;
        let w = (rc.right - rc.left) as f32 - 1.0;
        let h = (rc.bottom - rc.top) as f32 - 1.0;
        SetBkMode(hdc, TRANSPARENT);

        // 1. 侧边栏导航项
        if is_nav {
            let idx = id - IDC_NAV_WALLPAPER;
            let active = self.active_tab.load(Ordering::Relaxed) == idx;
            let radius = sc(8) as f32;
            if has_g {
                if active {
                    gdip_fill_round_rect(g, x, y, w, h, radius, pal().argb_accent_soft);
                    gdip_fill_round_rect(
                        g,
                        x + 2.0,
                        y + h * 0.24,
                        sc(3) as f32,
                        h * 0.52,
                        2.0,
                        pal().argb_accent,
                    );
                } else if pressed {
                    gdip_fill_round_rect(g, x, y, w, h, radius, pal().argb_btn_pressed);
                }
                let icon_col = if active { pal().argb_accent } else { pal().argb_nav_icon };
                draw_nav_icon(g, idx, rc.left as f32 + sc(16) as f32, rc.top as f32 + h * 0.5, sc(14) as f32, icon_col);
            }
            let txt_rc = RECT {
                left: rc.left + sc(38),
                top: rc.top,
                right: rc.right - sc(8),
                bottom: rc.bottom,
            };
            let label = NAV_LABELS.get(idx as usize).copied().unwrap_or("");
            draw_gdi_text(
                hdc,
                label,
                if active { self.font_bold } else { self.font },
                if active { pal().cr_accent } else { pal().cr_text },
                txt_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            if has_g {
                let _ = GdipDeleteGraphics(g);
            }
            return;
        }

        // 2. 滑动开关（Toggle Switch）
        if let Some(on) = self.toggle_state(id) {
            if has_g {
                let track_h = sc(22) as f32;
                let track_w = sc(40) as f32;
                let tx = rc.left as f32 + (w - track_w) * 0.5;
                let ty = rc.top as f32 + (h - track_h) * 0.5;
                let track_col = if on {
                    if pressed { pal().argb_accent_dark } else { pal().argb_accent }
                } else {
                    pal().argb_toggle_off
                };
                gdip_fill_round_rect(g, tx, ty, track_w, track_h, track_h * 0.5, track_col);
                let pad = sc(3) as f32;
                let knob = track_h - pad * 2.0;
                let kx = if on { tx + track_w - pad - knob } else { tx + pad };
                gdip_fill_circle(g, kx, ty + pad, knob, pal().argb_knob);
                let _ = GdipDeleteGraphics(g);
            }
            return;
        }

        // 3. 分段胶囊按钮（Segmented Pill）
        if let Some((label, active)) = self.segment_info(id) {
            let radius = sc(7) as f32;
            if has_g {
                if active {
                    gdip_fill_round_rect(g, x, y, w, h, radius, pal().argb_accent_soft);
                    gdip_stroke_round_rect(g, x, y, w, h, radius, 1.0, pal().argb_accent);
                } else {
                    let bg = if pressed { pal().argb_btn_pressed } else { pal().argb_seg_track };
                    gdip_fill_round_rect(g, x, y, w, h, radius, bg);
                    gdip_stroke_round_rect(g, x, y, w, h, radius, 1.0, pal().argb_card_border);
                }
                let _ = GdipDeleteGraphics(g);
            }
            draw_gdi_text(
                hdc,
                label,
                if active { self.font_bold } else { self.font },
                if active { pal().cr_accent } else { pal().cr_text },
                rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            return;
        }

        // 4. 取色预览按钮（Color Swatch）
        if let Some((rgb, is_default)) = self.swatch_color(id) {
            let radius = sc(7) as f32;
            if has_g {
                let bg = if pressed { pal().argb_btn_pressed } else { pal().argb_input_bg };
                gdip_fill_round_rect(g, x, y, w, h, radius, bg);
                gdip_stroke_round_rect(g, x, y, w, h, radius, 1.0, pal().argb_input_border);
                // 左侧彩色圆点
                let dot = sc(16) as f32;
                let dx = rc.left as f32 + sc(8) as f32;
                let dy = rc.top as f32 + (h - dot) * 0.5;
                gdip_fill_circle(g, dx, dy, dot, 0xFF00_0000 | (rgb & 0x00FF_FFFF));
                gdip_stroke_circle(g, dx, dy, dot, 1.0, pal().argb_swatch_ring);
                let _ = GdipDeleteGraphics(g);
            }
            let hex = if is_default {
                "默认".to_string()
            } else {
                format!("#{:06X}", rgb & 0x00FF_FFFF)
            };
            let txt_rc = RECT {
                left: rc.left + sc(30),
                top: rc.top,
                right: rc.right - sc(6),
                bottom: rc.bottom,
            };
            draw_gdi_text(
                hdc,
                &hex,
                self.font,
                if is_default { pal().cr_muted } else { pal().cr_text },
                txt_rc,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            return;
        }

        // 5. 普通按钮（主按钮 / 危险按钮 / 次按钮）
        let is_primary = id == IDC_APPLY || id == IDC_ADD_WIDGET || id == IDC_W_UPDATE;
        let is_danger = id == IDC_REMOVE_WIDGET;
        let radius = sc(8) as f32;
        let (fill, border, text_color) = if disabled {
            (pal().argb_btn_disabled_bg, pal().argb_btn_disabled_border, pal().cr_disabled_text)
        } else if is_primary {
            let bg = if pressed { pal().argb_accent_dark } else { pal().argb_accent };
            (bg, bg, 0x00FF_FFFF)
        } else if is_danger {
            let bg = if pressed { pal().argb_danger_pressed } else { pal().argb_danger_bg };
            (bg, pal().argb_danger_border, pal().cr_danger_text)
        } else {
            let bg = if pressed { pal().argb_btn_pressed } else { pal().argb_btn_bg };
            (bg, pal().argb_btn_border, pal().cr_text)
        };

        if has_g {
            gdip_fill_round_rect(g, x, y, w, h, radius, fill);
            gdip_stroke_round_rect(g, x, y, w, h, radius, 1.0, border);
            let _ = GdipDeleteGraphics(g);
        }

        let label = read_text(dis.hwndItem);
        draw_gdi_text(
            hdc,
            &label,
            if is_primary { self.font_bold } else { self.font },
            text_color,
            rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }

    fn toggle_state(&self, id: i32) -> Option<bool> {
        let ui = self.ui.lock().unwrap();
        match id {
            IDC_PER_MONITOR => Some(ui.per_monitor),
            IDC_PAUSE_FS => Some(ui.pause_fs),
            IDC_FX_ENABLE => Some(ui.fx_enabled),
            IDC_TB_MAX_OPAQUE => Some(ui.tb_max_opaque),
            IDC_AUTOSTART => Some(ui.autostart),
            IDC_START_MIN => Some(ui.start_min),
            _ => None,
        }
    }

    fn segment_info(&self, id: i32) -> Option<(&'static str, bool)> {
        let ui = self.ui.lock().unwrap();
        match id {
            IDC_MODE_IMG => Some(("图片", ui.wall_mode == WallpaperMode::Image)),
            IDC_MODE_VID => Some(("视频", ui.wall_mode == WallpaperMode::Video)),
            IDC_MODE_WEB => Some(("网页", ui.wall_mode == WallpaperMode::Web)),
            IDC_MODE_SOLID => Some(("纯色", ui.wall_mode == WallpaperMode::Solid)),
            IDC_SCALE_FILL => Some(("填满", ui.wall_scale == ScaleMode::Fill)),
            IDC_SCALE_FIT => Some(("适应", ui.wall_scale == ScaleMode::Fit)),
            IDC_SCALE_STRETCH => Some(("拉伸", ui.wall_scale == ScaleMode::Stretch)),
            IDC_FX_RIPPLE => Some(("水波涟漪", ui.fx_kind == MouseEffectKind::Ripple)),
            IDC_FX_GLOW => Some(("流光拖尾", ui.fx_kind == MouseEffectKind::Glow)),
            IDC_FX_SPARKLE => Some(("星尘粒子", ui.fx_kind == MouseEffectKind::Sparkle)),
            IDC_TB_NORMAL => Some(("系统默认", ui.tb_style == TaskbarStyle::Normal)),
            IDC_TB_CLEAR => Some(("全透明", ui.tb_style == TaskbarStyle::Clear)),
            IDC_TB_BLUR => Some(("磨砂", ui.tb_style == TaskbarStyle::Blur)),
            IDC_TB_ACRYLIC => Some(("亚克力", ui.tb_style == TaskbarStyle::Acrylic)),
            IDC_TB_OPAQUE => Some(("纯色", ui.tb_style == TaskbarStyle::Opaque)),
            IDC_THEME_DARK => Some(("深色", ui.ui_theme == UiTheme::Dark)),
            IDC_THEME_LIGHT => Some(("浅色", ui.ui_theme == UiTheme::Light)),
            _ => None,
        }
    }

    fn swatch_color(&self, id: i32) -> Option<(u32, bool)> {
        let ui = self.ui.lock().unwrap();
        match id {
            IDC_COLOR_BTN => Some((ui.wall_color, false)),
            IDC_FX_COLOR_BTN => Some((ui.fx_color, false)),
            IDC_TB_COLOR_BTN => Some((ui.tb_color_rgb, false)),
            IDC_W_ACCENT_BTN => Some((ui.w_accent_rgb, false)),
            IDC_W_HEADER_BTN => Some((
                if ui.w_header_rgb != 0 { ui.w_header_rgb & 0x00FF_FFFF } else { 0xF4F7FB },
                ui.w_header_rgb == 0,
            )),
            IDC_W_BORDER_BTN => Some((
                if ui.w_border_rgb != 0 { ui.w_border_rgb & 0x00FF_FFFF } else { 0xF8FAFC },
                ui.w_border_rgb == 0,
            )),
            IDC_W_BG_BTN => Some((
                if ui.w_bg_rgb != 0 { ui.w_bg_rgb & 0x00FF_FFFF } else { 0xF8FAFC },
                ui.w_bg_rgb == 0,
            )),
            _ => None,
        }
    }

    unsafe fn build_controls(&self, parent: HWND) {
        let sc = |v: i32| self.sc(v);
        let font = self.font;
        let font_bold = self.font_bold;
        let small_font = self.small_font;

        let make = |cls: &str, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32, f: HFONT| -> HWND {
            let cls_w = wide(cls);
            let txt_w = wide(text);
            let child = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(txt_w.as_ptr()),
                WINDOW_STYLE(style),
                sc(x),
                sc(y + TITLE_H),
                sc(w),
                sc(h),
                parent,
                HMENU(id as isize as *mut c_void),
                crate::win::module_instance(),
                None,
            )
            .unwrap_or(HWND(std::ptr::null_mut()));
            SendMessageW(child, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(1));
            child
        };

        let s = WS_CHILD.0 | WS_VISIBLE.0;
        let btn_s = s | BS_OWNERDRAW as u32 | WS_TABSTOP.0;

        // 左侧导航栏
        for (i, label) in NAV_LABELS.iter().enumerate() {
            let _ = make(
                "BUTTON",
                label,
                btn_s,
                14,
                76 + (i as i32) * 44,
                SIDEBAR_W - 28,
                38,
                IDC_NAV_WALLPAPER + i as i32,
                font,
            );
        }

        let mut controls = self.controls.lock().unwrap();
        let lx = SIDEBAR_W + 44; // 卡片左内边距起点

        // ==================== Tab 0: 动态壁纸 ====================
        {
            let mut add = |hwnd: HWND, in_card: bool, muted: bool| {
                controls.pages[0].push(hwnd);
                if in_card {
                    controls.card_labels.push(hwnd);
                }
                if muted {
                    controls.muted_labels.push(hwnd);
                }
            };

            // 卡片 1：显示器选择 + 独立适配开关
            add(make("STATIC", "目标显示器", s, lx, 104, 86, 22, 0, font_bold), true, false);
            add(
                make(
                    "COMBOBOX",
                    "",
                    s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                    lx + 96,
                    100,
                    316,
                    220,
                    IDC_MONITOR_SEL,
                    font,
                ),
                false,
                false,
            );
            add(make("BUTTON", "恢复默认", btn_s, lx + 424, 99, 120, 30, IDC_MONITOR_RESET, font), false, false);

            add(make("STATIC", "按显示器独立适配壁纸", s, lx, 152, 220, 20, 0, font), true, false);
            add(make("STATIC", "避免单个视频跨多屏拉伸，可为每块屏单独指定壁纸", s, lx, 172, 420, 18, 0, small_font), true, true);
            add(make("BUTTON", "", btn_s, lx + 498, 156, 46, 28, IDC_PER_MONITOR, font), false, false);

            // 卡片 2：壁纸类型 / 缩放 / 路径 / 速度与帧率 / 纯色 / 全屏暂停
            add(make("STATIC", "壁纸类型", s, lx, 224, 76, 22, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 82, 219, 62, 30, IDC_MODE_IMG, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 149, 219, 62, 30, IDC_MODE_VID, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 216, 219, 62, 30, IDC_MODE_WEB, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 283, 219, 62, 30, IDC_MODE_SOLID, font), false, false);

            add(make("STATIC", "纯色背景", s, lx + 356, 224, 64, 22, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 424, 219, 120, 30, IDC_COLOR_BTN, font), false, false);

            add(make("STATIC", "缩放方式", s, lx, 276, 76, 22, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 82, 271, 80, 30, IDC_SCALE_FILL, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 168, 271, 80, 30, IDC_SCALE_FIT, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 254, 271, 80, 30, IDC_SCALE_STRETCH, font), false, false);

            add(make("STATIC", "媒体文件", s, lx, 329, 76, 22, 0, font), true, false);
            add(
                make("EDIT", "", s | ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, lx + 90, 329, 356, 20, IDC_PATH, font),
                false,
                false,
            );
            add(make("BUTTON", "浏览...", btn_s, lx + 462, 324, 82, 30, IDC_BROWSE, font), false, false);

            add(make("STATIC", "播放速度", s, lx, 383, 76, 22, 0, font), true, false);
            add(
                make(
                    "COMBOBOX",
                    "",
                    s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                    lx + 82,
                    379,
                    174,
                    220,
                    IDC_SPEED,
                    font,
                ),
                false,
                false,
            );
            add(make("STATIC", "帧率上限", s, lx + 286, 383, 72, 22, 0, font), true, false);
            add(
                make(
                    "COMBOBOX",
                    "",
                    s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                    lx + 364,
                    379,
                    180,
                    180,
                    IDC_FPS,
                    font,
                ),
                false,
                false,
            );

            add(make("STATIC", "全屏或最大化时自动暂停视频解码", s, lx, 434, 340, 20, 0, font), true, false);
            add(make("STATIC", "检测各屏前台应用遮挡，自动省电降占用", s, lx, 454, 380, 18, 0, small_font), true, true);
            add(make("BUTTON", "", btn_s, lx + 498, 438, 46, 28, IDC_PAUSE_FS, font), false, false);
        }

        // ==================== Tab 1: 鼠标互动 ====================
        {
            let mut add = |hwnd: HWND, in_card: bool, muted: bool| {
                controls.pages[1].push(hwnd);
                if in_card {
                    controls.card_labels.push(hwnd);
                }
                if muted {
                    controls.muted_labels.push(hwnd);
                }
            };

            add(make("STATIC", "开启鼠标滑过桌面特效", s, lx, 100, 260, 20, 0, font_bold), true, false);
            add(make("STATIC", "鼠标移动时实时合成交互光效，静止后零帧率休眠", s, lx, 120, 400, 18, 0, small_font), true, true);
            add(make("BUTTON", "", btn_s, lx + 498, 102, 46, 28, IDC_FX_ENABLE, font), false, false);

            add(make("STATIC", "特效样式", s, lx, 164, 76, 22, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 92, 158, 114, 32, IDC_FX_RIPPLE, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 216, 158, 114, 32, IDC_FX_GLOW, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 340, 158, 114, 32, IDC_FX_SPARKLE, font), false, false);

            add(make("STATIC", "特效主色", s, lx, 224, 76, 22, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 92, 219, 136, 32, IDC_FX_COLOR_BTN, font), false, false);

            add(make("STATIC", "特效强度", s, lx, 286, 76, 22, 0, font), true, false);
            add(
                make(
                    "COMBOBOX",
                    "",
                    s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                    lx + 92,
                    282,
                    210,
                    160,
                    IDC_FX_INTENSITY,
                    font,
                ),
                false,
                false,
            );
        }

        // ==================== Tab 2: 任务栏美化 ====================
        {
            let mut add = |hwnd: HWND, in_card: bool, muted: bool| {
                controls.pages[2].push(hwnd);
                if in_card {
                    controls.card_labels.push(hwnd);
                }
                if muted {
                    controls.muted_labels.push(hwnd);
                }
            };

            add(make("STATIC", "任务栏风格", s, lx, 100, 120, 22, 0, font_bold), true, false);
            add(make("BUTTON", "", btn_s, lx, 124, 100, 30, IDC_TB_NORMAL, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 108, 124, 100, 30, IDC_TB_CLEAR, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 216, 124, 100, 30, IDC_TB_BLUR, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 324, 124, 100, 30, IDC_TB_ACRYLIC, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 432, 124, 112, 30, IDC_TB_OPAQUE, font), false, false);

            add(make("STATIC", "叠加色调", s, lx, 184, 76, 22, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 86, 178, 132, 32, IDC_TB_COLOR_BTN, font), false, false);
            add(make("STATIC", "不透明度", s, lx + 258, 184, 76, 22, 0, font), true, false);
            add(
                make(
                    "COMBOBOX",
                    "",
                    s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                    lx + 340,
                    180,
                    204,
                    180,
                    IDC_TB_ALPHA,
                    font,
                ),
                false,
                false,
            );

            add(make("STATIC", "窗口最大化时自动切换为不透明", s, lx, 246, 340, 20, 0, font), true, false);
            add(make("STATIC", "避免浅色全屏窗口下任务栏文字难以辨认", s, lx, 266, 380, 18, 0, small_font), true, true);
            add(make("BUTTON", "", btn_s, lx + 498, 250, 46, 28, IDC_TB_MAX_OPAQUE, font), false, false);
        }

        // ==================== Tab 3: 桌面小部件 ====================
        {
            let mut add = |hwnd: HWND, in_card: bool, muted: bool| {
                controls.pages[3].push(hwnd);
                if in_card {
                    controls.card_labels.push(hwnd);
                }
                if muted {
                    controls.muted_labels.push(hwnd);
                }
            };

            add(make("STATIC", "已添加的桌面小部件", s, lx, 96, 200, 20, 0, font_bold), true, false);
            add(
                make(
                    "LISTBOX",
                    "",
                    s | LBS_NOTIFY as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                    lx,
                    118,
                    544,
                    102,
                    IDC_WIDGET_LIST,
                    font,
                ),
                false,
                false,
            );
            add(
                make(
                    "COMBOBOX",
                    "",
                    s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
                    lx,
                    234,
                    240,
                    220,
                    IDC_WIDGET_KIND,
                    font,
                ),
                false,
                false,
            );
            add(make("BUTTON", "+ 添加到桌面", btn_s, lx + 252, 232, 118, 32, IDC_ADD_WIDGET, font), false, false);
            add(make("BUTTON", "隐藏", btn_s, lx + 376, 232, 78, 32, IDC_W_TOGGLE_HIDE, font), false, false);
            add(make("BUTTON", "移除", btn_s, lx + 460, 232, 84, 32, IDC_REMOVE_WIDGET, font), false, false);

            // 统一配色区：标题栏 / 边框 / 底色 / 强调色 + 重置
            add(make("STATIC", "标题栏", s, lx, 308, 48, 20, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 50, 304, 112, 26, IDC_W_HEADER_BTN, font), false, false);
            add(make("STATIC", "边框", s, lx + 174, 308, 34, 20, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 210, 304, 112, 26, IDC_W_BORDER_BTN, font), false, false);
            add(make("STATIC", "底色", s, lx + 334, 308, 34, 20, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 370, 304, 112, 26, IDC_W_BG_BTN, font), false, false);
            add(make("BUTTON", "重置", btn_s, lx + 492, 304, 52, 26, IDC_W_COLOR_RESET, font), false, false);

            add(make("STATIC", "强调色", s, lx, 344, 48, 20, 0, font), true, false);
            add(make("BUTTON", "", btn_s, lx + 50, 340, 102, 26, IDC_W_ACCENT_BTN, font), false, false);
            add(make("STATIC", "不透明度", s, lx + 160, 344, 58, 20, 0, font), true, false);
            add(make("EDIT", "", s | WS_TABSTOP.0, lx + 226, 343, 44, 20, IDC_W_OPACITY, font), false, false);
            add(make("STATIC", "%", s, lx + 282, 344, 16, 20, 0, small_font), true, true);
            add(make("BUTTON", "应用到同类", btn_s, lx + 306, 340, 114, 26, IDC_W_APPLY_KIND, font), false, false);
            add(make("BUTTON", "应用到全部", btn_s, lx + 430, 340, 114, 26, IDC_W_APPLY_ALL, font), false, false);

            add(make("STATIC", "标题 / 路径", s, lx, 400, 74, 20, 0, font), true, false);
            add(make("EDIT", "", s | ES_AUTOHSCROLL as u32 | WS_TABSTOP.0, lx + 86, 400, 344, 20, IDC_W_TODO, font), false, false);
            add(make("BUTTON", "更新当前", btn_s, lx + 446, 396, 98, 28, IDC_W_UPDATE, font), false, false);
            add(
                make(
                    "STATIC",
                    "配色可更新当前、同类或全部；右键小部件还能隐藏或单独调整样式",
                    s,
                    lx,
                    444,
                    544,
                    18,
                    0,
                    small_font,
                ),
                true,
                true,
            );
        }

        // ==================== Tab 4: 常规设置 ====================
        {
            let mut add = |hwnd: HWND, in_card: bool, muted: bool| {
                controls.pages[4].push(hwnd);
                if in_card {
                    controls.card_labels.push(hwnd);
                }
                if muted {
                    controls.muted_labels.push(hwnd);
                }
            };

            add(make("STATIC", "开机自动启动 DeskFX", s, lx, 102, 260, 20, 0, font_bold), true, false);
            add(make("STATIC", "登录 Windows 时自动恢复壁纸、任务栏与小部件", s, lx, 122, 420, 18, 0, small_font), true, true);
            add(make("BUTTON", "", btn_s, lx + 498, 104, 46, 28, IDC_AUTOSTART, font), false, false);

            add(make("STATIC", "启动后静默最小化到系统托盘", s, lx, 174, 280, 20, 0, font_bold), true, false);
            add(make("STATIC", "不弹出设置窗口，双击托盘图标可随时唤出", s, lx, 194, 420, 18, 0, small_font), true, true);
            add(make("BUTTON", "", btn_s, lx + 498, 176, 46, 28, IDC_START_MIN, font), false, false);

            add(make("STATIC", "界面主题", s, lx, 246, 220, 20, 0, font_bold), true, false);
            add(make("STATIC", "浅色适合白天办公，切换后立即生效并记住选择", s, lx, 266, 340, 18, 0, small_font), true, true);
            add(make("BUTTON", "", btn_s, lx + 400, 244, 72, 30, IDC_THEME_DARK, font), false, false);
            add(make("BUTTON", "", btn_s, lx + 476, 244, 68, 30, IDC_THEME_LIGHT, font), false, false);
        }

        drop(controls);

        // 底部全局操作栏
        let _ = make("STATIC", "", s, SIDEBAR_W + 26, 518, 320, 22, IDC_STATUS, small_font);
        let _ = make("BUTTON", "应用更改", btn_s, WIN_W - 246, 510, 108, 36, IDC_APPLY, font_bold);
        let _ = make("BUTTON", "隐藏到托盘", btn_s, WIN_W - 128, 510, 104, 36, IDC_CLOSE, font);

        // 填充下拉框选项
        fill_combo(dlg(parent, IDC_SPEED), &SPEED_LABELS);
        fill_combo(dlg(parent, IDC_FPS), &["15 FPS（省电）", "24 FPS（电影）", "30 FPS（均衡）", "60 FPS（高刷）"]);
        fill_combo(dlg(parent, IDC_FX_INTENSITY), &["柔和", "标准", "绚丽"]);
        fill_combo(dlg(parent, IDC_TB_ALPHA), &["20%（通透）", "40%（轻盈）", "60%（均衡）", "80%（浓厚）", "100%（不透明）"]);
        let w_labels: Vec<&str> = WidgetKind::ALL.iter().map(|k| k.label()).collect();
        fill_combo(dlg(parent, IDC_WIDGET_KIND), &w_labels);
        SendMessageW(dlg(parent, IDC_WIDGET_KIND), CB_SETCURSEL, WPARAM(0), LPARAM(0));

        // 原生下拉框 / 输入框 / 列表框跟随当前主题，避免出现异色方块
        let light = THEME_LIGHT.load(Ordering::Relaxed) == 1;
        self.apply_control_themes(light);
    }

    fn is_card_label(&self, hwnd: HWND) -> bool {
        if self.controls.lock().unwrap().card_labels.contains(&hwnd) {
            return true;
        }
        // 下拉框自身不画底板，落在卡片内时按卡片色铺底，避免出现浅色方块
        const CARD_COMBOS: [i32; 6] = [
            IDC_MONITOR_SEL,
            IDC_SPEED,
            IDC_FPS,
            IDC_FX_INTENSITY,
            IDC_TB_ALPHA,
            IDC_WIDGET_KIND,
        ];
        let parent = self.hwnd();
        CARD_COMBOS
            .iter()
            .any(|&id| unsafe { dlg(parent, id) == hwnd })
    }

    fn is_muted_label(&self, hwnd: HWND) -> bool {
        self.controls.lock().unwrap().muted_labels.contains(&hwnd)
    }
}

impl Drop for SettingsPanel {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.canvas_brush());
            let _ = DeleteObject(self.card_brush());
            let _ = DeleteObject(self.input_brush());
            let _ = DeleteObject(self.font);
            let _ = DeleteObject(self.font_bold);
            let _ = DeleteObject(self.title_font);
            let _ = DeleteObject(self.brand_font);
            let _ = DeleteObject(self.small_font);
        }
    }
}

/// 让原生子控件走深色主题（下拉框用 DarkMode_CFD，输入框/列表框用 DarkMode_Explorer）。
unsafe fn dark_control_theme(h: HWND, theme: &str) {
    if h.0.is_null() {
        return;
    }
    let name = wide(theme);
    let _ = SetWindowTheme(h, PCWSTR(name.as_ptr()), PCWSTR::null());
}

/// Win10 没有 DWM 圆角属性，用圆角窗口区域把矩形外框裁出弧度。
/// 区域交给系统后由窗口持有，不要自行 DeleteObject。
unsafe fn round_window_region(hwnd: HWND, radius: i32) {
    let mut r = RECT::default();
    if GetWindowRect(hwnd, &mut r).is_err() {
        return;
    }
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        return;
    }
    let d = (radius.max(4) * 2).min(w).min(h);
    let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
    if !region.is_invalid() {
        let _ = SetWindowRgn(hwnd, region, true);
    }
}

unsafe fn make_font(height: i32, weight: i32) -> HFONT {
    let face = wide("Microsoft YaHei UI");
    CreateFontW(
        height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | 0) as u32,
        PCWSTR(face.as_ptr()),
    )
}

unsafe fn dlg(parent: HWND, id: i32) -> HWND {
    GetDlgItem(parent, id).unwrap_or(HWND(std::ptr::null_mut()))
}

unsafe fn fill_combo(cb: HWND, items: &[&str]) {
    SendMessageW(cb, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
    for item in items {
        let w = wide(item);
        SendMessageW(cb, CB_ADDSTRING, WPARAM(0), LPARAM(w.as_ptr() as isize));
    }
}

unsafe fn set_text(parent: HWND, id: i32, text: &str) {
    let w = wide(text);
    let _ = SetDlgItemTextW(parent, id, PCWSTR(w.as_ptr()));
}

unsafe fn read_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 1024];
    let n = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

unsafe fn open_file_dialog(owner: HWND) -> Option<String> {
    let mut file_buf = [0u16; 1024];
    let filter: Vec<u16> =
        "壁纸与交互网页 (*.html;*.htm;*.mp4;*.mkv;*.webm;*.mov;*.jpg;*.png;*.bmp;*.webp)\0*.html;*.htm;*.mp4;*.mkv;*.webm;*.mov;*.jpg;*.jpeg;*.png;*.bmp;*.webp\0HTML 交互桌面 (*.html;*.htm)\0*.html;*.htm\0所有文件 (*.*)\0*.*\0\0"
            .encode_utf16()
            .collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST,
        ..Default::default()
    };
    if GetOpenFileNameW(&mut ofn).as_bool() {
        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        let path = String::from_utf16_lossy(&file_buf[..end]);
        if !path.is_empty() {
            return Some(path);
        }
    }
    None
}

// ---------------------------------------------------------------- GDI / GDI+ 绘制辅助

unsafe fn draw_gdi_text(
    hdc: HDC,
    text: &str,
    font: HFONT,
    color: u32,
    mut rect: RECT,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    SetTextColor(hdc, COLORREF(color));
    let mut w: Vec<u16> = text.encode_utf16().collect();
    let _ = DrawTextW(hdc, &mut w, &mut rect, flags);
    SelectObject(hdc, old);
}

unsafe fn gdip_round_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
    let mut path: *mut GpPath = std::ptr::null_mut();
    if GdipCreatePath(FillModeWinding, &mut path) != windows::Win32::Graphics::GdiPlus::Status(0)
        || path.is_null()
    {
        return std::ptr::null_mut();
    }
    let d = (r * 2.0).min(w).min(h).max(1.0);
    let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    let _ = GdipClosePathFigure(path);
    path
}

unsafe fn gdip_fill_rect(g: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, argb: u32) {
    let mut brush: *mut GpSolidFill = std::ptr::null_mut();
    if GdipCreateSolidFill(argb, &mut brush) == windows::Win32::Graphics::GdiPlus::Status(0)
        && !brush.is_null()
    {
        let _ = windows::Win32::Graphics::GdiPlus::GdipFillRectangle(
            g,
            brush as *mut GpBrush,
            x,
            y,
            w,
            h,
        );
        let _ = GdipDeleteBrush(brush as *mut GpBrush);
    }
}

unsafe fn gdip_fill_round_rect(
    g: *mut GpGraphics,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    argb: u32,
) {
    let path = gdip_round_path(x, y, w, h, r);
    if path.is_null() {
        return;
    }
    let mut brush: *mut GpSolidFill = std::ptr::null_mut();
    if GdipCreateSolidFill(argb, &mut brush) == windows::Win32::Graphics::GdiPlus::Status(0)
        && !brush.is_null()
    {
        let _ = GdipFillPath(g, brush as *mut GpBrush, path);
        let _ = GdipDeleteBrush(brush as *mut GpBrush);
    }
    let _ = GdipDeletePath(path);
}

unsafe fn gdip_stroke_round_rect(
    g: *mut GpGraphics,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    width: f32,
    argb: u32,
) {
    let path = gdip_round_path(x, y, w, h, r);
    if path.is_null() {
        return;
    }
    let mut pen: *mut GpPen = std::ptr::null_mut();
    if GdipCreatePen1(argb, width, UnitPixel, &mut pen)
        == windows::Win32::Graphics::GdiPlus::Status(0)
        && !pen.is_null()
    {
        let _ = GdipDrawPath(g, pen, path);
        let _ = GdipDeletePen(pen);
    }
    let _ = GdipDeletePath(path);
}

unsafe fn gdip_fill_circle(g: *mut GpGraphics, x: f32, y: f32, d: f32, argb: u32) {
    let mut brush: *mut GpSolidFill = std::ptr::null_mut();
    if GdipCreateSolidFill(argb, &mut brush) == windows::Win32::Graphics::GdiPlus::Status(0)
        && !brush.is_null()
    {
        let _ = GdipFillEllipse(g, brush as *mut GpBrush, x, y, d, d);
        let _ = GdipDeleteBrush(brush as *mut GpBrush);
    }
}

unsafe fn gdip_stroke_circle(g: *mut GpGraphics, x: f32, y: f32, d: f32, width: f32, argb: u32) {
    let mut pen: *mut GpPen = std::ptr::null_mut();
    if GdipCreatePen1(argb, width, UnitPixel, &mut pen)
        == windows::Win32::Graphics::GdiPlus::Status(0)
        && !pen.is_null()
    {
        let _ = GdipDrawEllipse(g, pen, x, y, d, d);
        let _ = GdipDeletePen(pen);
    }
}

unsafe fn gdip_elevated_card(g: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, r: f32) {
    // 轻量底部投影 + 深色卡片 + 细描边 + 顶部一道极淡内高光（让卡片有厚度）
    gdip_fill_round_rect(g, x, y + 2.0, w, h, r, pal().argb_card_shadow);
    gdip_fill_round_rect(g, x, y, w, h, r, pal().argb_card_bg);
    gdip_fill_round_rect(g, x + r * 0.6, y + 1.0, w - r * 1.2, 1.0, 0.5, pal().argb_card_hilite);
    gdip_stroke_round_rect(g, x, y, w, h, r, 1.0, pal().argb_card_border);
}

unsafe fn gdip_input_box(g: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, r: f32) {
    gdip_fill_round_rect(g, x, y, w, h, r, pal().argb_input_bg);
    gdip_stroke_round_rect(g, x, y, w, h, r, 1.0, pal().argb_input_border);
}

/// COLORREF（0x00BBGGRR）转 GDI+ 的 ARGB（0xAARRGGBB）。
fn cr_to_argb(cr: u32) -> u32 {
    let r = cr & 0xFF;
    let g = (cr >> 8) & 0xFF;
    let b = (cr >> 16) & 0xFF;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

/// 绘制侧边栏极简线性图标（14px 基准）。
unsafe fn draw_nav_icon(g: *mut GpGraphics, idx: i32, cx: f32, cy: f32, size: f32, argb: u32) {
    let mut pen: *mut GpPen = std::ptr::null_mut();
    if GdipCreatePen1(argb, 1.5, UnitPixel, &mut pen)
        != windows::Win32::Graphics::GdiPlus::Status(0)
        || pen.is_null()
    {
        return;
    }
    let half = size * 0.5;
    let x = cx - half;
    let y = cy - half;
    match idx {
        // 0: 动态壁纸（显示器框 + 底座）
        0 => {
            gdip_stroke_round_rect(g, x, y + 1.0, size, size * 0.72, 2.5, 1.5, argb);
            let _ = GdipDrawLine(g, pen, cx - size * 0.25, y + size * 0.94, cx + size * 0.25, y + size * 0.94);
        }
        // 1: 鼠标互动（四芒星/涟漪）
        1 => {
            let _ = GdipDrawLine(g, pen, cx, y + 1.0, cx, y + size - 1.0);
            let _ = GdipDrawLine(g, pen, x + 1.0, cy, x + size - 1.0, cy);
            let _ = GdipDrawEllipse(g, pen, cx - size * 0.25, cy - size * 0.25, size * 0.5, size * 0.5);
        }
        // 2: 任务栏美化（底部长条 + 窗口框）
        2 => {
            gdip_stroke_round_rect(g, x, y + 1.5, size, size * 0.8, 2.5, 1.5, argb);
            let _ = GdipDrawLine(g, pen, x + 1.0, y + size * 0.68, x + size - 1.0, y + size * 0.68);
        }
        // 3: 桌面小部件（四格宫格）
        3 => {
            let g_sz = size * 0.42;
            let gap = size * 0.16;
            gdip_stroke_round_rect(g, x, y, g_sz, g_sz, 2.0, 1.4, argb);
            gdip_stroke_round_rect(g, x + g_sz + gap, y, g_sz, g_sz, 2.0, 1.4, argb);
            gdip_stroke_round_rect(g, x, y + g_sz + gap, g_sz, g_sz, 2.0, 1.4, argb);
            gdip_stroke_round_rect(g, x + g_sz + gap, y + g_sz + gap, g_sz, g_sz, 2.0, 1.4, argb);
        }
        // 4: 常规设置（圆环 + 中心点）
        _ => {
            let _ = GdipDrawEllipse(g, pen, x + 1.5, y + 1.5, size - 3.0, size - 3.0);
            let _ = GdipDrawEllipse(g, pen, cx - 2.2, cy - 2.2, 4.4, 4.4);
        }
    }
    let _ = GdipDeletePen(pen);
}

unsafe fn panel_of(hwnd: HWND) -> Option<&'static SettingsPanel> {
    let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *const SettingsPanel;
    if ptr.is_null() {
        None
    } else {
        Some(&*ptr)
    }
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // 客户区覆盖整个窗口：标题栏由面板自绘，窗口不再有系统标题栏
        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        // 顶部自绘标题栏：按钮区接收客户区消息，其它区域交给系统拖动窗口
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            if let Some(p) = panel_of(hwnd) {
                let ty = p.sc(TITLE_H);
                if pt.y < ty {
                    if p.title_button_at(pt.x, pt.y) != 0 {
                        return LRESULT(HTCLIENT as isize);
                    }
                    return LRESULT(HTCAPTION as isize);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            if let Some(p) = panel_of(hwnd) {
                // 客户区消息里的 lparam 已经是客户区坐标，不能再 ScreenToClient
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                match p.title_button_at(pt.x, pt.y) {
                    1 => {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                        return LRESULT(0);
                    }
                    2 => {
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if let Some(p) = panel_of(hwnd) {
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let hit = p.title_button_at(pt.x, pt.y);
                if p.set_title_hover(hit) {
                    let rc = RECT {
                        left: 0,
                        top: 0,
                        right: p.sc(WIN_W),
                        bottom: p.sc(TITLE_H),
                    };
                    let _ = InvalidateRect(hwnd, Some(&rc as *const RECT), false);
                }
                // 只跟踪一次离开事件，鼠标离开标题栏时清掉按钮高亮
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSELEAVE => {
            if let Some(p) = panel_of(hwnd) {
                if p.set_title_hover(0) {
                    let rc = RECT {
                        left: 0,
                        top: 0,
                        right: p.sc(WIN_W),
                        bottom: p.sc(TITLE_H),
                    };
                    let _ = InvalidateRect(hwnd, Some(&rc as *const RECT), false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            if let Some(p) = panel_of(hwnd) {
                p.on_paint();
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_PRINTCLIENT => {
            if let Some(p) = panel_of(hwnd) {
                p.paint_into(HDC(wparam.0 as *mut c_void));
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DRAWITEM => {
            if let Some(p) = panel_of(hwnd) {
                let dis = &*(lparam.0 as *const DRAWITEMSTRUCT);
                p.on_draw_item(dis);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORSTATIC => {
            if let Some(p) = panel_of(hwnd) {
                let hdc = HDC(wparam.0 as *mut c_void);
                let ctrl = HWND(lparam.0 as *mut c_void);
                let in_card = p.is_card_label(ctrl);
                let muted = p.is_muted_label(ctrl);
                let is_status = ctrl == dlg(hwnd, IDC_STATUS);
                SetTextColor(
                    hdc,
                    COLORREF(if is_status {
                        pal().cr_accent
                    } else if muted {
                        pal().cr_muted
                    } else {
                        pal().cr_text
                    }),
                );
                SetBkColor(hdc, COLORREF(if in_card { pal().cr_card } else { pal().cr_canvas }));
                return LRESULT(if in_card {
                    p.card_brush().0 as isize
                } else {
                    p.canvas_brush().0 as isize
                });
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT => {
            if let Some(p) = panel_of(hwnd) {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(pal().cr_text));
                SetBkColor(hdc, COLORREF(pal().cr_input));
                return LRESULT(p.input_brush().0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORLISTBOX => {
            if let Some(p) = panel_of(hwnd) {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(pal().cr_text));
                SetBkColor(hdc, COLORREF(pal().cr_input));
                return LRESULT(p.input_brush().0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if let Some(p) = panel_of(hwnd) {
                p.on_command(id, notify);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(p) = panel_of(hwnd) {
                p.hide();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWL_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
