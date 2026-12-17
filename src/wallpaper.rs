//! 动态壁纸层。
//!
//! 职责：
//! 1. 将壁纸窗口作为子窗口嵌入桌面图标层（`SHELLDLL_DefView`）之下的 `WorkerW`；
//! 2. 在独立线程中运行 D3D11 渲染循环，支持视频 / 静态图 / 纯色与 Fill/Fit/Stretch 缩放；
//! 3. 轻量省电：静态图与纯色仅绘制一次后休眠（0 占用）；视频在全屏/最大化应用遮挡时自动暂停解码。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, CS_HREDRAW,
    CS_VREDRAW, HTTRANSPARENT, SWP_NOACTIVATE, SWP_NOZORDER, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_NCHITTEST, WNDCLASSW,
};

use crate::config::{WallpaperConfig, WallpaperMode};
use crate::logger::{log_error, log_info};
use crate::media::image::{DecodedImage, WicFactory};
use crate::media::video::{StopFlag, VideoDecoder};
use crate::render::d3d::{FrameData, Renderer};
use crate::win::{client_origin, find_desktop_host, is_foreground_occluding_desktop, wide};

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

        let (vx, vy, vw, vh) = virtual_screen_rect();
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
            "壁纸窗口已创建: hwnd={:?} 位置=({},{}) 尺寸={}x{}",
            hwnd.0, cx, cy, vw, vh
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

