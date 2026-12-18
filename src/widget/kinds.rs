//! 各类桌面小部件的 GDI+ 抗锯齿绘制逻辑。

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemInfo, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::config::{DirViewMode, WidgetConfig, WidgetKind};
use crate::widget::surface::{Align, Surface};

/// 文件夹小工具中的单个条目（子目录或文件）。
#[derive(Clone, Debug)]
pub struct DirEntryInfo {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub ext: String,
}

/// 部件的跨帧状态。
#[derive(Default)]
pub enum WidgetState {
    #[default]
    Plain,
    /// 系统监控需要保存上一次的时间采样才能算 CPU 占用。
    Monitor {
        last_idle: u64,
        last_kernel: u64,
        last_user: u64,
    },
    /// 文件夹小工具的当前浏览目录、缓存条目与滚动偏移。
    DirBrowse {
        root_dir: String,
        current_dir: String,
        entries: Vec<DirEntryInfo>,
        scroll: usize,
        last_scan: Instant,
    },
}

const WEEKDAYS: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];

const TEXT_PRIMARY: u32 = 0xF20F_172A;
const TEXT_SECONDARY: u32 = 0xC447_5569;
const TEXT_MUTED: u32 = 0x9664_748B;
const DIVIDER_LIGHT: u32 = 0x1A0F_172A;

/// 图标分类盒标题栏高度。
pub const FOLDER_HEADER_H: i32 = 38;
/// 图标分类盒标题栏右侧折叠按钮宽度。
pub const FOLDER_TOGGLE_W: i32 = 34;

fn is_dark_rgb(rgb: u32) -> bool {
    let r = ((rgb >> 16) & 0xFF) as f32;
    let g = ((rgb >> 8) & 0xFF) as f32;
    let b = (rgb & 0xFF) as f32;
    0.299 * r + 0.587 * g + 0.114 * b < 145.0
}

fn header_colors(cfg: &WidgetConfig, alpha: u32) -> (u32, u32, u32, u32, u32) {
    let rgb = if cfg.header_color != 0 {
        cfg.header_color & 0x00FF_FFFF
    } else {
        0x00F4_F7FB
    };
    let bg = (alpha << 24) | rgb;
    if is_dark_rgb(rgb) {
        (bg, 0xF5FF_FFFF, 0xD8E2_E8F0, 0x26FF_FFFF, 0x2AFF_FFFF)
    } else {
        (bg, TEXT_PRIMARY, TEXT_SECONDARY, 0x180F_172A, DIVIDER_LIGHT)
    }
}

/// 根据卡片底色深浅自动返回 `(主文字, 次文字, 弱文字, 柔和底块/轨道)`。
fn body_text_colors(cfg: &WidgetConfig) -> (u32, u32, u32, u32) {
    let rgb = if cfg.bg_color != 0 {
        cfg.bg_color & 0x00FF_FFFF
    } else {
        0x00F8_FAFC
    };
    if is_dark_rgb(rgb) {
        (0xF5FF_FFFF, 0xDCE2_E8F0, 0xB0CB_D5E1, 0x1EFF_FFFF)
    } else {
        (TEXT_PRIMARY, TEXT_SECONDARY, TEXT_MUTED, 0x120F_172A)
    }
}

/// 计算部件当前的实际显示高度。
pub fn effective_height(cfg: &WidgetConfig) -> i32 {
    if matches!(
        cfg.kind,
        WidgetKind::Folder | WidgetKind::Dirs | WidgetKind::Todo
    ) && cfg.collapsed
    {
        return FOLDER_HEADER_H;
    }
    cfg.h.max(FOLDER_HEADER_H)
}

/// 绘制原生桌面分组框（单窗口：可见圆角边框 + 无缝贴合标题栏 + 折叠按钮 + 8px 缩放热区，框内保持 alpha=0 100% 穿透给原生桌面图标）。
pub fn draw_folder_frame(surface: &mut Surface, cfg: &WidgetConfig, icon_count: usize) {
    let w = cfg.w as f32;
    let h = effective_height(cfg) as f32;
    let accent = cfg.accent | 0xFF00_0000;
    let title = if cfg.title.trim().is_empty() {
        "图标分类"
    } else {
        cfg.title.as_str()
    };

    surface.clear();

    let border_alpha = ((cfg.opacity.clamp(0.2, 1.0) * 180.0 + 95.0).round() as u32).clamp(150, 245);
    let border_rgb = if cfg.border_color != 0 {
        cfg.border_color & 0x00FF_FFFF
    } else {
        0x00F8_FAFC
    };
    let main_border = (border_alpha << 24) | border_rgb;
    // 标题栏比底板略实一点（+12），避免出现「标题栏近乎不透明、卡片却半透明」的断裂感。
    let hdr_alpha = ((cfg.opacity.clamp(0.2, 1.0) * 255.0 + 12.0).round() as u32).clamp(175, 250);
    let (hdr_bg, hdr_text_col, hdr_sub_col, btn_bg, divider_col) = header_colors(cfg, hdr_alpha);

    if cfg.collapsed {
        // 卷起态：紧凑小圆角标题栏 + 单条无缝外框
        surface.fill_round_rect(0.75, 0.75, w - 1.5, h - 1.5, 7.0, hdr_bg);
        surface.stroke_round_rect(0.75, 0.75, w - 1.5, h - 1.5, 7.0, 1.5, main_border);
    } else {
        // 展开态：顶部圆角标题栏铺满边框内侧，再绘单条清晰外框与底部分隔线，避免双线错位分离
        surface.fill_top_round_rect(
            0.75,
            0.75,
            w - 1.5,
            FOLDER_HEADER_H as f32 - 0.75,
            7.0,
            hdr_bg,
        );
        surface.draw_line(
            1.0,
            FOLDER_HEADER_H as f32,
            w - 1.0,
            FOLDER_HEADER_H as f32,
            1.0,
            divider_col,
        );
        surface.stroke_round_rect(0.75, 0.75, w - 1.5, h - 1.5, 7.0, 1.5, main_border);
    }

    // 标题栏强调竖条与文字
    surface.fill_round_rect(13.0, 12.0, 3.5, 14.0, 1.8, accent);
    let header_text = if icon_count == 0 {
        title.to_string()
    } else {
        format!("{title} ({icon_count})")
    };
    surface.draw_text(
        22.0,
        9.0,
        (w - 22.0 - FOLDER_TOGGLE_W as f32 - 6.0).max(20.0),
        22.0,
        &header_text,
        13.5,
        true,
        false,
        Align::Near,
        Align::Center,
        hdr_text_col,
    );

    // 右侧卷起/展开按钮
    let btn_x = (w - FOLDER_TOGGLE_W as f32 + 2.0).max(26.0);
    surface.fill_round_rect(btn_x, 8.0, 24.0, 22.0, 5.0, btn_bg);
    let chevron = if cfg.collapsed { "▸" } else { "▾" };
    surface.draw_text(
        btn_x,
        7.0,
        24.0,
        24.0,
        chevron,
        13.0,
        true,
        false,
        Align::Center,
        Align::Center,
        hdr_sub_col,
    );

    // 展开且未锁定时绘制 8px 边缘缩放热区与右下角握把
    if !cfg.collapsed && !cfg.locked {
        let hit_border = 0x0200_0000;
        let m = 8.0;
        // 左边
        surface.fill_round_rect(
            0.0,
            FOLDER_HEADER_H as f32,
            m,
            (h - FOLDER_HEADER_H as f32).max(0.0),
            0.0,
            hit_border,
        );
        // 右边
        surface.fill_round_rect(
            (w - m).max(0.0),
            FOLDER_HEADER_H as f32,
            m,
            (h - FOLDER_HEADER_H as f32).max(0.0),
            0.0,
            hit_border,
        );
        // 底边
        surface.fill_round_rect(0.0, (h - m).max(0.0), w, m, 0.0, hit_border);
        // 右下角缩放握把（16x16 热区 + 视觉斜线）
        surface.fill_round_rect(
            (w - 16.0).max(0.0),
            (h - 16.0).max(0.0),
            16.0,
            16.0,
            0.0,
            hit_border,
        );
        surface.draw_line(w - 13.0, h - 5.0, w - 5.0, h - 13.0, 1.5, main_border);
        surface.draw_line(w - 9.0, h - 5.0, w - 5.0, h - 9.0, 1.5, main_border);
    }
}

