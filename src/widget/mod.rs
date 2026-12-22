//! 桌面小部件子系统。

pub mod desktop_icons;
pub mod kinds;
pub mod surface;
pub mod weather;
pub mod window;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::config::{Config, WidgetKind};
use crate::logger::log_info;

pub use window::{EventQueue, WidgetEvent, WidgetWindow};

/// 小部件管理器：按配置创建 / 更新 / 销毁部件窗口，并始终保持索引同步。
pub struct WidgetManager {
    // WidgetWindow 的裸指针会交给 Win32 窗口保存，必须保持堆地址稳定，不能用 Vec 值存储
    #[allow(clippy::vec_box)]
    windows: Vec<Box<WidgetWindow>>,
    shared: Arc<Mutex<Config>>,
    events: EventQueue,
    quick_hidden: bool,
    hidden_flag: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
}

/// 后台图标维护线程：把分组框的桌面图标巡检/整理从 UI 线程剥离。
///
/// 旧实现在每个分组框的 `WM_TIMER` 里同步调用 Shell COM 枚举、定位并整理全部桌面图标，
/// 每次耗时 40~500ms，且每 2 秒所有分组框都会跑一轮，导致主线程长期被阻塞，
/// 鼠标位置转发被卡成一段一段（表现为鼠标移动越快、壁纸水波越卡）。
fn spawn_icon_sync_worker(
    shared: Arc<Mutex<Config>>,
    events: EventQueue,
    hidden: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
        }
        let mut last_run = Instant::now() - Duration::from_secs(10);
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(300));
            if stop.load(Ordering::Relaxed) || hidden.load(Ordering::Relaxed) {
                continue;
            }
            // 左键按下期间不干预，避免打断用户拖动桌面图标或分组框
            let lbutton_down =
                unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
            if lbutton_down || last_run.elapsed() < Duration::from_millis(2000) {
                continue;
            }
            last_run = Instant::now();

            let (fences, expanded_base, collapsed) = {
                let Ok(cfg) = shared.lock() else {
                    continue;
                };
                let mut fences: Vec<(usize, RECT)> = Vec::new();
                let mut expanded_base: Vec<(usize, Vec<String>)> = Vec::new();
                let mut collapsed: Vec<(usize, Vec<String>)> = Vec::new();
                for (i, w) in cfg.widgets.iter().enumerate() {
                    if w.kind != WidgetKind::Folder {
                        continue;
                    }
                    fences.push((
                        i,
                        RECT {
                            left: w.x,
                            top: w.y,
                            right: w.x + w.w,
                            bottom: w.y + kinds::effective_height(w),
                        },
                    ));
                    if w.collapsed {
                        collapsed.push((i, w.items.clone()));
                    } else {
                        expanded_base.push((i, w.items.clone()));
                    }
                }
                (fences, expanded_base, collapsed)
            };
            if expanded_base.is_empty() && collapsed.is_empty() {
                continue;
            }

            let results =
                desktop_icons::sync_fences_batch(&fences, &collapsed, kinds::FOLDER_HEADER_H);
            let mut batch = Vec::new();
            for (index, count, names) in results {
                let Some((_, base_items)) = expanded_base.iter().find(|(i, _)| *i == index) else {
                    continue;
                };
                batch.push(WidgetEvent::FolderSynced {
                    index,
                    count,
                    names,
                    base_items: base_items.clone(),
                });
            }
            if batch.is_empty() {
                continue;
            }
            if let Ok(mut q) = events.lock() {
                q.extend(batch);
            }
            let hwnd = crate::app::main_hwnd();
            if !hwnd.0.is_null() {
                unsafe {
                    let _ = PostMessageW(hwnd, crate::app::WM_PUMP, WPARAM(0), LPARAM(0));
                }
            }
        }
    });
}

impl WidgetManager {
    pub fn new(shared: Arc<Mutex<Config>>) -> Self {
        // 迁移清理：若旧版本曾把桌面文件移入 vault 或隐藏了此电脑/回收站，启动时安全还原回桌面
        window::restore_legacy_vault_items();
        let events: EventQueue = Arc::new(Mutex::new(Vec::new()));
        let hidden_flag = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::new(AtomicBool::new(false));
        spawn_icon_sync_worker(
            shared.clone(),
            events.clone(),
            hidden_flag.clone(),
            stop_flag.clone(),
        );
        Self {
            windows: Vec::new(),
            shared,
            events,
            quick_hidden: false,
            hidden_flag,
            stop_flag,
        }
    }

