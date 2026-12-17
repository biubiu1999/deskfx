//! 配置模型与持久化。
//!
//! 配置存放于 `%APPDATA%\DeskFX\config.json`，采用 serde_json 序列化。
//! 所有字段均带 `#[serde(default)]`，保证旧版本配置文件缺失字段时仍可正常加载。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::logger::log_warn;

/// 壁纸来源类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WallpaperMode {
    /// 静态图片壁纸
    Image,
    /// 视频动态壁纸（Media Foundation 解码）
    Video,
    /// 纯色壁纸
    #[default]
    Solid,
}

/// 壁纸缩放方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ScaleMode {
    /// 填满（保持比例裁切）
    #[default]
    Fill,
    /// 适应（保持比例留边）
    Fit,
    /// 拉伸（忽略比例）
    Stretch,
}

/// 壁纸配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WallpaperConfig {
    pub mode: WallpaperMode,
    /// 图片或视频文件路径
    pub path: String,
    /// 纯色模式的颜色（ARGB）
    pub color: u32,
    pub scale: ScaleMode,
    /// 播放帧率上限（视频）
    pub fps: u32,
    /// 是否手动暂停
    pub paused: bool,
    /// 多显示器处理：true = 每个显示器独立播放，false = 拉伸铺满虚拟桌面
    pub per_monitor: bool,
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        Self {
            mode: WallpaperMode::Solid,
            path: String::new(),
            color: 0xFF181A20,
            scale: ScaleMode::Fill,
            fps: 30,
            paused: false,
            per_monitor: true,
        }
    }
}

/// 任务栏美化风格。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TaskbarStyle {
    /// 系统默认（不接管）
    Normal,
    /// 全透明
    #[default]
    Clear,
    /// 磨砂模糊
    Blur,
    /// 亚克力半透明
    Acrylic,
    /// 自定义纯色不透明
    Opaque,
}

impl TaskbarStyle {
    pub const ALL: [TaskbarStyle; 5] = [
        TaskbarStyle::Normal,
        TaskbarStyle::Clear,
        TaskbarStyle::Blur,
        TaskbarStyle::Acrylic,
        TaskbarStyle::Opaque,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TaskbarStyle::Normal => "系统默认",
            TaskbarStyle::Clear => "全透明",
            TaskbarStyle::Blur => "磨砂模糊",
            TaskbarStyle::Acrylic => "亚克力",
            TaskbarStyle::Opaque => "纯色不透明",
        }
    }
}

/// 任务栏美化配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskbarConfig {
    pub style: TaskbarStyle,
    /// 叠加色调（ARGB，高 8 位为透明度）
    pub color: u32,
    /// 存在最大化窗口时自动切换为不透明（防止浅色应用下任务栏看不清）
    pub opaque_when_maximized: bool,
}

impl Default for TaskbarConfig {
    fn default() -> Self {
        Self {
            style: TaskbarStyle::Clear,
            color: 0x80181A20,
            opaque_when_maximized: true,
        }
    }
}

/// 小部件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WidgetKind {
    /// 桌面记事本
    Note,
    /// 图标分类盒（类 Fences）
    Folder,
    /// 数字时钟
    #[default]
    Clock,
    /// 模拟时钟
    AnalogClock,
    /// 日历
    Calendar,
    /// 系统监控（CPU / 内存）
    Monitor,
    /// 待办清单
    Todo,
    /// 天气
    Weather,
}

impl WidgetKind {
    pub const ALL: [WidgetKind; 8] = [
        WidgetKind::Note,
        WidgetKind::Folder,
        WidgetKind::Clock,
        WidgetKind::AnalogClock,
        WidgetKind::Calendar,
        WidgetKind::Monitor,
        WidgetKind::Todo,
        WidgetKind::Weather,
    ];