/// 绘制壁纸层半透明圆角卡片底板（位于壁纸之上、原生桌面图标之下，从标题栏下沿开始无缝衔接）。
pub fn draw_folder_backdrop(surface: &mut Surface, cfg: &WidgetConfig) {
    let w = cfg.w as f32;
    let h = effective_height(cfg) as f32;
    surface.clear();
    if cfg.collapsed || w < 16.0 || h <= FOLDER_HEADER_H as f32 {
        return;
    }
    // 底板透明度只跟随 opacity，与普通卡片（opacity × 238）保持一致，
    // 否则整卡的观感由壁纸主导，bg_color 换什么色都看不出来。
    let fill_alpha = ((cfg.opacity.clamp(0.15, 1.0) * 240.0).round() as u32).clamp(64, 244);
    let bg_rgb = if cfg.bg_color != 0 {
        cfg.bg_color & 0x00FF_FFFF
    } else {
        0x00F4_F7FB
    };
    let fill_color = (fill_alpha << 24) | bg_rgb;
    let body_y = FOLDER_HEADER_H as f32;
    let body_h = (h - body_y - 0.75).max(0.0);
    surface.fill_bottom_round_rect(0.75, body_y, w - 1.5, body_h, 7.0, fill_color);
}

/// 绘制完整小部件卡片（支持自定义底色、标题栏色与单条贴合描边）。
pub fn draw(surface: &mut Surface, cfg: &WidgetConfig, state: &mut WidgetState) {
    if cfg.kind == WidgetKind::Folder {
        draw_folder_frame(surface, cfg, 0);
        return;
    }
    let w = cfg.w as f32;
    let h = effective_height(cfg) as f32;
    let bg_alpha = (cfg.opacity.clamp(0.15, 1.0) * 238.0).round() as u32;
    let bg_rgb = if cfg.bg_color != 0 {
        cfg.bg_color & 0x00FF_FFFF
    } else {
        0x00F8_FAFC
    };
    let bg_color = (bg_alpha << 24) | bg_rgb;
    let (border_color, border_w) = if cfg.border_color != 0 {
        (0xEC00_0000 | (cfg.border_color & 0x00FF_FFFF), 1.5)
    } else {
        let border_alpha = ((cfg.opacity.clamp(0.15, 1.0) * 44.0).round() as u32).clamp(24, 60);
        ((border_alpha << 24) | 0x000F_172A, 1.0)
    };

    surface.clear();
    let radius = 7.0;
    surface.fill_round_rect(0.75, 0.75, w - 1.5, h - 1.5, radius, bg_color);

    match cfg.kind {
        WidgetKind::Note => draw_note(surface, cfg),
        WidgetKind::Folder => {}
        WidgetKind::Dirs => draw_dirs(surface, cfg, state),
        WidgetKind::Clock => draw_clock(surface, cfg),
        WidgetKind::AnalogClock => draw_analog_clock(surface, cfg),
        WidgetKind::Calendar => draw_calendar(surface, cfg),
        WidgetKind::Monitor => draw_monitor(surface, cfg, state),
        WidgetKind::Todo => draw_todo(surface, cfg),
        WidgetKind::Weather => draw_weather(surface, cfg),
    }

    // 最后描单条外框，确保与顶部标题栏及底色边缘严丝合缝
    surface.stroke_round_rect(0.75, 0.75, w - 1.5, h - 1.5, radius, border_w, border_color);
}

/// 待办条目点击命中检测（返回被点击的条目索引）。
pub fn todo_hit_test(cfg: &WidgetConfig, px: i32, py: i32) -> Option<usize> {
    if cfg.kind != WidgetKind::Todo || cfg.collapsed || px < 8 || px > cfg.w - 8 || py < 38 {
        return None;
    }
    let row_h = 24;
    let idx = ((py - 38) / row_h) as usize;
    let max_rows = ((cfg.h - 46) / row_h).max(0) as usize;
    if idx < max_rows && idx < cfg.items.len() {
        Some(idx)
    } else {
        None
    }
}

// ---------------------------------------------------------------- 记事本

