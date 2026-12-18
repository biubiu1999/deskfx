//! 本地 HTML 交互桌面壁纸层（基于 Edge WebView2，支持多屏独立主题与鼠标互动）。
//!
//! 职责：
//! 1. 在桌面图标层（`SHELLDLL_DefView`）之下的 `WorkerW` 中，为每个启用了 `WallpaperMode::Web`
//!    的显示器创建独立子窗口与独立 WebView2 实例；
//! 2. 通过 `SetVirtualHostNameToFolderMapping` 为每个屏幕分配独立虚拟主机名（如 `deskfx-1.local`），
//!    保证不同屏幕加载不同目录主题时相对路径资源（如 `assets/bg.png`）完全隔离、无跨域拦截；
//! 3. 主线程定时采集桌面光标坐标，按显示器范围与 `devicePixelRatio` 实时向对应屏幕的页面转发
//!    `mousemove` / `mouseleave` 事件，无需修改用户的 HTML 页面即可实现原生鼠标互动。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Once;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Environment, ICoreWebView2_3, COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, CS_HREDRAW,
    CS_VREDRAW, HTTRANSPARENT, HWND_TOP, SWP_NOACTIVATE, SWP_SHOWWINDOW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_NCHITTEST, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_NOACTIVATE,
    WS_EX_TRANSPARENT, WS_VISIBLE,
};

use crate::config::{WallpaperConfig, WallpaperMode};
use crate::logger::{log_error, log_info};
use crate::win::{
    client_origin, cursor_pos, enumerate_monitors, find_desktop_host, is_monitor_occluded,
    virtual_screen_rect_from_monitors, wide,
};

const WEB_WALLPAPER_CLASS: &str = "DeskFXWebWallpaperWindow";
static REGISTER_ONCE: Once = Once::new();

/// 注入到所有交互网页壁纸文档创建前的通用省电帧率节流器：
/// - 鼠标活动时上限 ~30fps，静止 2 秒后自动降频到 ~12fps（不再 60Hz 空转消耗 GPU/DWM）；
/// - 屏幕被遮挡时由宿主调用 `__deskfxSetPaused(true)` 立即暂停所有 rAF 回调。
const RAF_THROTTLE_SCRIPT: &str = r#"
(() => {
  if (window.__deskfxRafInstalled) return;
  window.__deskfxRafInstalled = true;
  const origRaf = window.requestAnimationFrame.bind(window);
  const origCancel = window.cancelAnimationFrame.bind(window);
  let paused = false;
  let lastMove = performance.now();
  let lastFrame = 0;
  let nextId = 1;
  const pending = new Map();
  const pausedQueue = new Map();

  window.addEventListener('mousemove', () => { lastMove = performance.now(); }, true);

  function scheduleOne(id, cb) {
    const now = performance.now();
    const minInterval = (now - lastMove) < 2000 ? 33 : 83;
    const wait = Math.max(0, minInterval - (now - lastFrame));
    const timer = setTimeout(() => {
      if (!pending.has(id)) return;
      if (paused) {
        pending.delete(id);
        pausedQueue.set(id, cb);
        return;
      }
      const rafId = origRaf(ts => {
        pending.delete(id);
        lastFrame = performance.now();
        cb(ts);
      });
      pending.set(id, { timer: 0, rafId });
    }, wait);
    pending.set(id, { timer, rafId: 0 });
  }

  window.requestAnimationFrame = function(cb) {
    const id = nextId++;
    if (paused) {
      pausedQueue.set(id, cb);
      return id;
    }
    scheduleOne(id, cb);
    return id;
  };

  window.cancelAnimationFrame = function(id) {
    pausedQueue.delete(id);
    const entry = pending.get(id);
    if (entry) {
      if (entry.timer) clearTimeout(entry.timer);
      if (entry.rafId) origCancel(entry.rafId);
      pending.delete(id);
    }
  };

  window.__deskfxSetPaused = function(flag) {
    const next = !!flag;
    if (next === paused) return;
    paused = next;
    if (!paused) {
      lastMove = performance.now();
      const items = Array.from(pausedQueue.entries());
      pausedQueue.clear();
      for (const [id, cb] of items) {
        scheduleOne(id, cb);
      }
    }
  };
})();
"#;

