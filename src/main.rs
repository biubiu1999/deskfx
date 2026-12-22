//! DeskFX —— 轻量级 Windows 桌面美化工具。
//!
//! 核心模块：
//! - `wallpaper`：D3D11 动态壁纸（视频 / 静态图 / 纯色 + 全屏自动暂停省电）；
//! - `taskbar`：轻量任务栏美化（全透明 / 模糊 / 亚克力 / 最大化自动不透明）；
//! - `widget`：GDI+ 抗锯齿桌面小部件（时钟 / 日历 / 系统监控 / 待办 / 天气）；
//! - `panel` / `tray`：深色设置面板与系统托盘入口。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod logger;
mod media;
mod panel;
mod render;
mod taskbar;
mod tray;
mod wallpaper;
mod web_wallpaper;
mod widget;
mod win;

use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RID_INPUT, RIM_TYPEMOUSE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, GetMessageW, KillTimer,
    PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage, HWND_MESSAGE, MSG,
    RI_MOUSE_LEFT_BUTTON_DOWN, WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_TIMER, WNDCLASSW,
};

use crate::panel::SettingsPanel;
use crate::taskbar::TaskbarManager;
use crate::tray::Tray;
use crate::wallpaper::WallpaperLayer;
use crate::web_wallpaper::WebWallpaperManager;
use crate::widget::WidgetManager;

const TIMER_WEB_MAINT: usize = 9001;

#[derive(Default)]
struct DesktopClickTracker {
    last_blank_click: Option<(Instant, POINT)>,
}

thread_local! {
    static DESKTOP_CLICK: RefCell<DesktopClickTracker> = RefCell::new(DesktopClickTracker::default());
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // ---- 配置 ----
    let config_path = config::default_config_path();
    let cfg = config::Config::load(&config_path);
    let start_minimized = cfg.general.start_minimized;
    let shared = app::init_config(config_path, cfg.clone());
    logger::log_info("DeskFX 启动");
    app::save_config();

    // ---- 壁纸层 ----
    let wallpaper_slot: Arc<Mutex<Option<Arc<WallpaperLayer>>>> = Arc::new(Mutex::new(None));
    match WallpaperLayer::new(cfg.wallpaper.clone(), cfg.general.pause_when_fullscreen) {
        Ok(layer) => {
            if layer.is_embedded() {
                logger::log_info("壁纸层已嵌入桌面图标层之下");
            } else {
                logger::log_warn("壁纸层未成功嵌入桌面");
            }
            *wallpaper_slot.lock().unwrap() = Some(Arc::new(layer));
        }
        Err(e) => logger::log_error(&format!("创建壁纸层失败: {e}")),
    }

    // ---- 任务栏美化 ----
    let taskbar_mgr = Arc::new(TaskbarManager::new(cfg.taskbar.clone()));

    // ---- 天气后台线程 ----
    widget::weather::start();

    // ---- 设置面板 ----
    let panel = match SettingsPanel::new(
        shared.clone(),
        wallpaper_slot.clone(),
        taskbar_mgr.clone(),
    ) {
        Ok(p) => p,
        Err(e) => {
            logger::log_error(&format!("创建设置面板失败: {e}"));
            return;
        }
    };
    let panel = Arc::new(Mutex::new(panel));

    // ---- 主消息窗口（接收部件事件）----
    let main_hwnd = unsafe {
        let cls = win::wide("DeskFXMainWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: win::module_instance(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            win::module_instance(),
            None,
        )
        .unwrap_or_default()
    };
    app::set_main_hwnd(main_hwnd);

    // 注册鼠标原始输入（INPUTSINK：即使本程序不是前台窗口也能收到按键事件），
    // 用于事件驱动地识别“双击桌面空白处”。
    unsafe {
        let rid = RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: main_hwnd,
        };
        if let Err(e) = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32)
        {
            logger::log_warn(&format!("注册鼠标原始输入失败: {e:?}"));
        }
    }

    // ---- 部件管理器与网页壁纸管理器 ----
    let manager = WidgetManager::new(shared.clone());
    let web_wallpaper = WebWallpaperManager::new();
    let mut state = Box::new(app::AppState {
        manager,
        web_wallpaper,
    });
    app::set_app_state(&mut state);
    if let Some(st) = app::app_state() {
        st.manager.sync();
        st.web_wallpaper
            .sync(&cfg.wallpaper, cfg.general.pause_when_fullscreen);
        st.manager.raise_backdrops();
        let rects = st.manager.collect_fence_backdrops();
        st.web_wallpaper.sync_fence_backdrops(&rects);
        update_web_maint_timer(main_hwnd, st.web_wallpaper.has_active());
    }

    // ---- 托盘 ----
    let _tray = match Tray::new() {
        Ok(t) => Some(t),
        Err(e) => {
            logger::log_error(&format!("创建托盘图标失败: {e}"));
            None
        }
    };

    // ---- 动作钩子 ----
    let panel_hook = panel.clone();
    let shared_pause = shared.clone();
    let wallpaper_pause = wallpaper_slot.clone();
    let shared_reload = shared.clone();
    let wallpaper_reload = wallpaper_slot.clone();
    let shared_tb = shared.clone();
    let taskbar_hook = taskbar_mgr.clone();

    app::set_hooks(app::Hooks {
        open_panel: Box::new(move || {
            if let Ok(p) = panel_hook.lock() {
                p.show();
            }
        }),
        toggle_pause: Box::new(move || {
            let mut wall = None;
            if let Ok(mut c) = shared_pause.lock() {
                c.wallpaper.paused = !c.wallpaper.paused;
                wall = Some((c.wallpaper.clone(), c.general.pause_when_fullscreen));
            }
            if let (Some((wc, pfs)), Ok(slot)) = (wall, wallpaper_pause.lock()) {
                if let Some(l) = slot.as_ref() {
                    l.apply(wc, pfs);
                }
            }
            app::save_config();
        }),
        reload_wallpaper: Box::new(move || {
            let wall = shared_reload
                .lock()
                .ok()
                .map(|c| (c.wallpaper.clone(), c.general.pause_when_fullscreen));
            if let (Some((wc, pfs)), Ok(slot)) = (wall, wallpaper_reload.lock()) {
                if let Some(l) = slot.as_ref() {
                    l.apply(wc, pfs);
                }
            }
            app::sync_web_wallpaper();
        }),
        set_taskbar_style: Box::new(move |style| {
            let mut tb_cfg = None;
            if let Ok(mut c) = shared_tb.lock() {
                c.taskbar.style = style;
                tb_cfg = Some(c.taskbar.clone());
            }
            if let Some(tc) = tb_cfg {
                taskbar_hook.apply(tc);
            }
            app::save_config();
        }),
        quit: Box::new(|| unsafe {
            PostQuitMessage(0);
        }),
    });

    // 非最小化启动时自动弹出设置面板
    if !start_minimized {
        if let Ok(p) = panel.lock() {
            p.show();
        }
    }

    // ---- 消息循环 ----
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0).as_bool() {
            let _ = TranslateMessage(&mut msg);
            DispatchMessageW(&mut msg);
        }
    }

    // ---- 优雅清理（恢复任务栏默认外观、销毁小部件、停止壁纸线程）----
    logger::log_info("DeskFX 退出");
    if let Some(st) = app::app_state() {
        st.web_wallpaper.shutdown();
        st.manager.shutdown();
    }
    if let Ok(mut slot) = wallpaper_slot.lock() {
        if let Some(l) = slot.take() {
            l.shutdown();
        }
    }
    taskbar_mgr.shutdown();
    app::save_config();
}