fn draw_note(surface: &mut Surface, cfg: &WidgetConfig) {
    let w = cfg.w as f32;
    let h = cfg.h as f32;
    let accent = cfg.accent | 0xFF00_0000;
    let title = if cfg.title.trim().is_empty() {
        "记事本"
    } else {
        cfg.title.as_str()
    };

    let (text_primary, _, text_muted, _) = body_text_colors(cfg);

    // 顶部标题栏（支持自定义标题栏颜色）+ 强调色竖条
    let (hdr_text_col, hdr_muted_col, divider_col) = if cfg.header_color != 0 {
        let (hdr_bg, tc, sc, _, dc) = header_colors(cfg, 236);
        surface.fill_top_round_rect(0.75, 0.75, w - 1.5, 35.75, 7.0, hdr_bg);
        (tc, sc, dc)
    } else {
        (text_primary, text_muted, DIVIDER_LIGHT)
    };
    surface.fill_round_rect(14.0, 12.0, 4.0, 15.0, 2.0, accent);
    surface.draw_text(
        24.0,
        10.0,
        w - 94.0,
        20.0,
        title,
        13.5,
        true,
        false,
        Align::Near,
        Align::Center,
        hdr_text_col,
    );
    surface.draw_text(
        w - 72.0,
        10.0,
        58.0,
        20.0,
        "双击编辑",
        10.5,
        false,
        false,
        Align::Far,
        Align::Center,
        hdr_muted_col,
    );
    surface.draw_line(1.0, 36.5, w - 1.0, 36.5, 1.0, divider_col);

    let body = if cfg.note.is_empty() {
        "双击此处或右键“编辑内容”开始记录..."
    } else {
        cfg.note.as_str()
    };
    let body_color = if cfg.note.is_empty() {
        text_muted
    } else {
        text_primary
    };
    surface.draw_text_wrapped(
        14.0,
        44.0,
        (w - 28.0).max(20.0),
        (h - 56.0).max(20.0),
        body,
        13.5,
        false,
        Align::Near,
        Align::Near,
        body_color,
    );
}

// ---------------------------------------------------------------- 数字时钟

fn draw_clock(surface: &mut Surface, cfg: &WidgetConfig) {
    let st = unsafe { GetLocalTime() };
    let w = cfg.w as f32;
    let accent = cfg.accent | 0xFF00_0000;
    let (text_primary, text_secondary, _, _) = body_text_colors(cfg);

    let hm = format!("{:02}:{:02}", st.wHour, st.wMinute);
    let sec = format!(":{:02}", st.wSecond);
    let date = format!(
        "{}年{}月{}日  周{}",
        st.wYear,
        st.wMonth,
        st.wDay,
        WEEKDAYS[st.wDayOfWeek as usize % 7]
    );

    surface.draw_text(
        14.0,
        10.0,
        w - 84.0,
        52.0,
        &hm,
        42.0,
        true,
        false,
        Align::Far,
        Align::Center,
        text_primary,
    );
    surface.draw_text(
        w - 72.0,
        22.0,
        58.0,
        36.0,
        &sec,
        22.0,
        true,
        false,
        Align::Near,
        Align::Center,
        accent,
    );
    surface.draw_text(
        12.0,
        62.0,
        w - 24.0,
        24.0,
        &date,
        13.5,
        false,
        false,
        Align::Center,
        Align::Center,
        text_secondary,
    );
}

// ---------------------------------------------------------------- 模拟时钟

fn draw_analog_clock(surface: &mut Surface, cfg: &WidgetConfig) {
    let st = unsafe { GetLocalTime() };
    let cx = cfg.w as f32 * 0.5;
    let cy = cfg.h as f32 * 0.5;
    let r = (cfg.w.min(cfg.h) as f32 * 0.5 - 12.0).max(16.0);
    let accent = cfg.accent | 0xFF00_0000;
    let (text_primary, _, text_muted, _) = body_text_colors(cfg);

    surface.stroke_circle(cx, cy, r, 1.5, (text_muted & 0x00FF_FFFF) | 0x4000_0000);

    for i in 0..12 {
        let deg = i as f32 * 30.0;
        let major = i % 3 == 0;
        let outer = r - 4.0;
        let inner = if major { r - 13.0 } else { r - 8.5 };
        let rad = deg.to_radians();
        let x1 = cx + outer * rad.sin();
        let y1 = cy - outer * rad.cos();
        let x2 = cx + inner * rad.sin();
        let y2 = cy - inner * rad.cos();
        let color = if major { accent } else { text_muted };
        surface.draw_line(x1, y1, x2, y2, if major { 2.4 } else { 1.3 }, color);
    }

    let hour_deg = ((st.wHour % 12) as f32 + st.wMinute as f32 / 60.0) * 30.0;
    let min_deg = st.wMinute as f32 * 6.0 + st.wSecond as f32 * 0.1;
    let sec_deg = st.wSecond as f32 * 6.0;

    draw_hand(surface, cx, cy, hour_deg, r * 0.50, 4.2, text_primary);
    draw_hand(surface, cx, cy, min_deg, r * 0.72, 2.8, text_primary);
    draw_hand(surface, cx, cy, sec_deg, r * 0.80, 1.6, accent);

    surface.fill_circle(cx, cy, 4.0, accent);
    surface.fill_circle(cx, cy, 1.8, text_primary);
}

fn draw_hand(surface: &mut Surface, cx: f32, cy: f32, deg: f32, len: f32, width: f32, color: u32) {
    let rad = deg.to_radians();
    let x = cx + len * rad.sin();
    let y = cy - len * rad.cos();
    surface.draw_line(cx, cy, x, y, width, color);
}

// ---------------------------------------------------------------- 日历

