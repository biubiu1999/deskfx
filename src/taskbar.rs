//! 任务栏美化模块（参考 TranslucentTB 核心机制）。
//!
//! 通过 `user32.dll` 的 `SetWindowCompositionAttribute` 对主屏（`Shell_TrayWnd`）及
//! 副屏（`Shell_SecondaryTrayWnd`）任务栏应用透明、模糊、亚克力或纯色外观。
//!
//! 特性：
//! - 零注入、零钩子，极低 CPU/内存占用；
//! - 支持存在最大化窗口时自动切换为不透明，避免浅色应用下任务栏文字难以辨认；
//! - 程序退出时自动恢复系统默认任务栏。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use windows::core::{s, w};
use windows::Win32::Foundation::{BOOL, HWND};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

use crate::config::{TaskbarConfig, TaskbarStyle};
use crate::logger::{log_info, log_warn};
use crate::win::{class_name, for_each_top_window, has_maximized_window_on_monitor};

const WCA_ACCENT_POLICY: u32 = 19;

const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_GRADIENT: u32 = 1;
const ACCENT_ENABLE_TRANSPARENTGRADIENT: u32 = 2;
const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttributeData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttributeData) -> BOOL;

struct SharedTaskbar {
    config: TaskbarConfig,
    generation: u64,
}

/// 任务栏美化控制器。
pub struct TaskbarManager {
    stop: Arc<AtomicBool>,
    state: Arc<(Mutex<SharedTaskbar>, Condvar)>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl TaskbarManager {
    /// 启动任务栏美化后台维持线程。
    pub fn new(config: TaskbarConfig) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new((
            Mutex::new(SharedTaskbar {
                config,
                generation: 1,
            }),
            Condvar::new(),
        ));

        let t_stop = stop.clone();
        let t_state = state.clone();
        let thread = std::thread::Builder::new()
            .name("deskfx-taskbar".to_string())
            .spawn(move || taskbar_loop(t_state, t_stop))
            .ok();

        log_info("任务栏美化模块已启动");
        Self {
            stop,
            state,
            thread: Mutex::new(thread),
        }
    }

    /// 热更新任务栏配置，立即生效。
    pub fn apply(&self, config: TaskbarConfig) {
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.config = config;
            guard.generation = guard.generation.wrapping_add(1);
        }
        cvar.notify_all();
    }

    /// 停止线程并将所有任务栏恢复为系统默认样式。
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.state.1.notify_all();
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
        if let Some(set_wca) = load_set_wca() {
            let _ = apply_to_all_taskbars(set_wca, TaskbarStyle::Normal, 0, false);
        }
    }
}

impl Drop for TaskbarManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn taskbar_loop(state: Arc<(Mutex<SharedTaskbar>, Condvar)>, stop: Arc<AtomicBool>) {
    let Some(set_wca) = load_set_wca() else {
        log_warn("未找到 SetWindowCompositionAttribute，任务栏美化不可用");
        return;
    };

    let mut was_active = false;
    let mut last_logged_gen: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        let (cfg, gen) = {
            let guard = state.0.lock().unwrap();
            (guard.config.clone(), guard.generation)
        };

        if cfg.style == TaskbarStyle::Normal {
            if was_active {
                let _ = apply_to_all_taskbars(set_wca, TaskbarStyle::Normal, 0, false);
                was_active = false;
            }
            if last_logged_gen != gen {
                log_info("任务栏样式: 系统默认");
                last_logged_gen = gen;
            }
            // 系统默认模式下完全休眠，直到配置变更
            wait_change(&state, gen, Duration::from_secs(60));
            continue;
        }

        let applied = apply_to_all_taskbars(
            set_wca,
            cfg.style,
            cfg.color,
            cfg.opaque_when_maximized,
        );
        if last_logged_gen != gen {
            log_info(&format!(
                "任务栏样式已应用: {} (命中 {} 个任务栏窗口)",
                cfg.style.label(),
                applied
            ));
            last_logged_gen = gen;
        }
        was_active = true;

