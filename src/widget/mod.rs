//! 桌面小部件子系统。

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
}

impl WidgetManager {
    pub fn new(shared: Arc<Mutex<Config>>) -> Self {
        Self {
            windows: Vec::new(),
            shared,
            events: Arc::new(Mutex::new(Vec::new())),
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
                    Ok(w) => {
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

    /// 处理部件发出的事件（移除等）。
    pub fn pump_events(&mut self) {
        let events: Vec<WidgetEvent> = match self.events.lock() {
            Ok(mut g) => std::mem::take(&mut *g),
            Err(_) => return,
        };
        for ev in events {
            match ev {
                WidgetEvent::Remove(index) => {
                    let mut removed = false;
                    if let Ok(mut cfg) = self.shared.lock() {
                        if index < cfg.widgets.len() {
                            cfg.widgets.remove(index);
                            removed = true;
                        }
                    }
                    if removed {
                        crate::app::save_config();
                        self.sync();
                    }
                }
            }
        }
    }

    /// 退出时销毁全部小部件窗口。
    pub fn shutdown(&mut self) {
        while let Some(mut w) = self.windows.pop() {
            w.destroy();
        }
    }
}