fn draw_calendar(surface: &mut Surface, cfg: &WidgetConfig) {
    let st = unsafe { GetLocalTime() };
    let year = st.wYear;
    let month = st.wMonth;
    let today = st.wDay as usize;
    // 正确推算本月 1 号是星期几（0 = 周日）
    let first_weekday = (st.wDayOfWeek as usize + 7 - ((today.saturating_sub(1)) % 7)) % 7;

    let days = days_in_month(year, month) as usize;
    let pad_x = 12.0;
    let col_w = (cfg.w as f32 - pad_x * 2.0) / 7.0;
    let grid_top = 60.0;
    let row_h = (cfg.h as f32 - grid_top - 10.0) / 6.0;
    let accent = cfg.accent | 0xFF00_0000;
    let (text_primary, _, text_muted, _) = body_text_colors(cfg);

    // 标题
    surface.draw_text(
        pad_x,
        10.0,
        cfg.w as f32 - pad_x * 2.0,
        26.0,
        &format!("{year}年 {month}月"),
        16.0,
        true,
        false,
        Align::Center,
        Align::Center,
        text_primary,
    );

    // 星期表头
    for (i, name) in WEEKDAYS.iter().enumerate() {
        let color = if i == 0 || i == 6 {
            accent
        } else {
            text_muted
        };
        surface.draw_text(
            pad_x + i as f32 * col_w,
            36.0,
            col_w,
            20.0,
            name,
            12.0,
            true,
            false,
            Align::Center,
            Align::Center,
            color,
        );
    }

    // 日期网格
    for day in 1..=days {
        let idx = first_weekday + day - 1;
        let col = idx % 7;
        let row = idx / 7;
        let rx = pad_x + col as f32 * col_w;
        let ry = grid_top + row as f32 * row_h;

        if day == today {
            surface.fill_round_rect(
                rx + 3.0,
                ry + 2.0,
                col_w - 6.0,
                row_h - 4.0,
                7.0,
                accent,
            );
            surface.draw_text(
                rx,
                ry,
                col_w,
                row_h,
                &day.to_string(),
                13.0,
                true,
                false,
                Align::Center,
                Align::Center,
                0xFFFF_FFFF,
            );
        } else {
            surface.draw_text(
                rx,
                ry,
                col_w,
                row_h,
                &day.to_string(),
                13.0,
                false,
                false,
                Align::Center,
                Align::Center,
                text_primary,
            );
        }
    }
}

fn days_in_month(year: u16, month: u16) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

// ---------------------------------------------------------------- 系统监控

fn draw_monitor(surface: &mut Surface, cfg: &WidgetConfig, state: &mut WidgetState) {
    let (mem_used_gb, mem_total_gb, mem_pct, cpu_pct, cores, uptime_h) = sample_system(state);
    let w = cfg.w as f32;
    let accent = cfg.accent | 0xFF00_0000;
    let (text_primary, text_secondary, text_muted, track_bg) = body_text_colors(cfg);

    // 标题
    surface.draw_text(
        16.0,
        10.0,
        w - 32.0,
        22.0,
        "系统监控",
        13.5,
        true,
        false,
        Align::Near,
        Align::Center,
        text_secondary,
    );

    // CPU 行 + 进度条
    surface.draw_text(
        16.0,
        38.0,
        100.0,
        20.0,
        "CPU",
        13.0,
        false,
        false,
        Align::Near,
        Align::Center,
        text_primary,
    );
    surface.draw_text(
        w - 96.0,
        38.0,
        80.0,
        20.0,
        &format!("{cpu_pct}%"),
        13.0,
        true,
        false,
        Align::Far,
        Align::Center,
        accent,
    );
    let bar_w = w - 32.0;
    surface.fill_round_rect(16.0, 61.0, bar_w, 7.0, 3.5, track_bg);
    let cpu_fill = (bar_w * (cpu_pct.min(100) as f32 / 100.0)).max(4.0);
    surface.fill_round_rect(16.0, 61.0, cpu_fill, 7.0, 3.5, accent);

    // 内存行 + 进度条
    surface.draw_text(
        16.0,
        80.0,
        100.0,
        20.0,
        "内存",
        13.0,
        false,
        false,
        Align::Near,
        Align::Center,
        text_primary,
    );
    surface.draw_text(
        w - 156.0,
        80.0,
        140.0,
        20.0,
        &format!("{mem_used_gb:.1}/{mem_total_gb:.0} GB ({mem_pct}%)"),
        12.5,
        true,
        false,
        Align::Far,
        Align::Center,
        accent,
    );
    surface.fill_round_rect(16.0, 103.0, bar_w, 7.0, 3.5, track_bg);
    let mem_fill = (bar_w * (mem_pct.min(100) as f32 / 100.0)).max(4.0);
    surface.fill_round_rect(16.0, 103.0, mem_fill, 7.0, 3.5, accent);

    // 底部信息
    surface.draw_text(
        16.0,
        cfg.h as f32 - 30.0,
        w - 32.0,
        20.0,
        &format!("{cores} 核 · 已运行 {uptime_h} 小时"),
        11.5,
        false,
        false,
        Align::Near,
        Align::Center,
        text_muted,
    );
}

fn sample_system(state: &mut WidgetState) -> (f64, f64, u64, u32, u32, u64) {
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        let _ = GlobalMemoryStatusEx(&mut mem);
    }
    let gb = (1024.0 * 1024.0 * 1024.0) as f64;
    let mem_total = mem.ullTotalPhys as f64 / gb;
    let mem_used = mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys) as f64 / gb;

    let mut si = SYSTEM_INFO::default();
    unsafe {
        GetSystemInfo(&mut si);
    }
    let cores = si.dwNumberOfProcessors;

    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        let _ = GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user));
    }
    let idle = ft_value(&idle);
    let kernel = ft_value(&kernel);
    let user = ft_value(&user);

    let cpu_pct = match state {
        WidgetState::Monitor {
            last_idle,
            last_kernel,
            last_user,
        } => {
            let d_idle = idle.saturating_sub(*last_idle);
            let d_total = kernel.saturating_sub(*last_kernel) + user.saturating_sub(*last_user);
            *last_idle = idle;
            *last_kernel = kernel;
            *last_user = user;
            if d_total == 0 {
                0
            } else {
                (((d_total - d_idle.min(d_total)) as f64 / d_total as f64) * 100.0).round() as u32
            }
        }
        _ => {
            *state = WidgetState::Monitor {
                last_idle: idle,
                last_kernel: kernel,
                last_user: user,
            };
            0
        }
    };

    let uptime_h = unsafe { GetTickCount64() } / 3_600_000;
    (
        mem_used,
        mem_total,
        mem.dwMemoryLoad as u64,
        cpu_pct,
        cores,
        uptime_h,
    )
}