    /// 用于界面显示的中文名称。
    pub fn label(self) -> &'static str {
        match self {
            WidgetKind::Note => "记事本",
            WidgetKind::Folder => "图标分类盒",
            WidgetKind::Clock => "数字时钟",
            WidgetKind::AnalogClock => "模拟时钟",
            WidgetKind::Calendar => "日历",
            WidgetKind::Monitor => "系统监控",
            WidgetKind::Todo => "待办清单",
            WidgetKind::Weather => "天气",
        }
    }

    /// 默认尺寸（像素）。
    pub fn default_size(self) -> (i32, i32) {
        match self {
            WidgetKind::Note => (280, 220),
            WidgetKind::Folder => (340, 240),
            WidgetKind::Clock => (270, 96),
            WidgetKind::AnalogClock => (176, 176),
            WidgetKind::Calendar => (260, 232),
            WidgetKind::Monitor => (260, 156),
            WidgetKind::Todo => (260, 196),
            WidgetKind::Weather => (240, 124),
        }
    }
}

/// 单个小部件的配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetConfig {
    pub kind: WidgetKind,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// 背景不透明度 0.0 - 1.0
    pub opacity: f32,
    /// 强调色（ARGB）
    pub accent: u32,
    /// 是否置顶
    pub on_top: bool,
    /// 是否锁定位置（锁定后不可拖动）
    pub locked: bool,
    /// 标题（用于记事本标题、图标分类盒名称）
    pub title: String,
    /// 记事本正文（仅 Note 使用）
    pub note: String,
    /// 是否折叠（仅 Folder 使用）
    pub collapsed: bool,
    /// 待办条目（Todo）或快捷方式/文件路径列表（Folder）
    pub items: Vec<String>,
    /// 待办完成状态（与 items 对应）
    pub done: Vec<bool>,
}

impl Default for WidgetConfig {
    fn default() -> Self {
        Self::new(WidgetKind::Clock, 80, 80)
    }
}

impl WidgetConfig {
    pub fn new(kind: WidgetKind, x: i32, y: i32) -> Self {
        let (w, h) = kind.default_size();
        let (title, note, items, done) = match kind {
            WidgetKind::Note => (
                "记事本".to_string(),
                "双击卡片或右键“编辑内容”开始记录...\n支持多行文本与中文输入。".to_string(),
                Vec::new(),
                Vec::new(),
            ),
            WidgetKind::Folder => ("常用工具".to_string(), String::new(), Vec::new(), Vec::new()),
            WidgetKind::Todo => (
                String::new(),
                String::new(),
                vec!["整理今日计划".to_string(), "专注工作 45 分钟".to_string()],
                vec![false, false],
            ),
            _ => (String::new(), String::new(), Vec::new(), Vec::new()),
        };
        Self {
            kind,
            x,
            y,
            w,
            h,
            opacity: 0.78,
            accent: 0xFF5B9BFF,
            on_top: false,
            locked: false,
            title,
            note,
            collapsed: false,
            items,
            done,
        }
    }
}

/// 全局设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// 开机自启
    pub autostart: bool,
    /// 启动时最小化到托盘
    pub start_minimized: bool,
    /// 全屏/最大化应用时自动暂停视频解码以省电
    pub pause_when_fullscreen: bool,
    /// 主题色（ARGB），用于界面与部件描边
    pub theme: u32,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            autostart: false,
            start_minimized: false,
            pause_when_fullscreen: true,
            theme: 0xFF5B9BFF,
        }
    }
}

/// 应用总配置。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub wallpaper: WallpaperConfig,
    pub taskbar: TaskbarConfig,
    pub widgets: Vec<WidgetConfig>,
    pub general: GeneralConfig,
}

impl Config {
    /// 从磁盘加载；文件不存在时返回带示例时钟的默认配置，解析失败时回退默认配置。
    pub fn load(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            let mut cfg = Self::default();
            cfg.widgets.push(WidgetConfig::new(WidgetKind::Clock, 80, 80));
            return cfg;
        };
        match serde_json::from_str::<Config>(&text) {
            Ok(cfg) => cfg,
            Err(e) => {
                log_warn(&format!("配置文件解析失败，使用默认配置: {e}"));
                let mut cfg = Self::default();
                cfg.widgets.push(WidgetConfig::new(WidgetKind::Clock, 80, 80));
                cfg
            }
        }
    }

    /// 写回磁盘。先写临时文件再改名，避免中途崩溃损坏配置。
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// 配置文件的默认路径：`%APPDATA%\DeskFX\config.json`
pub fn default_config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("DeskFX").join("config.json")
}
