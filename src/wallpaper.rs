//! 动态壁纸层。
//!
//! 职责：
//! 1. 将壁纸窗口作为子窗口嵌入桌面图标层（`SHELLDLL_DefView`）之下的 `WorkerW`；
//! 2. 在独立线程中运行 D3D11 渲染循环，支持多显示器独立壁纸/按屏适配与跨屏拼接；
//! 3. 支持视频 / 静态图 / 纯色与 Fill/Fit/Stretch 缩放，以及鼠标滑过互动特效；
//! 4. 轻量省电：静态图与纯色在无鼠标特效动画时休眠；视频按显示器检测全屏/最大化遮挡自动暂停。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, CS_HREDRAW,
    CS_VREDRAW, HTTRANSPARENT, SWP_NOACTIVATE, SWP_NOZORDER, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_NCHITTEST, WNDCLASSW,
};

use crate::config::{
    MonitorWallpaperConfig, MouseEffectConfig, MouseEffectKind, WallpaperConfig, WallpaperMode,
};
use crate::logger::{log_error, log_info};
use crate::media::image::{DecodedImage, WicFactory};
use crate::media::video::{StopFlag, VideoDecoder};
use crate::render::d3d::{FrameData, MouseEffectUniform, Renderer, MAX_EFFECT_POINTS};
use crate::win::{
    client_origin, cursor_pos, enumerate_monitors, find_desktop_host,
    is_foreground_occluding_desktop, is_monitor_occluded, virtual_screen_rect_from_monitors, wide,
    MonitorInfo,
};

/// 壁纸窗口类名。
const WALLPAPER_CLASS: &str = "DeskFXWallpaperWindow";

/// 渲染线程共享状态（受条件变量驱动）。
struct SharedWallpaper {
    config: WallpaperConfig,
    pause_when_fullscreen: bool,
    generation: u64,
}

/// 壁纸层控制器。
pub struct WallpaperLayer {
    hwnd: Mutex<usize>,
    stop: StopFlag,
    state: Arc<(Mutex<SharedWallpaper>, Condvar)>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    embedded: Arc<AtomicBool>,
}

unsafe extern "system" fn wallpaper_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // 鼠标穿透：点击落回桌面图标与桌面本身
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

impl WallpaperLayer {
    /// 创建壁纸层并嵌入桌面图标层之下。
    pub fn new(config: WallpaperConfig, pause_when_fullscreen: bool) -> Result<Self, String> {
        let host = find_desktop_host().ok_or("未能定位桌面宿主窗口")?;
        log_info(&format!(
            "桌面宿主: icons={:?} wallpaper={:?}",
            host.icons_worker.0, host.wallpaper_worker.0
        ));

        unsafe {
            let class_name_w = wide(WALLPAPER_CLASS);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wallpaper_wnd_proc),
                hInstance: crate::win::module_instance(),
                lpszClassName: PCWSTR(class_name_w.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);
        }

        let monitors = enumerate_monitors();
        let (vx, vy, vw, vh) = virtual_screen_rect_from_monitors(&monitors);
        let host_worker = host.wallpaper_worker;
        let (ox, oy) = client_origin(host_worker);
        let cx = vx - ox;
        let cy = vy - oy;