fn ft_value(f: &FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

// ---------------------------------------------------------------- 待办事项

fn draw_todo(surface: &mut Surface, cfg: &WidgetConfig) {
    let w = cfg.w as f32;
    let h = effective_height(cfg) as f32;
    let accent = cfg.accent | 0xFF00_0000;
    let (text_primary, text_secondary, text_muted, soft_btn) = body_text_colors(cfg);
    let title = if cfg.title.trim().is_empty() {
        "待办事项"
    } else {
        cfg.title.as_str()
    };

    let (hdr_text_col, hdr_muted_col, btn_bg, divider_col) = if cfg.header_color != 0 {
        let (hdr_bg, tc, sc, bb, dc) = header_colors(cfg, 236);
        if cfg.collapsed {
            surface.fill_round_rect(0.75, 0.75, w - 1.5, h - 1.5, 7.0, hdr_bg);
        } else {
            surface.fill_top_round_rect(
                0.75,
                0.75,
                w - 1.5,
                FOLDER_HEADER_H as f32 - 0.75,
                7.0,
                hdr_bg,
            );
        }
        (tc, sc, bb, dc)
    } else {
        (text_primary, text_secondary, soft_btn, DIVIDER_LIGHT)
    };
    surface.fill_round_rect(14.0, 12.0, 4.0, 15.0, 2.0, accent);
    let title_right_pad = if cfg.collapsed {
        FOLDER_TOGGLE_W as f32 + 8.0
    } else {
        FOLDER_TOGGLE_W as f32 + 66.0
    };
    surface.draw_text(
        24.0,
        10.0,
        (w - 24.0 - title_right_pad).max(24.0),
        20.0,
        title,
        13.5,
        true,
        false,
        Align::Near,
        Align::Center,
        hdr_text_col,
    );
    if !cfg.collapsed {
        surface.draw_text(
            w - FOLDER_TOGGLE_W as f32 - 58.0,
            10.0,
            56.0,
            20.0,
            "双击编辑",
            10.5,
            false,
            false,
            Align::Far,
            Align::Center,
            hdr_muted_col,
        );
    }

    // 右侧折叠 / 展开按钮
    let btn_x = (w - FOLDER_TOGGLE_W as f32 + 2.0).max(26.0);
    surface.fill_round_rect(btn_x, 8.0, 24.0, 22.0, 5.0, btn_bg);
    surface.draw_text(
        btn_x,
        7.0,
        24.0,
        23.0,
        if cfg.collapsed { "▸" } else { "▾" },
        12.0,
        true,
        false,
        Align::Center,
        Align::Center,
        hdr_muted_col,
    );

    if cfg.collapsed {
        return;
    }

    surface.draw_line(
        1.0,
        FOLDER_HEADER_H as f32,
        w - 1.0,
        FOLDER_HEADER_H as f32,
        1.0,
        divider_col,
    );

    let row_h = 24.0;
    let max_rows = ((cfg.h - 46) / 24).max(0) as usize;
    for (i, item) in cfg.items.iter().enumerate().take(max_rows) {
        let top = 38.0 + i as f32 * row_h;
        let cy = top + row_h * 0.5;
        let is_done = cfg.done.get(i).copied().unwrap_or(false);

        if is_done {
            surface.fill_circle(22.0, cy, 4.5, accent);
        } else {
            surface.stroke_circle(22.0, cy, 4.5, 1.5, accent);
        }

        surface.draw_text(
            34.0,
            top,
            (w - 48.0).max(16.0),
            row_h,
            item,
            13.5,
            false,
            is_done,
            Align::Near,
            Align::Center,
            if is_done { text_muted } else { text_primary },
        );
    }

    if cfg.items.is_empty() {
        surface.draw_text(
            16.0,
            52.0,
            (w - 32.0).max(16.0),
            24.0,
            "双击或右键“编辑待办事项”添加",
            12.5,
            false,
            false,
            Align::Near,
            Align::Center,
            text_muted,
        );
    }

    // 右下角缩放握把（未锁定时）
    if !cfg.locked {
        let grip = (text_muted & 0x00FF_FFFF) | 0x7000_0000;
        surface.draw_line(w - 13.0, h - 5.0, w - 5.0, h - 13.0, 1.3, grip);
        surface.draw_line(w - 9.0, h - 5.0, w - 5.0, h - 9.0, 1.3, grip);
    }
}

// ---------------------------------------------------------------- 天气

fn draw_weather(surface: &mut Surface, cfg: &WidgetConfig) {
    let w = cfg.w as f32;
    let accent = cfg.accent | 0xFF00_0000;
    let (text_primary, text_secondary, _, _) = body_text_colors(cfg);
    let cache = crate::widget::weather::cache();

    let (place, temp, desc) = match cache {
        Some(c) => (c.place, c.temp, c.desc),
        None => ("本地天气".to_string(), "--°C".to_string(), "正在获取…".to_string()),
    };

    surface.draw_text(
        16.0,
        12.0,
        w - 32.0,
        22.0,
        &place,
        13.5,
        true,
        false,
        Align::Near,
        Align::Center,
        accent,
    );
    surface.draw_text(
        16.0,
        36.0,
        w - 32.0,
        46.0,
        &temp,
        34.0,
        true,
        false,
        Align::Near,
        Align::Center,
        text_primary,
    );
    surface.draw_text(
        16.0,
        86.0,
        w - 32.0,
        24.0,
        &desc,
        13.0,
        false,
        false,
        Align::Near,
        Align::Center,
        text_secondary,
    );
}

// ---------------------------------------------------------------- 文件夹（单目录内容视图，支持图标/列表切换）

pub const DIRS_HEADER_H: i32 = 38;
const DIRS_CONTENT_TOP: f32 = 44.0;
const DIRS_LIST_ROW_H: f32 = 30.0;
const DIRS_GRID_CELL_W: f32 = 76.0;
const DIRS_GRID_CELL_H: f32 = 74.0;

fn scan_directory_entries(dir: &str) -> Vec<DirEntryInfo> {
    let mut out = Vec::new();
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return out;
    }
    let Ok(rd) = std::fs::read_dir(trimmed) else {
        return out;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.eq_ignore_ascii_case("desktop.ini") || name.eq_ignore_ascii_case("thumbs.db") {
            continue;
        }
        let path = entry.path();
        let is_dir = entry
            .file_type()
            .map(|ft| ft.is_dir())
            .unwrap_or_else(|_| path.is_dir());
        let ext = if is_dir {
            String::new()
        } else {
            path.extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_uppercase())
                .unwrap_or_default()
        };
        out.push(DirEntryInfo {
            name,
            path: path.to_string_lossy().into_owned(),
            is_dir,
            ext,
        });
    }
    out.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

fn ensure_dir_browse(cfg: &WidgetConfig, state: &mut WidgetState, force: bool) {
    let root = cfg.note.trim().to_string();
    let need_init = match state {
        WidgetState::DirBrowse { root_dir, .. } => *root_dir != root,
        _ => true,
    };
    if need_init {
        let entries = scan_directory_entries(&root);
        *state = WidgetState::DirBrowse {
            root_dir: root.clone(),
            current_dir: root,
            entries,
            scroll: 0,
            last_scan: Instant::now(),
        };
        return;
    }
    if let WidgetState::DirBrowse {
        current_dir,
        entries,
        last_scan,
        ..
    } = state
    {
        if force || last_scan.elapsed() >= Duration::from_secs(5) {
            *entries = scan_directory_entries(current_dir);
            *last_scan = Instant::now();
        }
    }
}