/// 渲染线程主体：事件驱动 + 静态模式零空转 + 全屏自动省电暂停。
fn render_loop(
    hwnd: HWND,
    host_worker: HWND,
    state: Arc<(Mutex<SharedWallpaper>, Condvar)>,
    stop: StopFlag,
    embedded: Arc<AtomicBool>,
) {
    let (mut cur_vx, mut cur_vy, mut cur_vw, mut cur_vh) = virtual_screen_rect();
    let mut renderer = match Renderer::new(hwnd, cur_vw as u32, cur_vh as u32) {
        Ok(r) => r,
        Err(e) => {
            log_error(&format!("创建 D3D 渲染器失败: {e}"));
            embedded.store(false, Ordering::Relaxed);
            return;
        }
    };

    let mut decoder: Option<VideoDecoder> = None;
    let mut current_media_key: Option<(WallpaperMode, String)> = None;
    let mut wic: Option<WicFactory> = None;
    let mut static_image: Option<DecodedImage> = None;

    let mut last_drawn_gen: u64 = 0;
    let mut last_check = Instant::now();
    let mut occlude_check = Instant::now();
    let mut occluded = false;

    while !stop.is_stopped() {
        let (cfg, pause_when_fs, gen) = {
            let guard = state.0.lock().unwrap();
            (guard.config.clone(), guard.pause_when_fullscreen, guard.generation)
        };

        // 定期检查分辨率变化（每 2 秒检查一次，开销可忽略）
        let mut size_changed = false;
        if last_check.elapsed() >= Duration::from_secs(2) {
            last_check = Instant::now();
            let (vx, vy, vw, vh) = virtual_screen_rect();
            if (vx, vy, vw, vh) != (cur_vx, cur_vy, cur_vw, cur_vh) {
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
                size_changed = true;
            }
        }

        // 媒体来源切换时重新加载
        let media_key = (cfg.mode, cfg.path.clone());
        if current_media_key.as_ref() != Some(&media_key) {
            current_media_key = Some(media_key);
            decoder = None;
            static_image = None;

            match cfg.mode {
                WallpaperMode::Video => {
                    if !cfg.path.is_empty() {
                        match VideoDecoder::open(&cfg.path) {
                            Ok(d) => {
                                decoder = Some(d);
                                log_info(&format!("已加载视频壁纸: {}", cfg.path));
                            }
                            Err(e) => log_error(&format!("加载视频失败: {e}")),
                        }
                    }
                }
                WallpaperMode::Image => {
                    if !cfg.path.is_empty() {
                        if wic.is_none() {
                            wic = WicFactory::new().ok();
                        }
                        if let Some(w) = wic.as_ref() {
                            match w.decode(&cfg.path) {
                                Ok(img) => {
                                    static_image = Some(img);
                                    log_info(&format!("已加载图片壁纸: {}", cfg.path));
                                }
                                Err(e) => log_error(&format!("加载图片失败: {e}")),
                            }
                        }
                    }
                }
                WallpaperMode::Solid => {}
            }
        }

        // 纯色与静态图片模式：仅在配置变更或分辨率变更时绘制一次，随后休眠等待
        if cfg.mode == WallpaperMode::Solid {
            if last_drawn_gen != gen || size_changed {
                renderer.draw_solid(cfg.color);
                last_drawn_gen = gen;
            }
            wait_for_change(&state, gen, Duration::from_secs(2));
            continue;
        }

        if cfg.mode == WallpaperMode::Image {
            if last_drawn_gen != gen || size_changed {
                if let Some(img) = static_image.as_ref() {
                    let _ = renderer.draw(
                        &FrameData::Bgra {
                            pixels: &img.pixels,
                            width: img.width,
                            height: img.height,
                        },
                        cfg.scale,
                    );
                } else {
                    renderer.draw_solid(cfg.color);
                }
                last_drawn_gen = gen;
            }
            wait_for_change(&state, gen, Duration::from_secs(2));
            continue;
        }

        // 视频模式：手动暂停或全屏/最大化应用遮挡时休眠省电
        if occlude_check.elapsed() >= Duration::from_millis(400) {
            occlude_check = Instant::now();
            occluded = pause_when_fs && is_foreground_occluding_desktop();
        }
        if cfg.paused || occluded || decoder.is_none() {
            if decoder.is_none() && (last_drawn_gen != gen || size_changed) {
                renderer.draw_solid(cfg.color);
                last_drawn_gen = gen;
            }
            wait_for_change(&state, gen, Duration::from_millis(400));
            continue;
        }

        let frame_start = Instant::now();
        let frame_interval = Duration::from_millis((1000 / cfg.fps.clamp(1, 120)) as u64);

        if let Some(dec) = decoder.as_mut() {
            match dec.decode_next() {
                Some(frame) => {
                    let _ = renderer.draw(
                        &FrameData::Nv12 {
                            y: frame.y,
                            uv: frame.uv,
                            width: frame.width,
                            height: frame.height,
                        },
                        cfg.scale,
                    );
                    last_drawn_gen = gen;
                }
                None => {
                    // 片尾优先无缝寻址回片头，失败再重新打开
                    if dec.rewind().is_err() {
                        decoder = VideoDecoder::open(&cfg.path).ok();
                    }
                }
            }
        }

        let elapsed = frame_start.elapsed();
        if elapsed < frame_interval {
            wait_for_change(&state, gen, frame_interval - elapsed);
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

/// 获取虚拟桌面矩形（多显示器联合区域）。
fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        lprect: *mut windows::Win32::Foundation::RECT,
        ldata: LPARAM,
    ) -> BOOL {
        let data = &mut *(ldata.0 as *mut (i32, i32, i32, i32));
        if !lprect.is_null() {
            let r = &*lprect;
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(hmonitor, &mut mi);
            data.0 = data.0.min(r.left);
            data.1 = data.1.min(r.top);
            data.2 = data.2.max(r.right);
            data.3 = data.3.max(r.bottom);
        }
        BOOL(1)
    }
    let mut bounds = (0i32, 0i32, 1i32, 1i32);
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut bounds as *mut _ as isize),
        );
    }
    if bounds.2 <= bounds.0 || bounds.3 <= bounds.1 {
        bounds = (0, 0, 1920, 1080);
    }
    (bounds.0, bounds.1, bounds.2 - bounds.0, bounds.3 - bounds.1)
}