        let hwnd = unsafe {
            let cls = wide(WALLPAPER_CLASS);
            CreateWindowExW(
                WINDOW_EX_STYLE(0x0800_0000), // WS_EX_NOACTIVATE
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0x4000_0000 | 0x1000_0000), // WS_CHILD | WS_VISIBLE
                cx,
                cy,
                vw,
                vh,
                host_worker,
                None,
                crate::win::module_instance(),
                None,
            )
            .map_err(|e| format!("创建壁纸窗口失败: {e:?}"))?
        };

        log_info(&format!(
            "壁纸窗口已创建: hwnd={:?} 位置=({},{}) 尺寸={}x{} 显示器数量={}",
            hwnd.0,
            cx,
            cy,
            vw,
            vh,
            monitors.len()
        ));

        let embedded = Arc::new(AtomicBool::new(true));
        let stop = StopFlag::new();
        let state = Arc::new((
            Mutex::new(SharedWallpaper {
                config,
                pause_when_fullscreen,
                generation: 1,
            }),
            Condvar::new(),
        ));

        let thread_state = state.clone();
        let thread_stop = stop.clone();
        let thread_embedded = embedded.clone();
        let hwnd_raw = hwnd.0 as usize;
        let host_raw = host_worker.0 as usize;

        let thread = std::thread::Builder::new()
            .name("deskfx-wallpaper".to_string())
            .spawn(move || {
                let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
                let host = HWND(host_raw as *mut std::ffi::c_void);
                render_loop(hwnd, host, thread_state, thread_stop, thread_embedded);
            })
            .map_err(|e| format!("启动渲染线程失败: {e}"))?;

        Ok(Self {
            hwnd: Mutex::new(hwnd.0 as usize),
            stop,
            state,
            thread: Mutex::new(Some(thread)),
            embedded,
        })
    }

    /// 热更新壁纸配置（立即唤醒渲染线程生效）。
    pub fn apply(&self, config: WallpaperConfig, pause_when_fullscreen: bool) {
        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            guard.config = config;
            guard.pause_when_fullscreen = pause_when_fullscreen;
            guard.generation = guard.generation.wrapping_add(1);
        }
        cvar.notify_all();
    }

    pub fn is_embedded(&self) -> bool {
        self.embedded.load(Ordering::Relaxed)
    }

    /// 停止渲染线程并销毁壁纸窗口。
    pub fn shutdown(&self) {
        self.stop.stop();
        self.state.1.notify_all();
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
        let hwnd = HWND(*self.hwnd.lock().unwrap() as *mut std::ffi::c_void);
        if !hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            *self.hwnd.lock().unwrap() = 0;
        }
    }
}

impl Drop for WallpaperLayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 缓存的视频帧（支持多屏共享同一视频与高帧率鼠标特效合成）。
struct CachedVideo {
    decoder: VideoDecoder,
    y: Vec<u8>,
    uv: Vec<u8>,
    width: u32,
    height: u32,
    has_frame: bool,
    frame_duration: Duration,
    next_due: Instant,
}

impl CachedVideo {
    fn open(path: &str) -> Result<Self, String> {
        let decoder = VideoDecoder::open(path)?;
        let frame_duration = decoder.native_frame_duration();
        Ok(Self {
            decoder,
            y: Vec::new(),
            uv: Vec::new(),
            width: 0,
            height: 0,
            has_frame: false,
            frame_duration,
            next_due: Instant::now(),
        })
    }

    fn effective_interval(&self, fps_cap: u32, speed: f32) -> Duration {
        let spd = speed.clamp(0.1, 4.0) as f64;
        let natural = Duration::from_secs_f64((self.frame_duration.as_secs_f64() / spd).clamp(0.004, 2.0));
        let cap = Duration::from_secs_f64(1.0 / (fps_cap.clamp(1, 120) as f64));
        natural.max(cap)
    }

    fn decode_if_due(&mut self, path: &str, fps_cap: u32, speed: f32) -> (bool, Duration) {
        let now = Instant::now();
        if self.has_frame && now < self.next_due {
            return (false, self.next_due - now);
        }
        if let Some(frame) = self.decoder.decode_next() {
            self.y.clear();
            self.y.extend_from_slice(frame.y);
            self.uv.clear();
            self.uv.extend_from_slice(frame.uv);
            self.width = frame.width;
            self.height = frame.height;
            self.frame_duration = frame.duration;
            self.has_frame = true;
            let next_int = self.effective_interval(fps_cap, speed);
            let target = self.next_due + next_int;
            self.next_due = if target + next_int < now {
                now + next_int
            } else {
                target
            };
            return (true, self.next_due.saturating_duration_since(Instant::now()));
        }
        // 片尾优先无缝寻址回片头，失败再重新打开
        if self.decoder.rewind().is_err() {
            if let Ok(d) = VideoDecoder::open(path) {
                self.decoder = d;
            }
        }
        if let Some(frame) = self.decoder.decode_next() {
            self.y.clear();
            self.y.extend_from_slice(frame.y);
            self.uv.clear();
            self.uv.extend_from_slice(frame.uv);
            self.width = frame.width;
            self.height = frame.height;
            self.frame_duration = frame.duration;
            self.has_frame = true;
            let next_int = self.effective_interval(fps_cap, speed);
            self.next_due = Instant::now() + next_int;
            return (true, next_int);
        }
        (false, Duration::from_millis(200))
    }
}

/// 单个绘制目标（按屏独立模式每屏一个，跨屏拼接模式全局一个）。
struct RenderTargetSlot {
    dst: (i32, i32, u32, u32),
    source: MonitorWallpaperConfig,
    occluded: bool,
}