unsafe extern "system" fn web_host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_class_registered() {
    REGISTER_ONCE.call_once(|| unsafe {
        let cls = wide(WEB_WALLPAPER_CLASS);
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(web_host_wnd_proc),
            hInstance: crate::win::module_instance(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

fn webview_user_data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("DeskFX").join("webview2")
}

/// 将用户配置路径解析为具体的 `.html` / `.htm` 文件路径（支持直接指向文件或包含单个 html 的目录）。
fn resolve_html_file(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_file() {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ext == "html" || ext == "htm" {
            return Some(path);
        }
        return None;
    }
    if path.is_dir() {
        let idx = path.join("index.html");
        if idx.is_file() {
            return Some(idx);
        }
        if let Ok(rd) = std::fs::read_dir(&path) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let ext = p
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    if ext == "html" || ext == "htm" {
                        return Some(p);
                    }
                }
            }
        }
    }
    None
}

fn encode_url_segment(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '%' => out.push_str("%25"),
            ' ' => out.push_str("%20"),
            '#' => out.push_str("%23"),
            '?' => out.push_str("%3F"),
            _ => out.push(ch),
        }
    }
    out
}

struct WebSlotInner {
    host_hwnd: HWND,
    slot_id: u64,
    rect: RECT,
    html_path: PathBuf,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    closed: bool,
    backdrops_retries: u8,
}

impl WebSlotInner {
    fn navigate_current(&mut self) {
        self.backdrops_retries = 6;
        let Some(wv) = &self.webview else {
            return;
        };
        let Some(dir) = self.html_path.parent() else {
            return;
        };
        let Some(file_name) = self.html_path.file_name().and_then(|s| s.to_str()) else {
            return;
        };
        let host_name = format!("deskfx-{}.local", self.slot_id);
        let url = format!("https://{}/{}", host_name, encode_url_segment(file_name));
        let host_w = wide(&host_name);
        let dir_w = wide(&dir.to_string_lossy());
        let url_w = wide(&url);
        unsafe {
            if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                if let Err(e) = wv3.SetVirtualHostNameToFolderMapping(
                    PCWSTR(host_w.as_ptr()),
                    PCWSTR(dir_w.as_ptr()),
                    COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
                ) {
                    log_error(&format!("映射网页壁纸目录失败 ({}): {e:?}", dir.display()));
                }
            }
            if let Err(e) = wv.Navigate(PCWSTR(url_w.as_ptr())) {
                log_error(&format!("加载网页壁纸失败 ({url}): {e:?}"));
            } else {
                log_info(&format!(
                    "已加载交互网页壁纸: {} -> {url}",
                    self.html_path.display()
                ));
            }
        }
    }

    fn apply_bounds(&self) {
        if let Some(ctrl) = &self.controller {
            let w = (self.rect.right - self.rect.left).max(1);
            let h = (self.rect.bottom - self.rect.top).max(1);
            unsafe {
                let _ = ctrl.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                });
            }
        }
    }

    fn exec_js(&self, js: &str) {
        let Some(wv) = &self.webview else {
            return;
        };
        let script_w = wide(js);
        unsafe {
            let _ = wv.ExecuteScript(PCWSTR(script_w.as_ptr()), None);
        }
    }
}

struct WebSlot {
    inner: Rc<RefCell<WebSlotInner>>,
    last_cursor: Option<(i32, i32)>,
    mouse_inside: bool,
    occluded: bool,
}

impl Drop for WebSlot {
    fn drop(&mut self) {
        let mut inner = self.inner.borrow_mut();
        inner.closed = true;
        if let Some(ctrl) = inner.controller.take() {
            unsafe {
                let _ = ctrl.Close();
            }
        }
        inner.webview = None;
        if !inner.host_hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(inner.host_hwnd);
            }
            inner.host_hwnd = HWND(std::ptr::null_mut());
        }
    }
}

