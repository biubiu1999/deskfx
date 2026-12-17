//! 设置面板（深色现代风格 Win32 界面）。
//!
//! 分区管理：动态壁纸、任务栏美化、桌面小部件、常规设置（含真正的注册表开机自启）。
//! 关闭窗口时仅隐藏到托盘，双击托盘图标可随时再次打开。

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, SetBkColor, SetTextColor, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, HBRUSH, HDC, HFONT, OUT_DEFAULT_PRECIS,
};
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OPENFILENAMEW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetDlgItem, GetWindowLongPtrW, GetWindowTextW, MessageBoxW,
    RegisterClassW, SendMessageW, SetDlgItemTextW, SetForegroundWindow, SetWindowLongPtrW,
    ShowWindow, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CB_ADDSTRING, CB_GETCURSEL,
    CB_SETCURSEL, CBS_DROPDOWNLIST, CS_HREDRAW, CS_VREDRAW, GWL_USERDATA, HMENU, LB_ADDSTRING,
    LB_GETCURSEL, LB_RESETCONTENT, LBN_SELCHANGE, LBS_NOTIFY, MB_OK, SW_HIDE, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC, WM_DESTROY, WM_SETFONT, WNDCLASSW, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CONTROLPARENT, WS_MINIMIZEBOX, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};

use crate::config::{Config, ScaleMode, TaskbarStyle, WallpaperMode, WidgetConfig, WidgetKind};
use crate::logger::{log_info, log_warn};
use crate::taskbar::TaskbarManager;
use crate::wallpaper::WallpaperLayer;
use crate::win::wide;

const PANEL_CLASS: &str = "DeskFXSettingsPanel";

// 控件 ID
const IDC_MODE: i32 = 101;
const IDC_SCALE: i32 = 102;
const IDC_PATH: i32 = 103;
const IDC_BROWSE: i32 = 104;
const IDC_FPS: i32 = 105;
const IDC_COLOR: i32 = 106;
const IDC_PAUSE_FS: i32 = 107;

const IDC_TB_STYLE: i32 = 201;
const IDC_TB_COLOR: i32 = 202;
const IDC_TB_MAX_OPAQUE: i32 = 203;

const IDC_WIDGET_LIST: i32 = 301;
const IDC_WIDGET_KIND: i32 = 302;
const IDC_ADD_WIDGET: i32 = 303;
const IDC_REMOVE_WIDGET: i32 = 304;
const IDC_W_OPACITY: i32 = 305;
const IDC_W_ACCENT: i32 = 306;
const IDC_W_TODO: i32 = 307;
const IDC_W_UPDATE: i32 = 308;

const IDC_AUTOSTART: i32 = 401;
const IDC_START_MIN: i32 = 402;
const IDC_APPLY: i32 = 403;
const IDC_CLOSE: i32 = 404;

// 深色配色
const BG_WINDOW: u32 = 0x0026_201D; // COLORREF = 0x00BBGGRR (#1D2026)
const BG_INPUT: u32 = 0x0034_2C27; // #272C34
const FG_TEXT: u32 = 0x00F2_ECF0; // #F0ECF2

pub struct SettingsPanel {
    hwnd: AtomicUsize,
    shared: Arc<Mutex<Config>>,
    wallpaper: Arc<Mutex<Option<Arc<WallpaperLayer>>>>,
    taskbar: Arc<TaskbarManager>,
    bg_brush: HBRUSH,
    input_brush: HBRUSH,
    font: HFONT,
    title_font: HFONT,
}

unsafe impl Send for SettingsPanel {}
unsafe impl Sync for SettingsPanel {}

impl SettingsPanel {
    pub fn new(
        shared: Arc<Mutex<Config>>,
        wallpaper: Arc<Mutex<Option<Arc<WallpaperLayer>>>>,
        taskbar: Arc<TaskbarManager>,
    ) -> Result<Box<Self>, String> {
        unsafe {
            let bg_brush = CreateSolidBrush(COLORREF(BG_WINDOW));
            let input_brush = CreateSolidBrush(COLORREF(BG_INPUT));

            let cls_name = wide(PANEL_CLASS);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(panel_wnd_proc),
                hInstance: crate::win::module_instance(),
                hbrBackground: bg_brush,
                lpszClassName: PCWSTR(cls_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let title = wide("DeskFX 设置");
            let style = WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_CONTROLPARENT.0),
                PCWSTR(cls_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(style),
                180,
                100,
                540,
                710,
                HWND(std::ptr::null_mut()),
                None,
                crate::win::module_instance(),
                None,
            )
            .map_err(|e| format!("创建设置面板失败: {e:?}"))?;

            // 启用 Windows 10/11 深色标题栏
            let dark: u32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );

            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let scale = |v: i32| (v * dpi + 48) / 96;
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                hwnd,
                HWND(std::ptr::null_mut()),
                0,
                0,
                scale(540),
                scale(710),
                windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );

            let font = make_ui_font(scale(14), 400);
            let title_font = make_ui_font(scale(15), 700);

            let boxed = Box::new(Self {
                hwnd: AtomicUsize::new(hwnd.0 as usize),
                shared,
                wallpaper,
                taskbar,
                bg_brush,
                input_brush,
                font,
                title_font,
            });
            SetWindowLongPtrW(
                hwnd,
                GWL_USERDATA,
                &*boxed as *const SettingsPanel as isize,
            );
            build_ui(hwnd, dpi, font, title_font);
            Ok(boxed)
        }
    }

    pub fn show(&self) {
        unsafe {
            self.load_from_config();
            let _ = ShowWindow(self.hwnd(), SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd());
        }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd.load(Ordering::Relaxed) as *mut c_void)
    }

    fn load_from_config(&self) {
        let Ok(cfg) = self.shared.lock() else {
            return;
        };
        unsafe {
            let h = self.hwnd();

            let mode_idx = match cfg.wallpaper.mode {
                WallpaperMode::Image => 0,
                WallpaperMode::Video => 1,
                WallpaperMode::Solid => 2,
            };
            SendMessageW(dlg(h, IDC_MODE), CB_SETCURSEL, WPARAM(mode_idx), LPARAM(0));

            let scale_idx = match cfg.wallpaper.scale {
                ScaleMode::Fill => 0,
                ScaleMode::Fit => 1,
                ScaleMode::Stretch => 2,
            };
            SendMessageW(dlg(h, IDC_SCALE), CB_SETCURSEL, WPARAM(scale_idx), LPARAM(0));

            set_text(h, IDC_PATH, &cfg.wallpaper.path);

            let fps_idx = match cfg.wallpaper.fps {
                15 => 0,
                24 => 1,
                30 => 2,
                60 => 3,
                _ => 2,
            };
            SendMessageW(dlg(h, IDC_FPS), CB_SETCURSEL, WPARAM(fps_idx), LPARAM(0));

            let color = format!("{:06X}", cfg.wallpaper.color & 0x00FF_FFFF);
            set_text(h, IDC_COLOR, &color);
            set_check(h, IDC_PAUSE_FS, cfg.general.pause_when_fullscreen);

            let tb_idx = TaskbarStyle::ALL
                .iter()
                .position(|&s| s == cfg.taskbar.style)
                .unwrap_or(1);
            SendMessageW(dlg(h, IDC_TB_STYLE), CB_SETCURSEL, WPARAM(tb_idx), LPARAM(0));
            set_text(h, IDC_TB_COLOR, &format!("{:08X}", cfg.taskbar.color));
            set_check(h, IDC_TB_MAX_OPAQUE, cfg.taskbar.opaque_when_maximized);

            set_check(h, IDC_AUTOSTART, cfg.general.autostart);
            set_check(h, IDC_START_MIN, cfg.general.start_minimized);

            let list = dlg(h, IDC_WIDGET_LIST);
            let prev_sel = SendMessageW(list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
            SendMessageW(list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            for w in &cfg.widgets {
                let name = match w.kind {
                    WidgetKind::Note if !w.title.trim().is_empty() => {
                        format!("{}「{}」", w.kind.label(), w.title.trim())
                    }
                    WidgetKind::Folder => {
                        let t = if w.title.trim().is_empty() {
                            "未命名"
                        } else {
                            w.title.trim()
                        };
                        format!("{}「{}」({}项)", w.kind.label(), t, w.items.len())
                    }
                    _ => w.kind.label().to_string(),
                };
                let label = format!(
                    "{}  ({}, {})  不透明度 {:.0}%",
                    name,
                    w.x,
                    w.y,
                    w.opacity * 100.0
                );
                let buf = wide(&label);
                SendMessageW(list, LB_ADDSTRING, WPARAM(0), LPARAM(buf.as_ptr() as isize));
            }
            if !cfg.widgets.is_empty() {
                let sel = if prev_sel >= 0 && (prev_sel as usize) < cfg.widgets.len() {
                    prev_sel as usize
                } else {
                    0
                };
                SendMessageW(
                    list,
                    windows::Win32::UI::WindowsAndMessaging::LB_SETCURSEL,
                    WPARAM(sel),
                    LPARAM(0),
                );
                self.fill_widget_detail(&cfg.widgets[sel]);
            } else {
                set_text(h, IDC_W_OPACITY, "0.78");
                set_text(h, IDC_W_ACCENT, "5B9BFF");
                set_text(h, IDC_W_TODO, "");
            }
        }
    }

    fn fill_widget_detail(&self, w: &WidgetConfig) {
        unsafe {
            let h = self.hwnd();
            set_text(h, IDC_W_OPACITY, &format!("{:.2}", w.opacity));
            set_text(h, IDC_W_ACCENT, &format!("{:06X}", w.accent & 0x00FF_FFFF));
            match w.kind {
                WidgetKind::Note | WidgetKind::Folder => set_text(h, IDC_W_TODO, &w.title),
                WidgetKind::Todo => set_text(h, IDC_W_TODO, &w.items.join(" ; ")),
                _ => set_text(h, IDC_W_TODO, ""),
            }
        }
    }

    fn apply(&self) {
        let Ok(mut cfg) = self.shared.lock() else {
            return;
        };
        unsafe {
            let h = self.hwnd();

            cfg.wallpaper.mode = match SendMessageW(dlg(h, IDC_MODE), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 {
                0 => WallpaperMode::Image,
                1 => WallpaperMode::Video,
                _ => WallpaperMode::Solid,
            };
            cfg.wallpaper.scale = match SendMessageW(dlg(h, IDC_SCALE), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 {
                0 => ScaleMode::Fill,
                1 => ScaleMode::Fit,
                _ => ScaleMode::Stretch,
            };
            cfg.wallpaper.path = read_text(dlg(h, IDC_PATH));
            cfg.wallpaper.fps = match SendMessageW(dlg(h, IDC_FPS), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 {
                0 => 15,
                1 => 24,
                2 => 30,
                3 => 60,
                _ => 30,
            };
            if let Ok(v) = u32::from_str_radix(read_text(dlg(h, IDC_COLOR)).trim(), 16) {
                cfg.wallpaper.color = 0xFF00_0000 | (v & 0x00FF_FFFF);
            }

            let tb_sel = SendMessageW(dlg(h, IDC_TB_STYLE), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
            cfg.taskbar.style = TaskbarStyle::ALL
                .get(tb_sel as usize)
                .copied()
                .unwrap_or(TaskbarStyle::Clear);
            if let Ok(v) = u32::from_str_radix(read_text(dlg(h, IDC_TB_COLOR)).trim(), 16) {
                cfg.taskbar.color = v;
            }
            cfg.taskbar.opaque_when_maximized = is_checked(h, IDC_TB_MAX_OPAQUE);

            cfg.general.pause_when_fullscreen = is_checked(h, IDC_PAUSE_FS);
            cfg.general.autostart = is_checked(h, IDC_AUTOSTART);
            cfg.general.start_minimized = is_checked(h, IDC_START_MIN);
        }

        if let Err(e) = crate::win::set_autostart(cfg.general.autostart) {
            log_warn(&e);
        }

        let wall_cfg = cfg.wallpaper.clone();
        let pause_fs = cfg.general.pause_when_fullscreen;
        let tb_cfg = cfg.taskbar.clone();
        drop(cfg);

        if let Ok(layer) = self.wallpaper.lock() {
            if let Some(l) = layer.as_ref() {
                l.apply(wall_cfg, pause_fs);
            }
        }
        self.taskbar.apply(tb_cfg);

        crate::app::save_config();
        crate::app::notify_config_changed();
        log_info("配置已应用并保存");
    }

    fn on_command(&self, id: i32, notify: u16) {
        unsafe {
            let h = self.hwnd();
            match id {
                IDC_WIDGET_LIST if notify == LBN_SELCHANGE as u16 => {
                    let sel = SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    if sel >= 0 {
                        if let Ok(cfg) = self.shared.lock() {
                            if let Some(w) = cfg.widgets.get(sel as usize) {
                                self.fill_widget_detail(w);
                            }
                        }
                    }
                }
                IDC_BROWSE => {
                    let current = read_text(dlg(h, IDC_PATH));
                    let mut buf: Vec<u16> = vec![0u16; 1024];
                    if !current.is_empty() {
                        let src: Vec<u16> = current.encode_utf16().collect();
                        let n = src.len().min(1023);
                        buf[..n].copy_from_slice(&src[..n]);
                    }
                    let filter = wide("媒体文件\0*.mp4;*.mkv;*.avi;*.mov;*.webm;*.m4v;*.png;*.jpg;*.jpeg;*.bmp;*.webp\0所有文件\0*.*\0\0");
                    let mut ofn = OPENFILENAMEW {
                        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
                        hwndOwner: h,
                        lpstrFilter: PCWSTR(filter.as_ptr()),
                        lpstrFile: windows::core::PWSTR(buf.as_mut_ptr()),
                        nMaxFile: 1024,
                        Flags: OFN_FILEMUSTEXIST,
                        ..Default::default()
                    };
                    if GetOpenFileNameW(&mut ofn).as_bool() {
                        let text = crate::win::from_wide(&buf);
                        set_text(h, IDC_PATH, &text);
                        // 根据文件扩展名自动切换壁纸模式
                        let lower = text.to_ascii_lowercase();
                        let is_img = [".png", ".jpg", ".jpeg", ".bmp", ".webp"]
                            .iter()
                            .any(|ext| lower.ends_with(ext));
                        let mode_idx = if is_img { 0 } else { 1 };
                        SendMessageW(dlg(h, IDC_MODE), CB_SETCURSEL, WPARAM(mode_idx), LPARAM(0));
                    }
                }
                IDC_ADD_WIDGET => {
                    let sel = SendMessageW(dlg(h, IDC_WIDGET_KIND), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    let kind = WidgetKind::ALL
                        .get(sel as usize)
                        .copied()
                        .unwrap_or(WidgetKind::Clock);
                    if let Ok(mut cfg) = self.shared.lock() {
                        let offset = cfg.widgets.len() as i32 * 30;
                        cfg.widgets
                            .push(WidgetConfig::new(kind, 100 + offset, 100 + offset));
                    }
                    self.load_from_config();
                    crate::app::save_config();
                    crate::app::notify_config_changed();
                }
                IDC_REMOVE_WIDGET => {
                    let sel = SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    if sel >= 0 {
                        if let Ok(mut cfg) = self.shared.lock() {
                            let idx = sel as usize;
                            if idx < cfg.widgets.len() {
                                cfg.widgets.remove(idx);
                            }
                        }
                        self.load_from_config();
                        crate::app::save_config();
                        crate::app::notify_config_changed();
                    }
                }
                IDC_W_UPDATE => {
                    let sel = SendMessageW(dlg(h, IDC_WIDGET_LIST), LB_GETCURSEL, WPARAM(0), LPARAM(0)).0;
                    if sel >= 0 {
                        let opacity_txt = read_text(dlg(h, IDC_W_OPACITY));
                        let accent_txt = read_text(dlg(h, IDC_W_ACCENT));
                        let todo_txt = read_text(dlg(h, IDC_W_TODO));
                        if let Ok(mut cfg) = self.shared.lock() {
                            if let Some(w) = cfg.widgets.get_mut(sel as usize) {
                                if let Ok(op) = opacity_txt.trim().parse::<f32>() {
                                    w.opacity = op.clamp(0.05, 1.0);
                                }
                                if let Ok(v) = u32::from_str_radix(accent_txt.trim(), 16) {
                                    w.accent = 0xFF00_0000 | (v & 0x00FF_FFFF);
                                }
                                match w.kind {
                                    WidgetKind::Note | WidgetKind::Folder => {
                                        let trimmed = todo_txt.trim();
                                        if !trimmed.is_empty() {
                                            w.title = trimmed.to_string();
                                        }
                                    }
                                    WidgetKind::Todo => {
                                        let items: Vec<String> = todo_txt
                                            .split([';', '；'])
                                            .map(|s| s.trim().to_string())
                                            .filter(|s| !s.is_empty())
                                            .collect();
                                        let mut done = vec![false; items.len()];
                                        for (i, d) in done.iter_mut().enumerate() {
                                            if let Some(old) = w.done.get(i) {
                                                *d = *old;
                                            }
                                        }
                                        w.items = items;
                                        w.done = done;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        self.load_from_config();
                        crate::app::save_config();
                        crate::app::notify_config_changed();
                    }
                }
                IDC_APPLY => {
                    self.apply();
                    let msg = wide("配置已应用并保存");
                    let title = wide("DeskFX");
                    MessageBoxW(h, PCWSTR(msg.as_ptr()), PCWSTR(title.as_ptr()), MB_OK);
                }
                IDC_CLOSE => {
                    let _ = ShowWindow(h, SW_HIDE);
                }
                _ => {}
            }
        }
    }
}

impl Drop for SettingsPanel {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bg_brush);
            let _ = DeleteObject(self.input_brush);
            let _ = DeleteObject(self.font);
            let _ = DeleteObject(self.title_font);
        }
    }
}

unsafe fn make_ui_font(height: i32, weight: i32) -> HFONT {
    let face = wide("Microsoft YaHei UI");
    CreateFontW(
        -height,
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
        DEFAULT_PITCH.0 as u32,
        PCWSTR(face.as_ptr()),
    )
}

unsafe fn dlg(parent: HWND, id: i32) -> HWND {
    GetDlgItem(parent, id).unwrap_or_default()
}

unsafe fn set_text(parent: HWND, id: i32, text: &str) {
    let w = wide(text);
    let _ = SetDlgItemTextW(parent, id, PCWSTR(w.as_ptr()));
}

unsafe fn set_check(parent: HWND, id: i32, checked: bool) {
    SendMessageW(
        dlg(parent, id),
        BM_SETCHECK,
        WPARAM(if checked { 1 } else { 0 }),
        LPARAM(0),
    );
}

unsafe fn is_checked(parent: HWND, id: i32) -> bool {
    SendMessageW(dlg(parent, id), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0
}

unsafe fn read_text(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    let mut buf = vec![0u16; 1024];
    let n = GetWindowTextW(hwnd, &mut buf);
    if n <= 0 {
        String::new()
    } else {
        crate::win::from_wide(&buf[..n as usize])
    }
}

unsafe fn build_ui(parent: HWND, dpi: i32, font: HFONT, title_font: HFONT) {
    let sc = |v: i32| (v * dpi + 48) / 96;
    let s = WS_CHILD.0 | WS_VISIBLE.0;

    let make = |class: &str, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: i32, f: HFONT| {
        let cls = wide(class);
        let txt = wide(text);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(txt.as_ptr()),
            WINDOW_STYLE(style),
            sc(x),
            sc(y),
            sc(w),
            sc(h),
            parent,
            HMENU(id as *mut c_void),
            crate::win::module_instance(),
            None,
        )
        .unwrap_or_default();
        if !hwnd.is_invalid() {
            SendMessageW(hwnd, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(1));
        }
        hwnd
    };

    // ---- 1. 动态壁纸 ----
    make("STATIC", "动态壁纸", s, 18, 14, 200, 22, 0, title_font);
    make("STATIC", "模式", s, 18, 46, 52, 20, 0, font);
    make("COMBOBOX", "", s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0, 74, 42, 130, 160, IDC_MODE, font);
    make("STATIC", "缩放", s, 228, 46, 52, 20, 0, font);
    make("COMBOBOX", "", s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0, 282, 42, 130, 160, IDC_SCALE, font);

    make("STATIC", "文件", s, 18, 78, 52, 20, 0, font);
    make("EDIT", "", s | WS_BORDER.0 | WS_TABSTOP.0, 74, 74, 342, 26, IDC_PATH, font);
    make("BUTTON", "浏览...", s | WS_TABSTOP.0, 424, 74, 80, 26, IDC_BROWSE, font);

    make("STATIC", "帧率", s, 18, 110, 52, 20, 0, font);
    make("COMBOBOX", "", s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0, 74, 106, 100, 160, IDC_FPS, font);
    make("STATIC", "纯色 RGB", s, 198, 110, 76, 20, 0, font);
    make("EDIT", "", s | WS_BORDER.0 | WS_TABSTOP.0, 282, 106, 100, 26, IDC_COLOR, font);

    make(
        "BUTTON",
        "全屏或最大化应用时自动暂停视频（省电）",
        s | BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
        18,
        142,
        420,
        24,
        IDC_PAUSE_FS,
        font,
    );

    // ---- 2. 任务栏美化 ----
    make("STATIC", "任务栏美化", s, 18, 182, 200, 22, 0, title_font);
    make("STATIC", "风格", s, 18, 214, 52, 20, 0, font);
    make("COMBOBOX", "", s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0, 74, 210, 130, 180, IDC_TB_STYLE, font);
    make("STATIC", "色调 ARGB", s, 220, 214, 78, 20, 0, font);
    make("EDIT", "", s | WS_BORDER.0 | WS_TABSTOP.0, 304, 210, 110, 26, IDC_TB_COLOR, font);

    make(
        "BUTTON",
        "存在最大化窗口时自动切换为不透明",
        s | BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
        18,
        246,
        380,
        24,
        IDC_TB_MAX_OPAQUE,
        font,
    );

    // ---- 3. 桌面小部件 ----
    make("STATIC", "桌面小部件", s, 18, 286, 200, 22, 0, title_font);
    make(
        "LISTBOX",
        "",
        s | LBS_NOTIFY as u32 | WS_VSCROLL.0 | WS_BORDER.0,
        18,
        314,
        486,
        126,
        IDC_WIDGET_LIST,
        font,
    );

    make("STATIC", "新增", s, 18, 452, 48, 20, 0, font);
    make("COMBOBOX", "", s | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0, 74, 448, 150, 200, IDC_WIDGET_KIND, font);
    make("BUTTON", "添加部件", s | WS_TABSTOP.0, 236, 446, 92, 28, IDC_ADD_WIDGET, font);
    make("BUTTON", "移除选中", s | WS_TABSTOP.0, 338, 446, 92, 28, IDC_REMOVE_WIDGET, font);

    make("STATIC", "不透明度", s, 18, 488, 66, 20, 0, font);
    make("EDIT", "", s | WS_BORDER.0 | WS_TABSTOP.0, 88, 484, 74, 26, IDC_W_OPACITY, font);
    make("STATIC", "强调色", s, 178, 488, 56, 20, 0, font);
    make("EDIT", "", s | WS_BORDER.0 | WS_TABSTOP.0, 238, 484, 90, 26, IDC_W_ACCENT, font);
    make("BUTTON", "更新选中部件", s | WS_TABSTOP.0, 342, 483, 120, 28, IDC_W_UPDATE, font);

    make("STATIC", "标题 / 待办条目", s, 18, 522, 140, 20, 0, font);
    make("EDIT", "", s | WS_BORDER.0 | WS_TABSTOP.0, 162, 518, 342, 26, IDC_W_TODO, font);

    // ---- 4. 常规设置 ----
    make("STATIC", "常规", s, 18, 560, 200, 22, 0, title_font);
    make(
        "BUTTON",
        "开机自动启动",
        s | BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
        18,
        588,
        160,
        24,
        IDC_AUTOSTART,
        font,
    );
    make(
        "BUTTON",
        "启动时最小化到托盘",
        s | BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
        200,
        588,
        200,
        24,
        IDC_START_MIN,
        font,
    );

    // ---- 底部按钮 ----
    make("BUTTON", "应用并保存", s | WS_TABSTOP.0, 288, 628, 106, 32, IDC_APPLY, font);
    make("BUTTON", "隐藏到托盘", s | WS_TABSTOP.0, 404, 628, 100, 32, IDC_CLOSE, font);

    // 填充下拉选项
    fill_combo(dlg(parent, IDC_MODE), &["静态图片", "动态视频", "纯色背景"]);
    fill_combo(dlg(parent, IDC_SCALE), &["填充（裁切）", "适应（留边）", "拉伸铺满"]);
    fill_combo(dlg(parent, IDC_FPS), &["15", "24", "30", "60"]);
    let tb_labels: Vec<&str> = TaskbarStyle::ALL.iter().map(|s| s.label()).collect();
    fill_combo(dlg(parent, IDC_TB_STYLE), &tb_labels);
    let wk_labels: Vec<&str> = WidgetKind::ALL.iter().map(|k| k.label()).collect();
    fill_combo(dlg(parent, IDC_WIDGET_KIND), &wk_labels);
    SendMessageW(dlg(parent, IDC_WIDGET_KIND), CB_SETCURSEL, WPARAM(0), LPARAM(0));
}

unsafe fn fill_combo(combo: HWND, items: &[&str]) {
    for &item in items {
        let buf = wide(item);
        SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(buf.as_ptr() as isize));
    }
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let notify = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if let Some(p) = panel_of(hwnd) {
                p.on_command(id, notify);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            if let Some(p) = panel_of(hwnd) {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(FG_TEXT));
                SetBkColor(hdc, COLORREF(BG_WINDOW));
                return LRESULT(p.bg_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            if let Some(p) = panel_of(hwnd) {
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(FG_TEXT));
                SetBkColor(hdc, COLORREF(BG_INPUT));
                return LRESULT(p.input_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        // 关闭时仅隐藏到托盘，不销毁窗口，确保之后可反复打开
        WM_CLOSE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWL_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn panel_of(hwnd: HWND) -> Option<&'static SettingsPanel> {
    let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut SettingsPanel;
    if ptr.is_null() {
        None
    } else {
        Some(&*ptr)
    }
}