        // 定期维持（Explorer 切换焦点/托盘弹窗时可能重置任务栏属性）
        wait_change(&state, gen, Duration::from_millis(400));
    }
}

fn wait_change(state: &Arc<(Mutex<SharedTaskbar>, Condvar)>, seen_gen: u64, timeout: Duration) {
    let (lock, cvar) = &**state;
    if let Ok(guard) = lock.lock() {
        if guard.generation == seen_gen {
            let _ = cvar.wait_timeout(guard, timeout);
        }
    }
}

/// 动态解析 `user32.dll!SetWindowCompositionAttribute`。
fn load_set_wca() -> Option<SetWindowCompositionAttributeFn> {
    unsafe {
        let hmod = GetModuleHandleW(w!("user32.dll")).ok()?;
        let proc = GetProcAddress(hmod, s!("SetWindowCompositionAttribute"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, SetWindowCompositionAttributeFn>(proc))
    }
}

/// 将 ARGB (0xAARRGGBB) 转为 Windows AccentPolicy 使用的 ABGR (0xAABBGGRR)。
fn argb_to_abgr(argb: u32) -> u32 {
    let a = (argb >> 24) & 0xFF;
    let r = (argb >> 16) & 0xFF;
    let g = (argb >> 8) & 0xFF;
    let b = argb & 0xFF;
    (a << 24) | (b << 16) | (g << 8) | r
}

/// 根据样式生成 `AccentPolicy` 三元组 `(state, flags, abgr)`。
fn policy_params(style: TaskbarStyle, argb: u32) -> (u32, u32, u32) {
    match style {
        TaskbarStyle::Normal => (ACCENT_DISABLED, 0, 0),
        TaskbarStyle::Clear => (ACCENT_ENABLE_TRANSPARENTGRADIENT, 2, 0x0000_0000),
        // Win10 下 BlurBehind 传入 flags=2 + 深色容易变纯黑，使用 flags=0 保持纯净磨砂
        TaskbarStyle::Blur => (ACCENT_ENABLE_BLURBEHIND, 0, 0),
        TaskbarStyle::Acrylic => {
            // 亚克力在 alpha=0 时部分系统会出现黑块，确保至少为 1
            let a = ((argb >> 24) & 0xFF).max(1);
            let safe_argb = (a << 24) | (argb & 0x00FF_FFFF);
            (ACCENT_ENABLE_ACRYLICBLURBEHIND, 2, argb_to_abgr(safe_argb))
        }
        TaskbarStyle::Opaque => {
            let solid_argb = 0xFF00_0000 | (argb & 0x00FF_FFFF);
            (ACCENT_ENABLE_GRADIENT, 2, argb_to_abgr(solid_argb))
        }
    }
}

/// 枚举所有主/副屏任务栏窗口并按各自显示器独立应用样式，返回成功应用的任务栏数。
fn apply_to_all_taskbars(
    set_wca: SetWindowCompositionAttributeFn,
    style: TaskbarStyle,
    argb: u32,
    opaque_when_maximized: bool,
) -> usize {
    let mut count = 0usize;
    for_each_top_window(|hwnd| {
        let cls = class_name(hwnd);
        if cls == "Shell_TrayWnd" || cls == "Shell_SecondaryTrayWnd" {
            let effective = if opaque_when_maximized
                && style != TaskbarStyle::Normal
                && has_maximized_window_on_monitor(hwnd)
            {
                TaskbarStyle::Opaque
            } else {
                style
            };
            let (state, flags, abgr) = policy_params(effective, argb);
            let mut policy = AccentPolicy {
                accent_state: state,
                accent_flags: flags,
                gradient_color: abgr,
                animation_id: 0,
            };
            let mut data = WindowCompositionAttributeData {
                attrib: WCA_ACCENT_POLICY,
                pv_data: &mut policy as *mut AccentPolicy as *mut c_void,
                cb_data: std::mem::size_of::<AccentPolicy>(),
            };
            unsafe {
                if set_wca(hwnd, &mut data).as_bool() {
                    count += 1;
                }
            }
        }
        true
    });
    count
}