/// 强制刷新文件夹小工具当前目录缓存。
pub fn dir_refresh(cfg: &WidgetConfig, state: &mut WidgetState) {
    ensure_dir_browse(cfg, state, true);
}

/// 返回上一级目录（不超过绑定的根目录）。
pub fn dir_go_up(state: &mut WidgetState) -> bool {
    if let WidgetState::DirBrowse {
        root_dir,
        current_dir,
        entries,
        scroll,
        last_scan,
    } = state
    {
        if current_dir == root_dir {
            return false;
        }
        if let Some(parent) = Path::new(current_dir.as_str()).parent() {
            let next = parent.to_string_lossy().into_owned();
            *entries = scan_directory_entries(&next);
            *current_dir = next;
            *scroll = 0;
            *last_scan = Instant::now();
            return true;
        }
    }
    false
}

/// 获取当前正在浏览的目录路径。
pub fn dir_current_path(cfg: &WidgetConfig, state: &WidgetState) -> String {
    if let WidgetState::DirBrowse { current_dir, .. } = state {
        if !current_dir.is_empty() {
            return current_dir.clone();
        }
    }
    cfg.note.trim().to_string()
}

fn dir_grid_metrics(w: i32, h: i32) -> (usize, f32, usize) {
    let inner_w = (w as f32 - 16.0).max(DIRS_GRID_CELL_W);
    let cols = (inner_w / DIRS_GRID_CELL_W).floor().max(1.0) as usize;
    let cell_w = inner_w / cols as f32;
    let visible_rows = ((h as f32 - DIRS_CONTENT_TOP - 8.0) / DIRS_GRID_CELL_H)
        .floor()
        .max(1.0) as usize;
    (cols, cell_w, visible_rows)
}

fn dir_list_visible_rows(h: i32) -> usize {
    ((h as f32 - DIRS_CONTENT_TOP - 8.0) / DIRS_LIST_ROW_H)
        .floor()
        .max(1.0) as usize
}

/// 鼠标滚轮滚动文件夹内容。
pub fn dir_scroll(cfg: &WidgetConfig, state: &mut WidgetState, delta_lines: i32) -> bool {
    if cfg.kind != WidgetKind::Dirs {
        return false;
    }
    let WidgetState::DirBrowse {
        entries, scroll, ..
    } = state
    else {
        return false;
    };
    let (total_rows, visible_rows) = match cfg.dir_view {
        DirViewMode::List => (entries.len(), dir_list_visible_rows(cfg.h)),
        DirViewMode::Grid => {
            let (cols, _, vis) = dir_grid_metrics(cfg.w, cfg.h);
            ((entries.len() + cols - 1) / cols, vis)
        }
    };
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let next = if delta_lines < 0 {
        scroll.saturating_sub((-delta_lines) as usize)
    } else {
        scroll.saturating_add(delta_lines as usize).min(max_scroll)
    };
    if next != *scroll {
        *scroll = next;
        true
    } else {
        false
    }
}

/// 判断是否点中顶栏左侧 `←` 返回上级按钮。
pub fn dirs_back_btn_hit(cfg: &WidgetConfig, state: &WidgetState, cx: i32, cy: i32) -> bool {
    if cfg.kind != WidgetKind::Dirs || cy < 5 || cy > DIRS_HEADER_H - 4 || cx < 6 || cx > 34 {
        return false;
    }
    matches!(
        state,
        WidgetState::DirBrowse {
            root_dir,
            current_dir,
            ..
        } if current_dir != root_dir
    )
}

/// 判断是否点中顶栏「图标 / 列表」视图切换按钮。
pub fn dirs_view_btn_hit(cfg: &WidgetConfig, cx: i32, cy: i32) -> bool {
    cfg.kind == WidgetKind::Dirs
        && cy >= 5
        && cy <= DIRS_HEADER_H - 4
        && cx >= cfg.w - 91
        && cx <= cfg.w - 65
}

/// 判断是否点中顶栏右侧「在资源管理器中打开」按钮。
pub fn dirs_open_btn_hit(cfg: &WidgetConfig, cx: i32, cy: i32) -> bool {
    cfg.kind == WidgetKind::Dirs
        && cy >= 5
        && cy <= DIRS_HEADER_H - 4
        && cx >= cfg.w - 63
        && cx <= cfg.w - 37
}

/// 判断鼠标点击命中了文件夹内的哪一个条目（兼容列表与图标视图）。
pub fn dirs_hit_test(
    cfg: &WidgetConfig,
    state: &WidgetState,
    cx: i32,
    cy: i32,
) -> Option<DirEntryInfo> {
    if cfg.kind != WidgetKind::Dirs
        || cfg.collapsed
        || cx < 8
        || cx > cfg.w - 8
        || (cy as f32) < DIRS_CONTENT_TOP
    {
        return None;
    }
    let WidgetState::DirBrowse {
        entries, scroll, ..
    } = state
    else {
        return None;
    };
    let idx = match cfg.dir_view {
        DirViewMode::List => {
            let row = ((cy as f32 - DIRS_CONTENT_TOP) / DIRS_LIST_ROW_H).floor() as isize;
            if row < 0 || (row as usize) >= dir_list_visible_rows(cfg.h) {
                return None;
            }
            scroll + row as usize
        }
        DirViewMode::Grid => {
            let (cols, cell_w, visible_rows) = dir_grid_metrics(cfg.w, cfg.h);
            let col = ((cx as f32 - 8.0) / cell_w).floor() as isize;
            let row = ((cy as f32 - DIRS_CONTENT_TOP) / DIRS_GRID_CELL_H).floor() as isize;
            if col < 0 || (col as usize) >= cols || row < 0 || (row as usize) >= visible_rows {
                return None;
            }
            (scroll + row as usize) * cols + col as usize
        }
    };
    entries.get(idx).cloned()
}