    /// 按当前配置同步部件窗口。
    pub fn sync(&mut self) {
        let wanted: Vec<_> = match self.shared.lock() {
            Ok(c) => c.widgets.clone(),
            Err(_) => return,
        };

        while self.windows.len() > wanted.len() {
            if let Some(mut w) = self.windows.pop() {
                w.destroy();
            }
        }
        for (i, cfg) in wanted.iter().enumerate() {
            if i >= self.windows.len() {
                match WidgetWindow::new(i, cfg.clone(), self.shared.clone(), self.events.clone()) {
                    Ok(mut w) => {
                        if self.quick_hidden {
                            w.set_quick_hidden(true);
                        }
                        log_info(&format!("已创建部件: {}", cfg.kind.label()));
                        self.windows.push(w);
                    }
                    Err(e) => crate::logger::log_error(&format!("创建部件失败: {e}")),
                }
            } else {
                let w = &mut self.windows[i];
                w.set_index(i);
                if w.config() != cfg {
                    w.update(cfg.clone());
                }
            }
        }
    }

    /// 网页壁纸更新后将所有分组框底板置回壁纸层顶层（仍在桌面图标之下）。
    pub fn raise_backdrops(&self) {
        for w in &self.windows {
            w.raise_backdrop();
        }
    }

    /// 汇总所有展开且未快速隐藏的分组框屏幕矩形 `(x, y, w, h, opacity, bg_color)`，供网页壁纸绘制底板。
    pub fn collect_fence_backdrops(&self) -> Vec<(i32, i32, i32, i32, f32, u32)> {
        if self.quick_hidden {
            return Vec::new();
        }
        self.windows
            .iter()
            .filter_map(|w| w.backdrop_rect_info())
            .collect()
    }

    /// 切换双击桌面快速隐藏状态（同步显隐全部小部件与底板）。
    pub fn set_quick_hidden(&mut self, hidden: bool) {
        self.quick_hidden = hidden;
        self.hidden_flag.store(hidden, Ordering::Relaxed);
        for w in &mut self.windows {
            w.set_quick_hidden(hidden);
        }
    }

    pub fn is_quick_hidden(&self) -> bool {
        self.quick_hidden
    }

    /// 处理部件发出的事件（移除等）。
    pub fn pump_events(&mut self) {
        let events: Vec<WidgetEvent> = match self.events.lock() {
            Ok(mut g) => std::mem::take(&mut *g),
            Err(_) => return,
        };
        for ev in events {
            match ev {
                WidgetEvent::Remove(index) => {
                    if let Some(w) = self.windows.get_mut(index) {
                        w.recall_if_collapsed();
                    }
                    let mut removed = false;
                    let mut vault_items = Vec::new();
                    if let Ok(mut cfg) = self.shared.lock() {
                        if index < cfg.widgets.len() {
                            let w = cfg.widgets.remove(index);
                            if w.kind == crate::config::WidgetKind::Folder {
                                vault_items = w
                                    .items
                                    .into_iter()
                                    .filter(|s| s.contains("\\DeskFX\\vault\\"))
                                    .collect();
                            }
                            removed = true;
                        }
                    }
                    for item in vault_items {
                        window::restore_from_vault(&item);
                    }
                    if removed {
                        crate::app::save_config();
                        self.sync();
                        crate::app::sync_fence_backdrops();
                    }
                }
                WidgetEvent::FolderSynced {
                    index,
                    count,
                    names,
                    base_items,
                } => {
                    if let Some(w) = self.windows.get_mut(index) {
                        w.apply_folder_sync(count, names, &base_items);
                    }
                }
            }
        }
    }

    /// 退出时召回已卷起图标、恢复桌面图标可见并销毁全部小部件窗口。
    pub fn shutdown(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        while let Some(mut w) = self.windows.pop() {
            w.recall_if_collapsed();
            w.destroy();
        }
        let _ = desktop_icons::restore_offscreen_items();
        desktop_icons::set_desktop_icons_visible(true);
    }
}
