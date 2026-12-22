//! 应用级共享状态。
//!
//! 配置在整个进程内共享一份（`Arc<Mutex<Config>>`），部件窗口、设置面板、
//! 壁纸层、任务栏美化模块都通过它读写；这里也负责把配置落盘。

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::config::{Config, TaskbarStyle};
use crate::logger::log_error;
use crate::web_wallpaper::WebWallpaperManager;
use crate::widget::WidgetManager;

static SHARED: OnceLock<Arc<Mutex<Config>>> = OnceLock::new();
static PATH: OnceLock<PathBuf> = OnceLock::new();
static HOOKS: OnceLock<Hooks> = OnceLock::new();
/// 主线程持有的应用状态（裸指针，只在主线程访问）。
static APP_STATE: AtomicIsize = AtomicIsize::new(0);
/// 主消息窗口句柄，用于部件窗口把事件投递回主线程。
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// 应用状态：部件管理器与网页壁纸管理器。
pub struct AppState {
    pub manager: WidgetManager,
    pub web_wallpaper: WebWallpaperManager,
}

/// 转发到主线程动作的钩子。
pub struct Hooks {
    /// 打开设置面板
    pub open_panel: Box<dyn Fn() + Send + Sync>,
    /// 暂停 / 继续壁纸播放
    pub toggle_pause: Box<dyn Fn() + Send + Sync>,
    /// 重新加载壁纸
    pub reload_wallpaper: Box<dyn Fn() + Send + Sync>,
    /// 快捷切换任务栏风格
    pub set_taskbar_style: Box<dyn Fn(TaskbarStyle) + Send + Sync>,
    /// 退出应用
    pub quit: Box<dyn Fn() + Send + Sync>,
}

/// 初始化共享配置，返回共享句柄。
pub fn init_config(path: PathBuf, cfg: Config) -> Arc<Mutex<Config>> {
    let shared = Arc::new(Mutex::new(cfg));
    let _ = SHARED.set(shared.clone());
    let _ = PATH.set(path);
    shared
}

/// 取共享配置。
pub fn config() -> Option<Arc<Mutex<Config>>> {
    SHARED.get().cloned()
}

/// 注册动作钩子。
pub fn set_hooks(h: Hooks) {
    let _ = HOOKS.set(h);
}

/// 取动作钩子。
pub fn hooks() -> Option<&'static Hooks> {
    HOOKS.get()
}

/// 把当前配置写到磁盘。
pub fn save_config() {
    let (Some(shared), Some(path)) = (SHARED.get(), PATH.get()) else {
        return;
    };
    let cfg = match shared.lock() {
        Ok(c) => c.clone(),
        Err(_) => return,
    };
    if let Err(e) = cfg.save(path) {
        log_error(&format!("保存配置失败: {e}"));
    }
}

/// 登记应用状态指针。
pub fn set_app_state(state: &mut AppState) {
    APP_STATE.store(state as *mut AppState as isize, Ordering::Relaxed);
}

/// 取应用状态（仅主线程可调用）。
pub fn app_state() -> Option<&'static mut AppState> {
    let ptr = APP_STATE.load(Ordering::Relaxed) as *mut AppState;
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &mut *ptr })
    }
}

/// 配置变更后同步部件窗口。
pub fn notify_config_changed() {
    if let Some(state) = app_state() {
        state.manager.sync();
        let rects = state.manager.collect_fence_backdrops();
        state.web_wallpaper.sync_fence_backdrops(&rects);
    }
}

/// 将当前所有展开且可见的分组框坐标同步给网页壁纸层，渲染毛玻璃底板。
pub fn sync_fence_backdrops() {
    if let Some(state) = app_state() {
        let rects = state.manager.collect_fence_backdrops();
        state.web_wallpaper.sync_fence_backdrops(&rects);
    }
}

/// 登记主消息窗口句柄。
pub fn set_main_hwnd(hwnd: windows::Win32::Foundation::HWND) {
    MAIN_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
}

/// 主消息窗口句柄。
pub fn main_hwnd() -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(MAIN_HWND.load(Ordering::Relaxed) as *mut std::ffi::c_void)
}

/// 通知主线程热更新网页壁纸层。
pub fn sync_web_wallpaper() {
    let hwnd = main_hwnd();
    if !hwnd.0.is_null() {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd,
                WM_SYNC_WEB,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
}

/// 部件请求主线程处理事件时使用的消息。
pub const WM_PUMP: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 2;
/// 请求主线程同步交互网页壁纸层的消息。
pub const WM_SYNC_WEB: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 3;
/// 后台探针线程发现光标变化时唤醒主线程转发鼠标位置的消息。
pub const WM_MOUSE_TICK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 4;

/// 后台探针线程发现光标/按键状态变化时唤醒主线程。
///
/// 之前用 `SetTimer(16ms)` + `WM_TIMER` 驱动鼠标转发，而 `WM_TIMER` 是低优先级消息、
/// 会被同线程的长时间阻塞合并丢弃（实测 2 秒只跑 13~35 次），导致鼠标位置被“攒成一阵一阵”。
pub fn wake_mouse_tick() {
    let hwnd = main_hwnd();
    if !hwnd.0.is_null() {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd,
                WM_MOUSE_TICK,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
}