fn file_badge_color(ext: &str) -> u32 {
    match ext {
        "PNG" | "JPG" | "JPEG" | "BMP" | "WEBP" | "GIF" | "ICO" => 0xFF0EA5E9,
        "MP4" | "MKV" | "MOV" | "WEBM" | "AVI" | "MP3" | "WAV" => 0xFF8B5CF6,
        "PDF" => 0xFFEF4444,
        "DOC" | "DOCX" | "TXT" | "MD" | "LOG" => 0xFF2563EB,
        "XLS" | "XLSX" | "CSV" => 0xFF10B981,
        "ZIP" | "RAR" | "7Z" | "TAR" | "GZ" => 0xFFD97706,
        "EXE" | "BAT" | "CMD" | "PS1" | "MSI" | "LNK" => 0xFF475569,
        _ => 0xFF64748B,
    }
}

fn draw_folder_glyph(surface: &mut Surface, x: f32, y: f32, scale: f32) {
    surface.fill_round_rect(x, y, 10.0 * scale, 4.5 * scale, 1.5 * scale, 0xFFD9_7706);
    surface.fill_round_rect(
        x,
        y + 2.8 * scale,
        22.0 * scale,
        15.0 * scale,
        2.6 * scale,
        0xFFF5_9E0B,
    );
    surface.fill_round_rect(
        x + 1.5 * scale,
        y + 6.2 * scale,
        19.0 * scale,
        10.0 * scale,
        1.8 * scale,
        0xFFFB_BF24,
    );
}

fn draw_file_glyph(surface: &mut Surface, x: f32, y: f32, scale: f32, ext: &str) {
    let fw = 17.0 * scale;
    let fh = 21.0 * scale;
    let badge = file_badge_color(ext);
    surface.fill_round_rect(x, y, fw, fh, 2.5 * scale, 0xFFFF_FFFF);
    surface.stroke_round_rect(x, y, fw, fh, 2.5 * scale, 1.0, 0x380F_172A);
    // 底部/中下部类型色条
    let bar_h = 6.5 * scale;
    surface.fill_round_rect(
        x + 1.5 * scale,
        y + fh - bar_h - 2.0 * scale,
        fw - 3.0 * scale,
        bar_h,
        1.6 * scale,
        badge,
    );
    if scale >= 1.2 && !ext.is_empty() {
        let short_ext: String = ext.chars().take(4).collect();
        surface.draw_text(
            x + 1.0,
            y + fh - bar_h - 2.5 * scale,
            fw - 2.0,
            bar_h + 1.0,
            &short_ext,
            7.5,
            true,
            false,
            Align::Center,
            Align::Center,
            0xFFFF_FFFF,
        );
    } else {
        surface.draw_line(
            x + 3.5 * scale,
            y + 5.0 * scale,
            x + fw - 4.0 * scale,
            y + 5.0 * scale,
            1.2,
            0x440F_172A,
        );
        surface.draw_line(
            x + 3.5 * scale,
            y + 8.5 * scale,
            x + fw - 6.0 * scale,
            y + 8.5 * scale,
            1.2,
            0x330F_172A,
        );
    }
}

