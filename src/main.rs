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
mod widget;
mod win;

use std::sync::{Arc, Mutex};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostQuitMessage,
    RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
};

use crate::panel::SettingsPanel;
use crate::taskbar::TaskbarManager;
use crate::tray::Tray;
use crate::wallpaper::WallpaperLayer;
use crate::widget::WidgetManager;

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

    // ---- 部件管理器 ----
    let manager = WidgetManager::new(shared.clone());
    let mut state = Box::new(app::AppState { manager });
    app::set_app_state(&mut state);
    app::app_state().unwrap().manager.sync();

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
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
