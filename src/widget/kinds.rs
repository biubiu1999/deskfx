//! 各类桌面小部件的 GDI+ 抗锯齿绘制逻辑。

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemInfo, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows::Win32::System::Threading::GetSystemTimes;

use crate::config::{WidgetConfig, WidgetKind};
use crate::widget::surface::{Align, Surface};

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
}

const WEEKDAYS: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];

const TEXT_PRIMARY: u32 = 0xF2FFFFFF;
const TEXT_SECONDARY: u32 = 0xA8DCE4F0;
const TEXT_MUTED: u32 = 0x70DCE4F0;

/// 图标分类盒标题栏高度与网格尺寸常量。
pub const FOLDER_HEADER_H: i32 = 38;
const FOLDER_PAD_X: i32 = 12;
const FOLDER_TOP_Y: i32 = 44;
const FOLDER_CELL_W: i32 = 78;
const FOLDER_CELL_H: i32 = 74;

/// 计算部件当前的实际显示高度（图标分类盒折叠时仅显示标题栏）。
pub fn effective_height(cfg: &WidgetConfig) -> i32 {
    if cfg.kind == WidgetKind::Folder && cfg.collapsed {
        FOLDER_HEADER_H
    } else {
        cfg.h.max(38)
    }
}

/// 绘制完整小部件卡片（背景 + 细描边 + 内容）。
pub fn draw(surface: &mut Surface, cfg: &WidgetConfig, state: &mut WidgetState) {
    let w = cfg.w as f32;
    let h = effective_height(cfg) as f32;
    let bg_alpha = (cfg.opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
    let bg_color = (bg_alpha << 24) | 0x0014_161E;
    let border_alpha = ((cfg.opacity.clamp(0.0, 1.0) * 60.0).round() as u32).clamp(18, 70);
    let border_color = (border_alpha << 24) | 0x00FF_FFFF;

    surface.clear();
    // 深色半透明圆角卡片 + 细腻高光描边
    let radius = if h <= 42.0 { 12.0 } else { 16.0 };
    surface.fill_round_rect(1.0, 1.0, w - 2.0, h - 2.0, radius, bg_color);
    surface.stroke_round_rect(1.0, 1.0, w - 2.0, h - 2.0, radius, 1.0, border_color);

    match cfg.kind {
        WidgetKind::Note => draw_note(surface, cfg),
        WidgetKind::Folder => draw_folder(surface, cfg),
        WidgetKind::Clock => draw_clock(surface, cfg),
        WidgetKind::AnalogClock => draw_analog_clock(surface, cfg),
        WidgetKind::Calendar => draw_calendar(surface, cfg),
        WidgetKind::Monitor => draw_monitor(surface, cfg, state),
        WidgetKind::Todo => draw_todo(surface, cfg),
        WidgetKind::Weather => draw_weather(surface, cfg),
    }
}

/// 图标分类盒：点击标题栏右侧折叠按钮命中检测。
pub fn folder_toggle_hit_test(cfg: &WidgetConfig, px: i32, py: i32) -> bool {
    cfg.kind == WidgetKind::Folder && py >= 0 && py <= FOLDER_HEADER_H && px >= cfg.w - 44
}

/// 图标分类盒：命中指定坐标处的图标索引。
pub fn folder_item_hit_test(cfg: &WidgetConfig, px: i32, py: i32) -> Option<usize> {
    if cfg.kind != WidgetKind::Folder || cfg.collapsed || py < FOLDER_TOP_Y {
        return None;
    }
    let avail_w = (cfg.w - FOLDER_PAD_X * 2).max(FOLDER_CELL_W);
    let cols = (avail_w / FOLDER_CELL_W).max(1);
    let rel_x = px - FOLDER_PAD_X;
    let rel_y = py - FOLDER_TOP_Y;
    if rel_x < 0 || rel_y < 0 {
        return None;
    }
    let col = rel_x / FOLDER_CELL_W;
    let row = rel_y / FOLDER_CELL_H;
    if col >= cols {
        return None;
    }
    let idx = (row * cols + col) as usize;
    if idx < cfg.items.len() {
        Some(idx)
    } else {
        None
    }
}

/// 待办条目点击命中检测（返回被点击的条目索引）。
pub fn todo_hit_test(cfg: &WidgetConfig, px: i32, py: i32) -> Option<usize> {
    if cfg.kind != WidgetKind::Todo || px < 8 || px > cfg.w - 8 || py < 38 {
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

    // 顶部标题栏 + 强调色竖条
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
        TEXT_PRIMARY,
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
        TEXT_MUTED,
    );
    surface.draw_line(14.0, 36.0, w - 14.0, 36.0, 1.0, 0x24FFFFFF);

    let body = if cfg.note.is_empty() {
        "双击此处或右键“编辑内容”开始记录..."
    } else {
        cfg.note.as_str()
    };
    let body_color = if cfg.note.is_empty() {
        TEXT_MUTED
    } else {
        TEXT_PRIMARY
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

// ---------------------------------------------------------------- 图标分类盒

fn display_item_name(path: &str) -> String {
    let p = std::path::Path::new(path);
    let raw = p
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string());
    let lower = raw.to_ascii_lowercase();
    if lower.ends_with(".lnk") || lower.ends_with(".url") {
        raw[..raw.len() - 4].to_string()
    } else {
        raw
    }
}

fn draw_folder(surface: &mut Surface, cfg: &WidgetConfig) {
    let w = cfg.w as f32;
    let h = effective_height(cfg) as f32;
    let accent = cfg.accent | 0xFF00_0000;
    let title = if cfg.title.trim().is_empty() {
        "图标分类"
    } else {
        cfg.title.as_str()
    };

    // 标题栏
    surface.fill_round_rect(14.0, 12.0, 4.0, 15.0, 2.0, accent);
    let header_text = if cfg.items.is_empty() {
        title.to_string()
    } else {
        format!("{title} ({})", cfg.items.len())
    };
    surface.draw_text(
        24.0,
        9.0,
        w - 72.0,
        22.0,
        &header_text,
        13.5,
        true,
        false,
        Align::Near,
        Align::Center,
        TEXT_PRIMARY,
    );

    // 右侧折叠/展开按钮
    let toggle_glyph = if cfg.collapsed { "▸" } else { "▾" };
    surface.draw_text(
        w - 38.0,
        8.0,
        24.0,
        22.0,
        toggle_glyph,
        14.0,
        true,
        false,
        Align::Center,
        Align::Center,
        TEXT_SECONDARY,
    );

    if cfg.collapsed {
        return;
    }

    surface.draw_line(14.0, 38.0, w - 14.0, 38.0, 1.0, 0x24FFFFFF);

    if cfg.items.is_empty() {
        surface.draw_text_wrapped(
            18.0,
            56.0,
            (w - 36.0).max(20.0),
            (h - 72.0).max(40.0),
            "把桌面图标、快捷方式或文件夹拖到这里\n或右键选择“添加文件/快捷方式...”",
            12.5,
            false,
            Align::Center,
            Align::Center,
            TEXT_MUTED,
        );
        return;
    }

    let avail_w = (cfg.w - FOLDER_PAD_X * 2).max(FOLDER_CELL_W);
    let cols = (avail_w / FOLDER_CELL_W).max(1);
    let avail_h = (cfg.h - FOLDER_TOP_Y - 8).max(FOLDER_CELL_H);
    let max_rows = (avail_h / FOLDER_CELL_H).max(1);
    let max_items = (cols * max_rows) as usize;

    for (idx, path) in cfg.items.iter().take(max_items).enumerate() {
        let col = (idx as i32) % cols;
        let row = (idx as i32) / cols;
        let cx = (FOLDER_PAD_X + col * FOLDER_CELL_W) as f32;
        let cy = (FOLDER_TOP_Y + row * FOLDER_CELL_H) as f32;

        // 图标居中绘制（36x36）
        let icon_size = 36.0;
        let icon_x = cx + (FOLDER_CELL_W as f32 - icon_size) * 0.5;
        let icon_y = cy + 4.0;
        if !surface.draw_file_icon(path, icon_x, icon_y, icon_size) {
            surface.fill_round_rect(icon_x, icon_y, icon_size, icon_size, 8.0, 0x44FFFFFF);
        }

        // 文件名（最多两行居中）
        let name = display_item_name(path);
        surface.draw_text_wrapped(
            cx + 2.0,
            cy + 43.0,
            FOLDER_CELL_W as f32 - 4.0,
            28.0,
            &name,
            11.0,
            false,
            Align::Center,
            Align::Near,
            TEXT_PRIMARY,
        );
    }
}

// ---------------------------------------------------------------- 数字时钟

fn draw_clock(surface: &mut Surface, cfg: &WidgetConfig) {
    let st = unsafe { GetLocalTime() };
    let w = cfg.w as f32;
    let accent = cfg.accent | 0xFF00_0000;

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
        TEXT_PRIMARY,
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
        TEXT_SECONDARY,
    );
}

// ---------------------------------------------------------------- 模拟时钟

fn draw_analog_clock(surface: &mut Surface, cfg: &WidgetConfig) {
    let st = unsafe { GetLocalTime() };
    let cx = cfg.w as f32 * 0.5;
    let cy = cfg.h as f32 * 0.5;
    let r = (cfg.w.min(cfg.h) as f32 * 0.5 - 12.0).max(16.0);
    let accent = cfg.accent | 0xFF00_0000;

    surface.stroke_circle(cx, cy, r, 1.5, 0x40FF_FFFF);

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
        let color = if major { accent } else { 0x78FF_FFFF };
        surface.draw_line(x1, y1, x2, y2, if major { 2.4 } else { 1.3 }, color);
    }

    let hour_deg = ((st.wHour % 12) as f32 + st.wMinute as f32 / 60.0) * 30.0;
    let min_deg = st.wMinute as f32 * 6.0 + st.wSecond as f32 * 0.1;
    let sec_deg = st.wSecond as f32 * 6.0;

    draw_hand(surface, cx, cy, hour_deg, r * 0.50, 4.2, TEXT_PRIMARY);
    draw_hand(surface, cx, cy, min_deg, r * 0.72, 2.8, TEXT_PRIMARY);
    draw_hand(surface, cx, cy, sec_deg, r * 0.80, 1.6, accent);

    surface.fill_circle(cx, cy, 4.0, accent);
    surface.fill_circle(cx, cy, 1.8, TEXT_PRIMARY);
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
        TEXT_PRIMARY,
    );

    // 星期表头
    for (i, name) in WEEKDAYS.iter().enumerate() {
        let color = if i == 0 || i == 6 {
            accent
        } else {
            TEXT_MUTED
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
                TEXT_PRIMARY,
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
    let track_bg = 0x28FF_FFFF;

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
        TEXT_SECONDARY,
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
        TEXT_PRIMARY,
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
        TEXT_PRIMARY,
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
        TEXT_MUTED,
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

// ---------------------------------------------------------------- 待办清单

fn draw_todo(surface: &mut Surface, cfg: &WidgetConfig) {
    let w = cfg.w as f32;
    let accent = cfg.accent | 0xFF00_0000;

    surface.draw_text(
        16.0,
        10.0,
        w - 32.0,
        22.0,
        "待办清单（点击可勾选）",
        13.5,
        true,
        false,
        Align::Near,
        Align::Center,
        TEXT_SECONDARY,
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
            w - 48.0,
            row_h,
            item,
            13.5,
            false,
            is_done,
            Align::Near,
            Align::Center,
            if is_done { TEXT_MUTED } else { TEXT_PRIMARY },
        );
    }

    if cfg.items.is_empty() {
        surface.draw_text(
            16.0,
            52.0,
            w - 32.0,
            24.0,
            "暂无待办，可在设置面板添加",
            12.5,
            false,
            false,
            Align::Near,
            Align::Center,
            TEXT_MUTED,
        );
    }
}

// ---------------------------------------------------------------- 天气

fn draw_weather(surface: &mut Surface, cfg: &WidgetConfig) {
    let w = cfg.w as f32;
    let accent = cfg.accent | 0xFF00_0000;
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
        TEXT_PRIMARY,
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
        TEXT_SECONDARY,
    );
}