fn draw_dirs(surface: &mut Surface, cfg: &WidgetConfig, state: &mut WidgetState) {
    ensure_dir_browse(cfg, state, false);

    let w = cfg.w as f32;
    let h = effective_height(cfg) as f32;
    let accent = cfg.accent | 0xFF00_0000;
    let (text_primary, _, text_muted, zebra_fill) = body_text_colors(cfg);

    // 标题栏底色（无缝顶圆角贴合外框；卷起时整条圆角）
    let hdr_alpha = ((cfg.opacity.clamp(0.2, 1.0) * 140.0 + 110.0).round() as u32).clamp(165, 244);
    let (hdr_bg, hdr_text_col, hdr_sub_col, btn_bg, divider_col) = header_colors(cfg, hdr_alpha);
    if cfg.collapsed {
        surface.fill_round_rect(0.75, 0.75, w - 1.5, h - 1.5, 7.0, hdr_bg);
    } else {
        surface.fill_top_round_rect(0.75, 0.75, w - 1.5, DIRS_HEADER_H as f32 - 0.75, 7.0, hdr_bg);
        surface.draw_line(
            1.0,
            DIRS_HEADER_H as f32,
            w - 1.0,
            DIRS_HEADER_H as f32,
            1.0,
            divider_col,
        );
    }

    let (in_sub, display_title, entry_count, entries_snapshot, scroll_pos) = match state {
        WidgetState::DirBrowse {
            root_dir,
            current_dir,
            entries,
            scroll,
            ..
        } => {
            let in_sub = current_dir != root_dir;
            let name = if in_sub {
                Path::new(current_dir.as_str())
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(current_dir.as_str())
                    .to_string()
            } else if !cfg.title.trim().is_empty() {
                cfg.title.clone()
            } else {
                Path::new(root_dir.as_str())
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("文件夹")
                    .to_string()
            };
            (in_sub, name, entries.len(), entries.clone(), *scroll)
        }
        _ => (false, "文件夹".to_string(), 0, Vec::new(), 0),
    };

    // 左侧：子目录时显示 ← 返回按钮，否则显示强调竖条
    let title_x = if in_sub {
        surface.fill_round_rect(8.0, 8.0, 24.0, 22.0, 5.0, btn_bg);
        surface.draw_text(
            8.0,
            7.0,
            24.0,
            23.0,
            "←",
            13.0,
            true,
            false,
            Align::Center,
            Align::Center,
            hdr_text_col,
        );
        38.0
    } else {
        surface.fill_round_rect(13.0, 12.0, 3.5, 14.0, 1.8, accent);
        22.0
    };

    let hdr_text = if entry_count == 0 {
        display_title
    } else {
        format!("{display_title} ({entry_count})")
    };
    surface.draw_text(
        title_x,
        9.0,
        (w - title_x - 98.0).max(20.0),
        22.0,
        &hdr_text,
        13.0,
        true,
        false,
        Align::Near,
        Align::Center,
        hdr_text_col,
    );

    // 右侧按钮 1：视图切换（图标网格 / 列表）
    let view_x = (w - 90.0).max(24.0);
    surface.fill_round_rect(view_x, 8.0, 24.0, 22.0, 5.0, btn_bg);
    match cfg.dir_view {
        DirViewMode::Grid => {
            // 当前为图标视图，按钮绘三条横线提示可切为列表
            for row in 0..3 {
                let ly = 14.0 + row as f32 * 4.5;
                surface.draw_line(view_x + 6.0, ly, view_x + 18.0, ly, 1.5, hdr_sub_col);
            }
        }
        DirViewMode::List => {
            // 当前为列表视图，按钮绘 2x2 小方格提示可切为图标
            for r in 0..2 {
                for c in 0..2 {
                    surface.fill_round_rect(
                        view_x + 6.5 + c as f32 * 6.5,
                        13.0 + r as f32 * 6.0,
                        4.5,
                        4.5,
                        1.0,
                        hdr_sub_col,
                    );
                }
            }
        }
    }

    // 右侧按钮 2：在资源管理器中打开
    let open_x = (w - 62.0).max(24.0);
    surface.fill_round_rect(open_x, 8.0, 24.0, 22.0, 5.0, btn_bg);
    surface.draw_text(
        open_x,
        7.0,
        24.0,
        23.0,
        "↗",
        13.0,
        true,
        false,
        Align::Center,
        Align::Center,
        hdr_sub_col,
    );

    // 右侧按钮 3：折叠 / 展开
    let collapse_x = (w - FOLDER_TOGGLE_W as f32 + 2.0).max(26.0);
    surface.fill_round_rect(collapse_x, 8.0, 24.0, 22.0, 5.0, btn_bg);
    surface.draw_text(
        collapse_x,
        7.0,
        24.0,
        23.0,
        if cfg.collapsed { "▸" } else { "▾" },
        12.0,
        true,
        false,
        Align::Center,
        Align::Center,
        hdr_sub_col,
    );

    if cfg.collapsed {
        return;
    }

    if cfg.note.trim().is_empty() {
        surface.draw_text(
            14.0,
            DIRS_CONTENT_TOP + 24.0,
            (w - 28.0).max(20.0),
            44.0,
            "右键「选择文件夹…」\n绑定要展示的目录",
            12.0,
            false,
            false,
            Align::Center,
            Align::Center,
            text_muted,
        );
        return;
    }

    if entries_snapshot.is_empty() {
        surface.draw_text(
            14.0,
            DIRS_CONTENT_TOP + 24.0,
            (w - 28.0).max(20.0),
            36.0,
            "文件夹为空",
            12.0,
            false,
            false,
            Align::Center,
            Align::Center,
            text_muted,
        );
        return;
    }

    let (total_rows, visible_rows) = match cfg.dir_view {
        DirViewMode::List => {
            let vis = dir_list_visible_rows(cfg.h);
            let max_scroll = entries_snapshot.len().saturating_sub(vis);
            let start = scroll_pos.min(max_scroll);
            for (i, item) in entries_snapshot.iter().skip(start).take(vis).enumerate() {
                let ry = DIRS_CONTENT_TOP + i as f32 * DIRS_LIST_ROW_H;
                if i % 2 == 0 {
                    surface.fill_round_rect(
                        8.0,
                        ry + 1.0,
                        (w - 18.0).max(16.0),
                        DIRS_LIST_ROW_H - 3.0,
                        5.0,
                        zebra_fill,
                    );
                }
                if item.is_dir {
                    draw_folder_glyph(surface, 14.0, ry + 6.5, 0.85);
                } else {
                    draw_file_glyph(surface, 16.0, ry + 5.0, 0.9, &item.ext);
                }
                let right_w = if item.is_dir { 22.0 } else { 44.0 };
                surface.draw_text(
                    38.0,
                    ry + 1.0,
                    (w - 46.0 - right_w).max(24.0),
                    DIRS_LIST_ROW_H - 2.0,
                    &item.name,
                    12.5,
                    item.is_dir,
                    false,
                    Align::Near,
                    Align::Center,
                    text_primary,
                );
                let tail = if item.is_dir { "›" } else { item.ext.as_str() };
                if !tail.is_empty() {
                    surface.draw_text(
                        w - right_w - 12.0,
                        ry + 1.0,
                        right_w,
                        DIRS_LIST_ROW_H - 2.0,
                        tail,
                        if item.is_dir { 14.0 } else { 9.5 },
                        false,
                        false,
                        Align::Far,
                        Align::Center,
                        text_muted,
                    );
                }
            }
            (entries_snapshot.len(), vis)
        }
        DirViewMode::Grid => {
            let (cols, cell_w, vis) = dir_grid_metrics(cfg.w, cfg.h);
            let total_rows = (entries_snapshot.len() + cols - 1) / cols;
            let max_scroll = total_rows.saturating_sub(vis);
            let start_row = scroll_pos.min(max_scroll);
            let start_idx = start_row * cols;
            let max_items = vis * cols;
            for (i, item) in entries_snapshot
                .iter()
                .skip(start_idx)
                .take(max_items)
                .enumerate()
            {
                let col = i % cols;
                let row = i / cols;
                let cx = 8.0 + col as f32 * cell_w;
                let cy = DIRS_CONTENT_TOP + row as f32 * DIRS_GRID_CELL_H;

                if item.is_dir {
                    let gw = 22.0 * 1.45;
                    draw_folder_glyph(surface, cx + (cell_w - gw) * 0.5, cy + 10.0, 1.45);
                } else {
                    let gw = 17.0 * 1.4;
                    draw_file_glyph(surface, cx + (cell_w - gw) * 0.5, cy + 6.0, 1.4, &item.ext);
                }
                surface.draw_text(
                    cx + 3.0,
                    cy + 40.0,
                    (cell_w - 6.0).max(16.0),
                    28.0,
                    &item.name,
                    11.0,
                    false,
                    false,
                    Align::Center,
                    Align::Near,
                    text_primary,
                );
            }
            (total_rows, vis)
        }
    };

    // 内容超出可见高度时在右侧绘细滚动条指示
    if total_rows > visible_rows {
        let track_h = (h - DIRS_CONTENT_TOP - 12.0).max(16.0);
        let thumb_h = (track_h * (visible_rows as f32 / total_rows as f32)).max(18.0);
        let max_scroll = total_rows - visible_rows;
        let ratio = (scroll_pos.min(max_scroll) as f32) / (max_scroll.max(1) as f32);
        let thumb_y = DIRS_CONTENT_TOP + (track_h - thumb_h) * ratio;
        surface.fill_round_rect(
            w - 5.5,
            thumb_y,
            3.0,
            thumb_h,
            1.5,
            (text_muted & 0x00FF_FFFF) | 0x6000_0000,
        );
    }

    // 右下角缩放握把（未锁定时）
    if !cfg.locked {
        let grip = (text_muted & 0x00FF_FFFF) | 0x7000_0000;
        surface.draw_line(w - 13.0, h - 5.0, w - 5.0, h - 13.0, 1.3, grip);
        surface.draw_line(w - 9.0, h - 5.0, w - 5.0, h - 9.0, 1.3, grip);
    }
}