/// 多屏独立 HTML 交互壁纸管理器（仅在主 UI 线程访问）。
pub struct WebWallpaperManager {
    host_worker: Option<HWND>,
    env: Rc<RefCell<Option<ICoreWebView2Environment>>>,
    env_creating: Rc<RefCell<bool>>,
    pending_attach: Rc<RefCell<Vec<Rc<RefCell<WebSlotInner>>>>>,
    slots: HashMap<String, WebSlot>,
    next_slot_id: u64,
    pause_when_fullscreen: bool,
    last_occlude_check: Instant,
    backdrops: Vec<(i32, i32, i32, i32, f32, u32)>,
}

impl WebWallpaperManager {
    pub fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        Self {
            host_worker: None,
            env: Rc::new(RefCell::new(None)),
            env_creating: Rc::new(RefCell::new(false)),
            pending_attach: Rc::new(RefCell::new(Vec::new())),
            slots: HashMap::new(),
            next_slot_id: 1,
            pause_when_fullscreen: true,
            last_occlude_check: Instant::now() - Duration::from_secs(10),
            backdrops: Vec::new(),
        }
    }

    pub fn has_active(&self) -> bool {
        !self.slots.is_empty()
    }

    /// 按当前壁纸配置同步所有显示器的交互网页壁纸实例。
    pub fn sync(&mut self, cfg: &WallpaperConfig, pause_when_fullscreen: bool) {
        self.pause_when_fullscreen = pause_when_fullscreen;

        let monitors = enumerate_monitors();
        let mut desired: Vec<(String, RECT, PathBuf)> = Vec::new();
        if cfg.per_monitor {
            for m in &monitors {
                let src = cfg.effective_for_monitor(&m.device);
                if src.mode == WallpaperMode::Web {
                    if let Some(html) = resolve_html_file(&src.path) {
                        desired.push((m.device.clone(), m.rect, html));
                    }
                }
            }
        } else if cfg.mode == WallpaperMode::Web {
            if let Some(html) = resolve_html_file(&cfg.path) {
                let (vx, vy, vw, vh) = virtual_screen_rect_from_monitors(&monitors);
                desired.push((
                    "__all__".to_string(),
                    RECT {
                        left: vx,
                        top: vy,
                        right: vx + vw,
                        bottom: vy + vh,
                    },
                    html,
                ));
            }
        }

        // 移除不再需要网页壁纸的显示器槽位
        let keep_keys: HashSet<&str> = desired.iter().map(|(k, _, _)| k.as_str()).collect();
        self.slots.retain(|k, _| keep_keys.contains(k.as_str()));

        if desired.is_empty() {
            return;
        }

        let Some(host_worker) = self.ensure_host_worker() else {
            log_error("未能定位桌面壁纸宿主 WorkerW，无法加载交互网页壁纸");
            return;
        };

        ensure_class_registered();
        let (ox, oy) = client_origin(host_worker);

        for (key, rect, html_path) in desired {
            if let Some(existing) = self.slots.get_mut(&key) {
                let mut inner = existing.inner.borrow_mut();
                let rect_changed = inner.rect != rect;
                let path_changed = inner.html_path != html_path;
                if rect_changed {
                    inner.rect = rect;
                    let w = (rect.right - rect.left).max(1);
                    let h = (rect.bottom - rect.top).max(1);
                    unsafe {
                        let _ = SetWindowPos(
                            inner.host_hwnd,
                            HWND_TOP,
                            rect.left - ox,
                            rect.top - oy,
                            w,
                            h,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                    }
                    inner.apply_bounds();
                }
                if path_changed {
                    self.next_slot_id += 1;
                    inner.slot_id = self.next_slot_id;
                    inner.html_path = html_path;
                    inner.navigate_current();
                }
                continue;
            }

            let w = (rect.right - rect.left).max(1);
            let h = (rect.bottom - rect.top).max(1);
            let cls = wide(WEB_WALLPAPER_CLASS);
            let host_hwnd = unsafe {
                match CreateWindowExW(
                    WINDOW_EX_STYLE((WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) as u32),
                    PCWSTR(cls.as_ptr()),
                    PCWSTR::null(),
                    WINDOW_STYLE((WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0) as u32),
                    rect.left - ox,
                    rect.top - oy,
                    w,
                    h,
                    host_worker,
                    None,
                    crate::win::module_instance(),
                    None,
                ) {
                    Ok(hwnd) => {
                        let _ = SetWindowPos(
                            hwnd,
                            HWND_TOP,
                            rect.left - ox,
                            rect.top - oy,
                            w,
                            h,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                        hwnd
                    }
                    Err(e) => {
                        log_error(&format!("创建网页壁纸宿主窗口失败 ({key}): {e:?}"));
                        continue;
                    }
                }
            };

            self.next_slot_id += 1;
            let inner = Rc::new(RefCell::new(WebSlotInner {
                host_hwnd,
                slot_id: self.next_slot_id,
                rect,
                html_path,
                controller: None,
                webview: None,
                closed: false,
                backdrops_retries: 6,
            }));

            self.attach_controller(inner.clone());
            self.slots.insert(
                key,
                WebSlot {
                    inner,
                    last_cursor: None,
                    mouse_inside: false,
                    occluded: false,
                },
            );
        }
    }

    /// 将所有展开且可见的分组框坐标与底色同步到网页壁纸层，在标题栏下方无缝渲染半透明圆角底板。
    pub fn sync_fence_backdrops(&mut self, rects: &[(i32, i32, i32, i32, f32, u32)]) {
        self.backdrops = rects.to_vec();
        for slot in self.slots.values() {
            let mut inner = slot.inner.borrow_mut();
            if inner.webview.is_some() {
                Self::push_backdrops_to_slot(&inner, &self.backdrops, false);
                inner.backdrops_retries = 0;
            } else {
                inner.backdrops_retries = 6;
            }
        }
    }

    fn push_backdrops_to_slot(
        inner: &WebSlotInner,
        rects: &[(i32, i32, i32, i32, f32, u32)],
        only_if_missing: bool,
    ) {
        if inner.webview.is_none() {
            return;
        }
        let mr = inner.rect;
        let hdr_h = crate::widget::kinds::FOLDER_HEADER_H;
        let mut arr = String::from("[");
        let mut first = true;
        for &(x, y, w, h, opacity, bg_color) in rects {
            let body_h = h - hdr_h;
            if w <= 2 || body_h <= 2 {
                continue;
            }
            if x + w <= mr.left || x >= mr.right || y + h <= mr.top || y >= mr.bottom {
                continue;
            }
            if !first {
                arr.push(',');
            }
            first = false;
            let lx = x - mr.left + 1;
            let ly = y - mr.top + hdr_h;
            let bw = (w - 2).max(1);
            let bh = (body_h - 1).max(1);
            let a = (opacity.clamp(0.15, 1.0) * 0.42 + 0.14).clamp(0.16, 0.62);
            let rgb = if bg_color != 0 {
                bg_color & 0x00FF_FFFF
            } else {
                0x00F4_F7FB
            };
            let r = (rgb >> 16) & 0xFF;
            let g = (rgb >> 8) & 0xFF;
            let b = rgb & 0xFF;
            arr.push_str(&format!("[{lx},{ly},{bw},{bh},{r},{g},{b},{a:.3}]"));
        }
        arr.push(']');

        let guard = if only_if_missing {
            "if(document.getElementById('deskfx-fence-backdrops'))return;"
        } else {
            ""
        };
        let js = format!(
            "(()=>{{if(!document.body)return;{guard}\
             let c=document.getElementById('deskfx-fence-backdrops');\
             if(!c){{c=document.createElement('div');c.id='deskfx-fence-backdrops';\
             c.style.cssText='position:fixed;inset:0;pointer-events:none;z-index:2147483647;overflow:hidden;';\
             document.body.appendChild(c);}}\
             const dpr=window.devicePixelRatio||1;\
             const list={arr};\
             let html='';\
             for(const [x,y,w,h,r,g,b,a] of list){{\
               const l=(x/dpr).toFixed(1),t=(y/dpr).toFixed(1),wd=(w/dpr).toFixed(1),ht=(h/dpr).toFixed(1);\
               html+=`<div style=\"position:fixed;left:${{l}}px;top:${{t}}px;width:${{wd}}px;height:${{ht}}px;\
border-radius:0 0 7px 7px;background:rgba(${{r}},${{g}},${{b}},${{a}});box-sizing:border-box;\"></div>`;\
             }}\
             c.innerHTML=html;\
             }})();"
        );
        inner.exec_js(&js);
    }

    /// 定时向各屏幕的交互网页壁纸转发桌面鼠标坐标（独立追踪每个屏幕）。
    pub fn tick_mouse(&mut self) {
        if self.slots.is_empty() {
            return;
        }
        if self.last_occlude_check.elapsed() >= Duration::from_millis(400) {
            self.last_occlude_check = Instant::now();
            for slot in self.slots.values_mut() {
                let mut inner = slot.inner.borrow_mut();
                let rect = inner.rect;
                if inner.backdrops_retries > 0 && inner.webview.is_some() {
                    if !self.backdrops.is_empty() {
                        Self::push_backdrops_to_slot(&inner, &self.backdrops, true);
                    }
                    inner.backdrops_retries -= 1;
                }
                let new_occluded = self.pause_when_fullscreen && is_monitor_occluded(rect);
                if new_occluded != slot.occluded {
                    slot.occluded = new_occluded;
                    if new_occluded {
                        inner.exec_js("window.__deskfxSetPaused&&window.__deskfxSetPaused(true)");
                        if let Some(ctrl) = &inner.controller {
                            unsafe {
                                let _ = ctrl.SetIsVisible(false);
                            }
                        }
                        if let Some(wv) = &inner.webview {
                            unsafe {
                                if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                                    let _ = wv3.TrySuspend(None);
                                }
                            }
                        }
                        slot.mouse_inside = false;
                        slot.last_cursor = None;
                    } else {
                        if let Some(wv) = &inner.webview {
                            unsafe {
                                if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                                    let _ = wv3.Resume();
                                }
                            }
                        }
                        if let Some(ctrl) = &inner.controller {
                            unsafe {
                                let _ = ctrl.SetIsVisible(true);
                            }
                        }
                        inner.exec_js("window.__deskfxSetPaused&&window.__deskfxSetPaused(false)");
                    }
                }
            }
        }

        let cur = cursor_pos();
        for slot in self.slots.values_mut() {
            let inner = slot.inner.borrow();
            if inner.webview.is_none() {
                continue;
            }
            let r = inner.rect;
            let in_rect = !slot.occluded
                && cur
                    .map(|(mx, my)| mx >= r.left && mx < r.right && my >= r.top && my < r.bottom)
                    .unwrap_or(false);
            if in_rect {
                let (mx, my) = cur.unwrap();
                if slot.last_cursor != Some((mx, my)) {
                    slot.last_cursor = Some((mx, my));
                    slot.mouse_inside = true;
                    let lx = mx - r.left;
                    let ly = my - r.top;
                    let js = format!(
                        "window.dispatchEvent(new MouseEvent('mousemove',{{clientX:({lx}/(window.devicePixelRatio||1)),clientY:({ly}/(window.devicePixelRatio||1)),bubbles:true}}))"
                    );
                    inner.exec_js(&js);
                }
            } else if slot.mouse_inside {
                slot.mouse_inside = false;
                slot.last_cursor = None;
                inner.exec_js(
                    "window.dispatchEvent(new MouseEvent('mouseleave',{bubbles:false}))",
                );
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.slots.clear();
        self.pending_attach.borrow_mut().clear();
    }

    fn ensure_host_worker(&mut self) -> Option<HWND> {
        if let Some(hw) = self.host_worker {
            if !hw.0.is_null() {
                return Some(hw);
            }
        }
        let host = find_desktop_host()?;
        self.host_worker = Some(host.wallpaper_worker);
        Some(host.wallpaper_worker)
    }

    fn attach_controller(&self, slot: Rc<RefCell<WebSlotInner>>) {
        if let Some(env) = self.env.borrow().clone() {
            Self::create_controller_for_slot(&env, slot);
            return;
        }
        self.pending_attach.borrow_mut().push(slot);
        if *self.env_creating.borrow() {
            return;
        }
        *self.env_creating.borrow_mut() = true;

        let data_dir = webview_user_data_dir();
        let _ = std::fs::create_dir_all(&data_dir);
        let data_dir_w = wide(&data_dir.to_string_lossy());

        let env_cell = self.env.clone();
        let creating_cell = self.env_creating.clone();
        let pending_cell = self.pending_attach.clone();

        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |result, environment| {
                *creating_cell.borrow_mut() = false;
                if let Err(e) = result {
                    log_error(&format!("初始化 WebView2 环境失败: {e:?}"));
                    pending_cell.borrow_mut().clear();
                    return Ok(());
                }
                let Some(env) = environment else {
                    log_error("WebView2 环境句柄为空");
                    pending_cell.borrow_mut().clear();
                    return Ok(());
                };
                *env_cell.borrow_mut() = Some(env.clone());
                let waiting: Vec<_> = pending_cell.borrow_mut().drain(..).collect();
                for s in waiting {
                    Self::create_controller_for_slot(&env, s);
                }
                Ok(())
            },
        ));

        unsafe {
            if let Err(e) = CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(data_dir_w.as_ptr()),
                None,
                &handler,
            ) {
                *self.env_creating.borrow_mut() = false;
                log_error(&format!("调用 WebView2 环境创建失败: {e:?}"));
            }
        }
    }

    fn create_controller_for_slot(
        env: &ICoreWebView2Environment,
        slot: Rc<RefCell<WebSlotInner>>,
    ) {
        let host_hwnd = {
            let inner = slot.borrow();
            if inner.closed || inner.host_hwnd.0.is_null() {
                return;
            }
            inner.host_hwnd
        };

        let slot_cb = slot.clone();
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |result, controller| {
                if let Err(e) = result {
                    log_error(&format!("创建 WebView2 控制器失败: {e:?}"));
                    return Ok(());
                }
                let Some(ctrl) = controller else {
                    return Ok(());
                };
                let mut inner = slot_cb.borrow_mut();
                if inner.closed {
                    unsafe {
                        let _ = ctrl.Close();
                    }
                    return Ok(());
                }
                unsafe {
                    let _ = ctrl.SetIsVisible(true);
                    if let Ok(wv) = ctrl.CoreWebView2() {
                        if let Ok(settings) = wv.Settings() {
                            let _ = settings.SetAreDefaultContextMenusEnabled(false);
                            let _ = settings.SetIsStatusBarEnabled(false);
                            let _ = settings.SetAreDevToolsEnabled(false);
                            let _ = settings.SetIsZoomControlEnabled(false);
                        }
                        let throttle_w = wide(RAF_THROTTLE_SCRIPT);
                        let _ = wv.AddScriptToExecuteOnDocumentCreated(
                            PCWSTR(throttle_w.as_ptr()),
                            None,
                        );
                        inner.webview = Some(wv);
                    }
                }
                inner.controller = Some(ctrl);
                inner.apply_bounds();
                inner.navigate_current();
                Ok(())
            },
        ));

        unsafe {
            if let Err(e) = env.CreateCoreWebView2Controller(host_hwnd, &handler) {
                log_error(&format!("请求创建 WebView2 控制器失败: {e:?}"));
            }
        }
    }
}