/// 鼠标滑过特效粒子/涟漪节点。
#[derive(Clone, Copy)]
struct EffectNode {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    age: f32,
    lifetime: f32,
    size: f32,
}

/// 鼠标滑过互动特效状态机。
struct MouseEffectState {
    nodes: Vec<EffectNode>,
    last_cursor: Option<(i32, i32)>,
    last_spawn_pos: (f32, f32),
    last_spawn_time: Instant,
    last_tick: Instant,
    rng: u32,
    had_nodes_last_frame: bool,
}

impl MouseEffectState {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            nodes: Vec::with_capacity(MAX_EFFECT_POINTS),
            last_cursor: None,
            last_spawn_pos: (-9999.0, -9999.0),
            last_spawn_time: now,
            last_tick: now,
            rng: 0x1357_9BDF,
            had_nodes_last_frame: false,
        }
    }

    fn next_rand(&mut self) -> f32 {
        // 轻量 xorshift32
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x as f32) / (u32::MAX as f32)
    }

    fn clear(&mut self) {
        self.nodes.clear();
        self.last_cursor = None;
    }

    /// 推进特效动画并根据鼠标移动生成新特效点。返回是否需要重绘当前帧。
    fn update(
        &mut self,
        effect: &MouseEffectConfig,
        vx: i32,
        vy: i32,
        all_occluded: bool,
    ) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.1);
        self.last_tick = now;

        if !effect.enabled {
            let need_clear = !self.nodes.is_empty() || self.had_nodes_last_frame;
            self.nodes.clear();
            self.had_nodes_last_frame = false;
            return need_clear;
        }

        // 推进已有特效节点
        for n in &mut self.nodes {
            n.age += dt / n.lifetime;
            n.x += n.vx * dt;
            n.y += n.vy * dt;
            // 轻微阻尼，使星尘飘散更柔和
            n.vx *= 1.0 - (1.8 * dt).min(0.5);
            n.vy *= 1.0 - (1.8 * dt).min(0.5);
        }
        self.nodes.retain(|n| n.age < 1.0);

        // 读取鼠标位置并按距离阈值生成新节点
        if !all_occluded {
            if let Some((px, py)) = cursor_pos() {
                let moved = self.last_cursor.map_or(false, |prev| prev != (px, py));
                self.last_cursor = Some((px, py));
                if moved {
                    let lx = (px - vx) as f32;
                    let ly = (py - vy) as f32;
                    let dx = lx - self.last_spawn_pos.0;
                    let dy = ly - self.last_spawn_pos.1;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let since_spawn = now.duration_since(self.last_spawn_time);

                    match effect.kind {
                        MouseEffectKind::Ripple => {
                            if dist >= 34.0 || (dist >= 10.0 && since_spawn >= Duration::from_millis(85))
                            {
                                let r = 95.0 + self.next_rand() * 35.0;
                                self.push_node(EffectNode {
                                    x: lx,
                                    y: ly,
                                    vx: 0.0,
                                    vy: 0.0,
                                    age: 0.0,
                                    lifetime: 0.85,
                                    size: r,
                                });
                                self.last_spawn_pos = (lx, ly);
                                self.last_spawn_time = now;
                            }
                        }
                        MouseEffectKind::Glow => {
                            if dist >= 8.0 {
                                self.push_node(EffectNode {
                                    x: lx,
                                    y: ly,
                                    vx: 0.0,
                                    vy: 0.0,
                                    age: 0.0,
                                    lifetime: 0.50,
                                    size: 46.0,
                                });
                                self.last_spawn_pos = (lx, ly);
                                self.last_spawn_time = now;
                            }
                        }
                        MouseEffectKind::Sparkle => {
                            if dist >= 12.0 {
                                for _ in 0..2 {
                                    let angle = self.next_rand() * std::f32::consts::TAU;
                                    let speed = 22.0 + self.next_rand() * 58.0;
                                    let size = 6.0 + self.next_rand() * 7.0;
                                    let life = 0.60 + self.next_rand() * 0.45;
                                    let jx = (self.next_rand() - 0.5) * 10.0;
                                    let jy = (self.next_rand() - 0.5) * 10.0;
                                    self.push_node(EffectNode {
                                        x: lx + jx,
                                        y: ly + jy,
                                        vx: angle.cos() * speed,
                                        vy: angle.sin() * speed - 12.0,
                                        age: 0.0,
                                        lifetime: life,
                                        size,
                                    });
                                }
                                self.last_spawn_pos = (lx, ly);
                                self.last_spawn_time = now;
                            }
                        }
                    }
                }
            }
        }

        let has_now = !self.nodes.is_empty();
        let dirty = has_now || self.had_nodes_last_frame;
        self.had_nodes_last_frame = has_now;
        dirty
    }

    fn push_node(&mut self, node: EffectNode) {
        if self.nodes.len() >= MAX_EFFECT_POINTS {
            self.nodes.remove(0);
        }
        self.nodes.push(node);
    }

    fn is_active(&self) -> bool {
        !self.nodes.is_empty()
    }

    fn to_uniform(&self, effect: &MouseEffectConfig, vw: u32, vh: u32) -> MouseEffectUniform {
        let mut u = MouseEffectUniform {
            resolution: [vw as f32, vh as f32],
            effect_kind: match effect.kind {
                MouseEffectKind::Ripple => 0,
                MouseEffectKind::Glow => 1,
                MouseEffectKind::Sparkle => 2,
            },
            point_count: self.nodes.len().min(MAX_EFFECT_POINTS) as u32,
            base_color: [
                ((effect.color >> 16) & 0xFF) as f32 / 255.0,
                ((effect.color >> 8) & 0xFF) as f32 / 255.0,
                (effect.color & 0xFF) as f32 / 255.0,
                effect.intensity.clamp(0.1, 2.0),
            ],
            pts: [[0.0; 4]; MAX_EFFECT_POINTS],
        };
        for (i, n) in self.nodes.iter().take(MAX_EFFECT_POINTS).enumerate() {
            u.pts[i] = [n.x, n.y, n.age, n.size];
        }
        u
    }
}