fn update_web_maint_timer(hwnd: HWND, active: bool) {
    unsafe {
        if active {
            // 仅保留低频维护定时器（补齐注入 + 遮挡状态刷新）。
            // 鼠标位置由后台探针线程通过 WM_MOUSE_TICK 唤醒转发，不占用 WM_TIMER。
            SetTimer(hwnd, TIMER_WEB_MAINT, 400, None);
        } else {
            let _ = KillTimer(hwnd, TIMER_WEB_MAINT);
        }
    }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == app::WM_PUMP {
        if let Some(state) = app::app_state() {
            state.manager.pump_events();
        }
        return LRESULT(0);
    }
    if msg == app::WM_SYNC_WEB {
        if let (Some(state), Some(shared)) = (app::app_state(), app::config()) {
            if let Ok(cfg) = shared.lock() {
                state
                    .web_wallpaper
                    .sync(&cfg.wallpaper, cfg.general.pause_when_fullscreen);
                state.manager.raise_backdrops();
                let rects = state.manager.collect_fence_backdrops();
                state.web_wallpaper.sync_fence_backdrops(&rects);
                update_web_maint_timer(hwnd, state.web_wallpaper.has_active());
            }
        }
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == TIMER_WEB_MAINT {
        if let Some(state) = app::app_state() {
            state.web_wallpaper.apply_occlusion();
        }
        return LRESULT(0);
    }
    if msg == app::WM_MOUSE_TICK {
        if let Some(state) = app::app_state() {
            state.web_wallpaper.tick_mouse();
        }
        return LRESULT(0);
    }
    if msg == WM_INPUT {
        handle_raw_input(lparam);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// 事件驱动识别“双击桌面空白处”：读取鼠标原始输入的左键按下事件。
///
/// 旧实现用 50ms 定时器轮询 `GetAsyncKeyState(VK_LBUTTON)`，既会漏掉短促点击，
/// 又会在主线程被阻塞时错过双击时间窗，导致需要双击很多次才能触发。
fn handle_raw_input(lparam: LPARAM) {
    let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    let n = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as *mut std::ffi::c_void),
            RID_INPUT,
            Some(&mut raw as *mut _ as *mut std::ffi::c_void),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if n == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
        return;
    }
    let flags = unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags };
    if flags & (RI_MOUSE_LEFT_BUTTON_DOWN as u16) == 0 {
        return;
    }
    toggle_on_desktop_blank_double_click();
}

fn toggle_on_desktop_blank_double_click() {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    let triggered = DESKTOP_CLICK.with(|cell| {
        let mut st = cell.borrow_mut();
        if !widget::desktop_icons::is_point_on_desktop_blank(pt) {
            st.last_blank_click = None;
            return false;
        }
        let now = Instant::now();
        let dbl_ms = unsafe { GetDoubleClickTime() }.clamp(200, 800) as u64;
        if let Some((prev_t, prev_pt)) = st.last_blank_click {
            if now.duration_since(prev_t) <= Duration::from_millis(dbl_ms)
                && (pt.x - prev_pt.x).abs() <= 10
                && (pt.y - prev_pt.y).abs() <= 10
            {
                st.last_blank_click = None;
                return true;
            }
        }
        st.last_blank_click = Some((now, pt));
        false
    });

    if !triggered {
        return;
    }
    if let Some(state) = app::app_state() {
        let next_hidden = !state.manager.is_quick_hidden();
        widget::desktop_icons::set_desktop_icons_visible(!next_hidden);
        state.manager.set_quick_hidden(next_hidden);
        let rects = state.manager.collect_fence_backdrops();
        state.web_wallpaper.sync_fence_backdrops(&rects);
        logger::log_info(if next_hidden {
            "双击桌面空白：已快速隐藏桌面图标与小部件"
        } else {
            "双击桌面空白：已恢复显示桌面图标与小部件"
        });
    }
}
