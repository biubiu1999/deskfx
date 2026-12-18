//! 桌面小部件子系统。

pub mod desktop_icons;
pub mod kinds;
pub mod surface;
pub mod weather;
pub mod window;

use std::sync::{Arc, Mutex};

use crate::config::Config;
use crate::logger::log_info;

pub use window::{EventQueue, WidgetEvent, WidgetWindow};

/// 小部件管理器：按配置创建 / 更新 / 销毁部件窗口，并始终保持索引同步。
pub struct WidgetManager {
    windows: Vec<Box<WidgetWindow>>,
    shared: Arc<Mutex<Config>>,
    events: EventQueue,
    quick_hidden: bool,
}

impl WidgetManager {
    pub fn new(shared: Arc<Mutex<Config>>) -> Self {
        // 迁移清理：若旧版本曾把桌面文件移入 vault 或隐藏了此电脑/回收站，启动时安全还原回桌面
        window::restore_legacy_vault_items();
        Self {
            windows: Vec::new(),
            shared,
            events: Arc::new(Mutex::new(Vec::new())),
            quick_hidden: false,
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
            }
        }
    }

    /// 退出时召回已卷起图标、恢复桌面图标可见并销毁全部小部件窗口。
    pub fn shutdown(&mut self) {
        while let Some(mut w) = self.windows.pop() {
            w.recall_if_collapsed();
            w.destroy();
        }
        let _ = desktop_icons::restore_offscreen_items();
        desktop_icons::set_desktop_icons_visible(true);
    }
}