/// 渲染线程主体：多屏独立适配 + 共享视频解码 + 鼠标滑过特效 + 省电休眠。
fn render_loop(
    hwnd: HWND,
    host_worker: HWND,
    state: Arc<(Mutex<SharedWallpaper>, Condvar)>,
    stop: StopFlag,
    embedded: Arc<AtomicBool>,
) {
    let mut monitors: Vec<MonitorInfo> = enumerate_monitors();
    let (mut cur_vx, mut cur_vy, mut cur_vw, mut cur_vh) =
        virtual_screen_rect_from_monitors(&monitors);

    let mut renderer = match Renderer::new(hwnd, cur_vw as u32, cur_vh as u32) {
        Ok(r) => r,
        Err(e) => {
            log_error(&format!("创建 D3D 渲染器失败: {e}"));
            embedded.store(false, Ordering::Relaxed);
            return;
        }
    };

    let mut video_cache: HashMap<String, CachedVideo> = HashMap::new();
    let mut image_cache: HashMap<String, DecodedImage> = HashMap::new();
    let mut failed_paths: HashSet<String> = HashSet::new();
    let mut wic: Option<WicFactory> = None;
    let mut mouse_fx = MouseEffectState::new();

    let mut last_drawn_gen: u64 = 0;
    let mut last_mon_check = Instant::now();
    let mut last_occlude_check = Instant::now();
    let mut cached_occlusions: Vec<bool> = vec![false; monitors.len()];
    let mut cached_global_occluded = false;

    while !stop.is_stopped() {
        let (cfg, pause_when_fs, gen) = {
            let guard = state.0.lock().unwrap();
            (guard.config.clone(), guard.pause_when_fullscreen, guard.generation)
        };

        let config_changed = last_drawn_gen != gen;
        if config_changed {
            failed_paths.clear();
            if !cfg.mouse_effect.enabled {
                mouse_fx.clear();
            }
        }

        // 定期检查显示器拓扑/分辨率变化（每 2 秒）
        let mut layout_changed = false;
        if last_mon_check.elapsed() >= Duration::from_secs(2) {
            last_mon_check = Instant::now();
            let new_monitors = enumerate_monitors();
            let (vx, vy, vw, vh) = virtual_screen_rect_from_monitors(&new_monitors);
            if new_monitors != monitors || (vx, vy, vw, vh) != (cur_vx, cur_vy, cur_vw, cur_vh) {
                monitors = new_monitors;
                cached_occlusions.resize(monitors.len(), false);
                cur_vx = vx;
                cur_vy = vy;
                cur_vw = vw;
                cur_vh = vh;
                let (ox, oy) = client_origin(host_worker);
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        HWND(std::ptr::null_mut()),
                        vx - ox,
                        vy - oy,
                        vw,
                        vh,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
                renderer.resize(vw as u32, vh as u32);
                layout_changed = true;
            }
        }

        // 定期检测全屏/最大化应用遮挡（每 400ms）
        if last_occlude_check.elapsed() >= Duration::from_millis(400) || layout_changed || config_changed
        {
            last_occlude_check = Instant::now();
            if pause_when_fs {
                cached_global_occluded = is_foreground_occluding_desktop();
                for (i, m) in monitors.iter().enumerate() {
                    if i < cached_occlusions.len() {
                        cached_occlusions[i] = is_monitor_occluded(m.rect);
                    }
                }
            } else {
                cached_global_occluded = false;
                for o in &mut cached_occlusions {
                    *o = false;
                }
            }
        }

        // 组装本帧渲染目标（per_monitor=true 时每块屏幕独立适配，避免跨屏平铺）
        let mut slots: Vec<RenderTargetSlot> = Vec::with_capacity(monitors.len().max(1));
        if cfg.per_monitor {
            for (i, m) in monitors.iter().enumerate() {
                let dst = (
                    m.rect.left - cur_vx,
                    m.rect.top - cur_vy,
                    m.width() as u32,
                    m.height() as u32,
                );
                let source = cfg.effective_for_monitor(&m.device);
                let occluded = cached_occlusions.get(i).copied().unwrap_or(false);
                slots.push(RenderTargetSlot {
                    dst,
                    source,
                    occluded,
                });
            }
        } else {
            slots.push(RenderTargetSlot {
                dst: (0, 0, cur_vw as u32, cur_vh as u32),
                source: cfg.default_source(),
                occluded: cached_global_occluded,
            });
        }

        // 收集当前引用的视频/图片路径，释放不再使用的媒体缓存
        let mut needed_videos: HashMap<String, (u32, f32, bool)> = HashMap::new();
        let mut needed_images: HashSet<String> = HashSet::new();
        for s in &slots {
            match s.source.mode {
                WallpaperMode::Video if !s.source.path.is_empty() => {
                    let active = !s.source.paused && !s.occluded;
                    let entry = needed_videos
                        .entry(s.source.path.clone())
                        .or_insert((s.source.fps, s.source.speed, false));
                    entry.0 = entry.0.max(s.source.fps);
                    entry.1 = entry.1.max(s.source.speed);
                    entry.2 |= active;
                }
                WallpaperMode::Image if !s.source.path.is_empty() => {
                    needed_images.insert(s.source.path.clone());
                }
                _ => {}
            }
        }
        video_cache.retain(|k, _| needed_videos.contains_key(k));
        image_cache.retain(|k, _| needed_images.contains(k));

        // 按需打开新视频与新图片
        for path in needed_videos.keys() {
            if !video_cache.contains_key(path) && !failed_paths.contains(path) {
                match CachedVideo::open(path) {
                    Ok(v) => {
                        log_info(&format!("已加载视频壁纸: {path}"));
                        video_cache.insert(path.clone(), v);
                    }
                    Err(e) => {
                        log_error(&format!("加载视频失败 ({path}): {e}"));
                        failed_paths.insert(path.clone());
                    }
                }
            }
        }
        for path in &needed_images {
            if !image_cache.contains_key(path) && !failed_paths.contains(path) {
                if wic.is_none() {
                    wic = WicFactory::new().ok();
                }
                if let Some(w) = wic.as_ref() {
                    match w.decode(path) {
                        Ok(img) => {
                            log_info(&format!("已加载图片壁纸: {path}"));
                            image_cache.insert(path.clone(), img);
                        }
                        Err(e) => {
                            log_error(&format!("加载图片失败 ({path}): {e}"));
                            failed_paths.insert(path.clone());
                        }
                    }
                }
            }
        }

        let frame_start = Instant::now();

        // 推进活跃视频解码（按原生帧时长 / 播放倍速控速，同一路径多屏共享）
        let mut any_video_updated = false;
        let mut min_video_wait: Option<Duration> = None;
        for (path, &(fps, speed, active)) in &needed_videos {
            if active {
                if let Some(cv) = video_cache.get_mut(path) {
                    let (updated, wait) = cv.decode_if_due(path, fps, speed);
                    if updated {
                        any_video_updated = true;
                    }
                    min_video_wait = Some(match min_video_wait {
                        Some(prev) => prev.min(wait),
                        None => wait,
                    });
                }
            }
        }

        // 更新鼠标滑过特效（若所有屏幕均为 Web 交互壁纸，由 WebView2 自行渲染，D3D11 不再空转）
        let all_web = !slots.is_empty() && slots.iter().all(|s| s.source.mode == WallpaperMode::Web);
        let all_occluded = all_web || (!slots.is_empty() && slots.iter().all(|s| s.occluded));
        let fx_dirty = if all_web {
            false
        } else {
            mouse_fx.update(&cfg.mouse_effect, cur_vx, cur_vy, all_occluded)
        };

        let should_render = config_changed || layout_changed || any_video_updated || fx_dirty;
        if should_render && renderer.begin_frame().is_ok() {
            for s in &slots {
                match s.source.mode {
                    WallpaperMode::Solid | WallpaperMode::Web => {
                        renderer.draw_solid_region(s.source.color, s.dst);
                    }
                    WallpaperMode::Image => {
                        if let Some(img) = image_cache.get(&s.source.path) {
                            let _ = renderer.draw_region(
                                &FrameData::Bgra {
                                    pixels: &img.pixels,
                                    width: img.width,
                                    height: img.height,
                                },
                                s.source.scale,
                                s.dst,
                            );
                        } else {
                            renderer.draw_solid_region(s.source.color, s.dst);
                        }
                    }
                    WallpaperMode::Video => {
                        if let Some(cv) = video_cache.get(&s.source.path) {
                            if cv.has_frame {
                                let _ = renderer.draw_region(
                                    &FrameData::Nv12 {
                                        y: &cv.y,
                                        uv: &cv.uv,
                                        width: cv.width,
                                        height: cv.height,
                                    },
                                    s.source.scale,
                                    s.dst,
                                );
                            } else {
                                renderer.draw_solid_region(s.source.color, s.dst);
                            }
                        } else {
                            renderer.draw_solid_region(s.source.color, s.dst);
                        }
                    }
                }
            }

            if !all_web && cfg.mouse_effect.enabled && mouse_fx.is_active() {
                let uniform =
                    mouse_fx.to_uniform(&cfg.mouse_effect, cur_vw as u32, cur_vh as u32);
                renderer.draw_mouse_effect(&uniform);
            }

            renderer.present();
            last_drawn_gen = gen;
        }

        // 计算下一次唤醒间隔：有特效动画时 60fps；有视频时按精准帧间隔；全 Web 或空闲时省电休眠
        let target_interval = if all_web {
            Duration::from_secs(2)
        } else if cfg.mouse_effect.enabled && mouse_fx.is_active() {
            Duration::from_millis(16)
        } else if let Some(wait) = min_video_wait {
            let max_poll = if cfg.mouse_effect.enabled && !all_occluded {
                Duration::from_millis(45)
            } else {
                Duration::from_millis(250)
            };
            wait.clamp(Duration::from_millis(8), max_poll)
        } else if cfg.mouse_effect.enabled && !all_occluded {
            Duration::from_millis(45)
        } else if !needed_videos.is_empty() {
            Duration::from_millis(400)
        } else {
            Duration::from_secs(2)
        };

        let elapsed = frame_start.elapsed();
        if elapsed < target_interval {
            let rem = target_interval - elapsed;
            // Windows 默认 Condvar 休眠粒度约 15.6ms：活跃视频/特效短间隔下避免过度休眠导致掉帧抖动
            let active_anim = min_video_wait.is_some()
                || (cfg.mouse_effect.enabled && mouse_fx.is_active());
            if !active_anim {
                wait_for_change(&state, gen, rem);
            } else if rem > Duration::from_millis(16) {
                wait_for_change(&state, gen, rem - Duration::from_millis(12));
            } else if rem > Duration::from_millis(2) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// 在条件变量上休眠，配置变化或收到停止信号时立即醒来。
fn wait_for_change(
    state: &Arc<(Mutex<SharedWallpaper>, Condvar)>,
    seen_gen: u64,
    timeout: Duration,
) {
    let (lock, cvar) = &**state;
    if let Ok(guard) = lock.lock() {
        if guard.generation == seen_gen {
            let _ = cvar.wait_timeout(guard, timeout);
        }
    }
}
