//! 本地 HTML 交互桌面壁纸层（基于 Edge WebView2，支持多屏独立主题与鼠标互动）。
//!
//! 职责：
//! 1. 在桌面图标层（`SHELLDLL_DefView`）之下的 `WorkerW` 中，为每个启用了 `WallpaperMode::Web`
//!    的显示器创建独立子窗口与独立 WebView2 实例；
//! 2. 通过 `SetVirtualHostNameToFolderMapping` 为每个屏幕分配独立虚拟主机名（如 `deskfx-1.local`），
//!    保证不同屏幕加载不同目录主题时相对路径资源（如 `assets/bg.png`）完全隔离、无跨域拦截；
//! 3. 后台探针线程高频采样桌面光标，经 `PostMessage(WM_MOUSE_TICK)` 唤醒 UI 线程向对应屏幕页面
//!    转发 `mousemove` / `mousedown` / `mouseup` / `mouseleave`，无需修改用户的 HTML 页面即可实现
//!    原生鼠标互动；遮挡扫描约每 400ms 一次，被最大化窗口覆盖时自动暂停动画与互动。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Environment, ICoreWebView2EnvironmentOptions, ICoreWebView2_3,
    COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
};
use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler,
};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SetWindowPos, CS_HREDRAW,
    CS_VREDRAW, HTTRANSPARENT, HWND_TOP, SWP_NOACTIVATE, SWP_SHOWWINDOW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_NCHITTEST, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_NOACTIVATE,
    WS_EX_TRANSPARENT, WS_VISIBLE,
};

use crate::config::{MouseEffectConfig, MouseEffectKind, WallpaperConfig, WallpaperMode};
use crate::logger::{log_error, log_info};
use crate::win::{
    client_origin, cursor_pos, enumerate_monitors, find_desktop_host, find_occluding_window,
    virtual_screen_rect_from_monitors, wide,
};

const WEB_WALLPAPER_CLASS: &str = "DeskFXWebWallpaperWindow";
static REGISTER_ONCE: Once = Once::new();

/// 注入到所有交互网页壁纸文档创建前的通用调度器：
/// - 可见时直接透传原生 `requestAnimationFrame`（跟随显示器 VSync，不再用 setTimeout 硬限 30/12fps）；
/// - 屏幕被遮挡时由宿主调用 `__deskfxSetPaused(true)` 立即暂停所有 rAF 回调。
const RAF_THROTTLE_SCRIPT: &str = r#"
(() => {
  if (window.__deskfxRafInstalled) return;
  window.__deskfxRafInstalled = true;
  const origRaf = window.requestAnimationFrame.bind(window);
  const origCancel = window.cancelAnimationFrame.bind(window);
  const origAddEventListener = EventTarget.prototype.addEventListener;
  let paused = false;
  let nextId = 1;
  const pending = new Map();
  const pausedQueue = new Map();

  // 自动检测网页壁纸自身是否注册了鼠标/指针交互监听（优先以网页自带特效为准）
  let pageHasMouseFx = false;
  const nativeMouseEvents = new Set(['mousemove', 'pointermove', 'mousedown', 'pointerdown', 'click']);
  EventTarget.prototype.addEventListener = function(type, listener, options) {
    if (listener && nativeMouseEvents.has(type)) {
      pageHasMouseFx = true;
      stopFxLoop();
    }
    return origAddEventListener.call(this, type, listener, options);
  };

  function hasNativeMouseFx() {
    if (pageHasMouseFx) return true;
    if (window.onmousemove || document.onmousemove || window.onpointermove || document.onpointermove) return true;
    if (document.body && (document.body.onmousemove || document.body.onpointermove)) return true;
    return false;
  }

  function scheduleOne(id, cb) {
    const rafId = origRaf(ts => {
      if (!pending.has(id)) return;
      pending.delete(id);
      if (paused) {
        pausedQueue.set(id, cb);
        return;
      }
      cb(ts);
    });
    pending.set(id, rafId);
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
    const rafId = pending.get(id);
    if (rafId) {
      origCancel(rafId);
      pending.delete(id);
    }
  };

  // ---- DeskFX 内置鼠标特效兜底层（仅当网页本身未注册鼠标交互时启用）----
  const fxCfg = { enabled: false, kind: 'ripple', r: 96, g: 165, b: 250, intensity: 0.8 };
  const fxNodes = [];
  let fxCanvas = null;
  let fxCtx = null;
  let fxRafId = 0;
  let fxLastTs = 0;
  let fxLastSpawnX = -9999;
  let fxLastSpawnY = -9999;
  let fxLastSpawnTime = 0;

  function ensureFxCanvas() {
    if (!document.body) return false;
    if (!fxCanvas || !fxCanvas.isConnected) {
      fxCanvas = document.getElementById('deskfx-mouse-fx');
      if (!fxCanvas) {
        fxCanvas = document.createElement('canvas');
        fxCanvas.id = 'deskfx-mouse-fx';
        fxCanvas.style.cssText = 'position:fixed;inset:0;width:100vw;height:100vh;pointer-events:none;z-index:2147483646;';
        document.body.appendChild(fxCanvas);
      }
      fxCtx = fxCanvas.getContext('2d');
    }
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(1, Math.round(window.innerWidth * dpr));
    const h = Math.max(1, Math.round(window.innerHeight * dpr));
    if (fxCanvas.width !== w || fxCanvas.height !== h) {
      fxCanvas.width = w;
      fxCanvas.height = h;
    }
    return !!fxCtx;
  }

  function clearFxCanvas() {
    if (fxCtx && fxCanvas) {
      fxCtx.setTransform(1, 0, 0, 1, 0, 0);
      fxCtx.clearRect(0, 0, fxCanvas.width, fxCanvas.height);
    }
  }

  function stopFxLoop() {
    if (fxRafId) {
      origCancel(fxRafId);
      fxRafId = 0;
    }
    fxNodes.length = 0;
    clearFxCanvas();
  }

  function spawnFx(x, y) {
    if (!fxCfg.enabled || paused || hasNativeMouseFx()) {
      if (fxNodes.length > 0 || fxRafId) stopFxLoop();
      return;
    }
    const now = performance.now();
    const dx = x - fxLastSpawnX;
    const dy = y - fxLastSpawnY;
    const dist = Math.hypot(dx, dy);
    const since = now - fxLastSpawnTime;
    const inten = Math.max(0.2, Math.min(1.5, fxCfg.intensity || 0.8));

    if (fxCfg.kind === 'ripple') {
      if (dist >= 28 || (dist >= 8 && since >= 85)) {
        fxNodes.push({
          kind: 'ripple',
          x, y, vx: 0, vy: 0,
          age: 0, lifetime: 0.85,
          size: (78 + Math.random() * 28) * (0.75 + inten * 0.35)
        });
        fxLastSpawnX = x;
        fxLastSpawnY = y;
        fxLastSpawnTime = now;
      }
    } else if (fxCfg.kind === 'glow') {
      if (dist >= 7) {
        fxNodes.push({
          kind: 'glow',
          x, y, vx: 0, vy: 0,
          age: 0, lifetime: 0.50,
          size: 38 * (0.7 + inten * 0.45)
        });
        fxLastSpawnX = x;
        fxLastSpawnY = y;
        fxLastSpawnTime = now;
      }
    } else {
      if (dist >= 10) {
        for (let i = 0; i < 2; i++) {
          const angle = Math.random() * Math.PI * 2;
          const speed = 20 + Math.random() * 52;
          fxNodes.push({
            kind: 'sparkle',
            x: x + (Math.random() - 0.5) * 10,
            y: y + (Math.random() - 0.5) * 10,
            vx: Math.cos(angle) * speed,
            vy: Math.sin(angle) * speed - 12,
            age: 0,
            lifetime: 0.60 + Math.random() * 0.45,
            size: (3.2 + Math.random() * 3.6) * (0.7 + inten * 0.4)
          });
        }
        fxLastSpawnX = x;
        fxLastSpawnY = y;
        fxLastSpawnTime = now;
      }
    }
    if (fxNodes.length > 96) {
      fxNodes.splice(0, fxNodes.length - 96);
    }
    if (fxNodes.length > 0 && !fxRafId) {
      fxLastTs = now;
      fxRafId = origRaf(tickFx);
    }
  }

  function tickFx(ts) {
    fxRafId = 0;
    if (paused || !fxCfg.enabled || hasNativeMouseFx()) {
      stopFxLoop();
      return;
    }
    if (!ensureFxCanvas()) {
      if (fxNodes.length > 0) fxRafId = origRaf(tickFx);
      return;
    }
    const dt = Math.min(0.05, Math.max(0.001, (ts - fxLastTs) / 1000));
    fxLastTs = ts;
    const dpr = window.devicePixelRatio || 1;
    const inten = Math.max(0.2, Math.min(1.5, fxCfg.intensity || 0.8));
    const { r, g, b } = fxCfg;

    fxCtx.setTransform(1, 0, 0, 1, 0, 0);
    fxCtx.clearRect(0, 0, fxCanvas.width, fxCanvas.height);
    fxCtx.setTransform(dpr, 0, 0, dpr, 0, 0);
    fxCtx.globalCompositeOperation = 'lighter';

    const damp = 1 - Math.min(0.5, 1.8 * dt);
    for (let i = fxNodes.length - 1; i >= 0; i--) {
      const n = fxNodes[i];
      n.age += dt / n.lifetime;
      if (n.age >= 1) {
        fxNodes.splice(i, 1);
        continue;
      }
      n.x += n.vx * dt;
      n.y += n.vy * dt;
      n.vx *= damp;
      n.vy *= damp;
      const life = 1 - n.age;

      if (n.kind === 'ripple') {
        const rad = 6 + n.size * (1 - Math.pow(life, 1.6));
        const alpha = Math.min(1, life * life * 0.78 * inten);
        fxCtx.beginPath();
        fxCtx.arc(n.x, n.y, rad, 0, Math.PI * 2);
        fxCtx.strokeStyle = `rgba(${r},${g},${b},${alpha.toFixed(3)})`;
        fxCtx.lineWidth = Math.max(1.2, 2.4 * life);
        fxCtx.stroke();
      } else if (n.kind === 'glow') {
        const rad = n.size * (0.55 + 0.45 * life);
        const alpha = Math.min(1, life * life * 0.52 * inten);
        const grad = fxCtx.createRadialGradient(n.x, n.y, 0, n.x, n.y, rad);
        grad.addColorStop(0, `rgba(${r},${g},${b},${alpha.toFixed(3)})`);
        grad.addColorStop(1, `rgba(${r},${g},${b},0)`);
        fxCtx.fillStyle = grad;
        fxCtx.beginPath();
        fxCtx.arc(n.x, n.y, rad, 0, Math.PI * 2);
        fxCtx.fill();
      } else {
        const alpha = Math.min(1, life * 0.92 * inten);
        const rad = Math.max(0.8, n.size * (0.35 + 0.65 * life));
        fxCtx.fillStyle = `rgba(${r},${g},${b},${alpha.toFixed(3)})`;
        fxCtx.beginPath();
        fxCtx.arc(n.x, n.y, rad, 0, Math.PI * 2);
        fxCtx.fill();
      }
    }

    if (fxNodes.length > 0) {
      fxRafId = origRaf(tickFx);
    } else {
      clearFxCanvas();
    }
  }

  window.__deskfxSetMouseFx = function(enabled, kind, r, g, b, intensity) {
    window.__deskfxMouseFxSynced = true;
    const prevKind = fxCfg.kind;
    fxCfg.enabled = !!enabled;
    fxCfg.kind = kind || 'ripple';
    fxCfg.r = r | 0;
    fxCfg.g = g | 0;
    fxCfg.b = b | 0;
    fxCfg.intensity = typeof intensity === 'number' ? intensity : 0.8;
    if (!fxCfg.enabled || hasNativeMouseFx()) {
      stopFxLoop();
    } else if (prevKind !== fxCfg.kind) {
      fxNodes.length = 0;
    }
  };

  let lastX = null;
  let lastY = null;

  // 每次实时命中测试：命中元素 -> 画布 -> body -> window。
  // 不做缓存：页面加载早期 body/画布可能还不存在，缓存会把目标永久固化成 #document，
  // 之后所有鼠标事件都派发到错误节点，网页收不到 hover。
  function pickTarget(x, y) {
    try {
      const hit = document.elementFromPoint ? document.elementFromPoint(x, y) : null;
      if (hit) return hit;
    } catch (_) {}
    const canvas = document.querySelector('canvas:not(#deskfx-mouse-fx)');
    if (canvas) return canvas;
    return document.body || window;
  }
  function makeInit(x, y, buttons, movementX, movementY) {
    return {
      view: window,
      clientX: x,
      clientY: y,
      pageX: x,
      pageY: y,
      screenX: x,
      screenY: y,
      movementX: movementX || 0,
      movementY: movementY || 0,
      button: 0,
      buttons: buttons || 0,
      bubbles: true,
      cancelable: true
    };
  }

  window.__deskfxMouseMove = function(lx, ly, buttons) {
    const dpr = window.devicePixelRatio || 1;
    const x = lx / dpr;
    const y = ly / dpr;
    const mx = lastX === null ? 0 : (x - lastX);
    const my = lastY === null ? 0 : (y - lastY);
    lastX = x;
    lastY = y;
    try {
      const target = pickTarget(x, y);
      const init = makeInit(x, y, buttons ? 1 : 0, mx, my);
      if (typeof PointerEvent === 'function') {
        target.dispatchEvent(new PointerEvent('pointermove', Object.assign({ pointerId: 1, pointerType: 'mouse', isPrimary: true }, init)));
      }
      target.dispatchEvent(new MouseEvent('mousemove', init));
    } catch (_) {}
    spawnFx(x, y);
  };

  window.__deskfxMouseDown = function(lx, ly) {
    const dpr = window.devicePixelRatio || 1;
    const x = lx / dpr;
    const y = ly / dpr;
    lastX = x;
    lastY = y;
    try {
      const target = pickTarget(x, y);
      const init = makeInit(x, y, 1, 0, 0);
      if (typeof PointerEvent === 'function') {
        target.dispatchEvent(new PointerEvent('pointerdown', Object.assign({ pointerId: 1, pointerType: 'mouse', isPrimary: true }, init)));
      }
      target.dispatchEvent(new MouseEvent('mousedown', init));
    } catch (_) {}
  };

  window.__deskfxMouseUp = function(lx, ly) {
    const dpr = window.devicePixelRatio || 1;
    const x = lx / dpr;
    const y = ly / dpr;
    try {
      const target = pickTarget(x, y);
      const init = makeInit(x, y, 0, 0, 0);
      if (typeof PointerEvent === 'function') {
        target.dispatchEvent(new PointerEvent('pointerup', Object.assign({ pointerId: 1, pointerType: 'mouse', isPrimary: true }, init)));
      }
      target.dispatchEvent(new MouseEvent('mouseup', init));
      target.dispatchEvent(new MouseEvent('click', init));
    } catch (_) {}
  };

  window.__deskfxMouseLeave = function() {
    lastX = null;
    lastY = null;
    try {
      if (typeof PointerEvent === 'function') {
        if (document) document.dispatchEvent(new PointerEvent('pointerleave', { pointerId: 1, pointerType: 'mouse', isPrimary: true, bubbles: false }));
        window.dispatchEvent(new PointerEvent('pointerleave', { pointerId: 1, pointerType: 'mouse', isPrimary: true, bubbles: false }));
      }
      if (document) document.dispatchEvent(new MouseEvent('mouseleave', { bubbles: false }));
      window.dispatchEvent(new MouseEvent('mouseleave', { bubbles: false }));
    } catch (_) {}
  };

  if (window.chrome && window.chrome.webview && typeof window.chrome.webview.addEventListener === 'function') {
    window.chrome.webview.addEventListener('message', (ev) => {
      const s = ev && ev.data;
      if (typeof s !== 'string' || s.length < 1) return;
      const code = s.charCodeAt(0);
      if (code === 109) { // 'm:x,y,b'
        const p = s.slice(2).split(',');
        window.__deskfxMouseMove(Number(p[0]) || 0, Number(p[1]) || 0, Number(p[2]) || 0);
      } else if (code === 100) { // 'd:x,y'
        const p = s.slice(2).split(',');
        window.__deskfxMouseDown(Number(p[0]) || 0, Number(p[1]) || 0);
      } else if (code === 117) { // 'u:x,y'
        const p = s.slice(2).split(',');
        window.__deskfxMouseUp(Number(p[0]) || 0, Number(p[1]) || 0);
      } else if (code === 108) { // 'l'
        window.__deskfxMouseLeave();
      } else if (code === 112) { // 'p' 暂停
        // 用消息而不是 ExecuteScript：ExecuteScript 是同步调用，渲染进程刚从降频中
        // 唤醒时会阻塞宿主 UI 线程上百毫秒，表现为“回到桌面时鼠标卡一下”。
        window.__deskfxSetPaused(true);
      } else if (code === 114) { // 'r' 恢复
        window.__deskfxSetPaused(false);
      }
    });
  }

  window.__deskfxSetPaused = function(flag) {
    const next = !!flag;
    if (next === paused) return;
    paused = next;
    if (paused) {
      stopFxLoop();
    } else {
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
    base.join("DeskFX").join("webview2-wallpaper")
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
    mouse_fx_retries: u8,
}

impl WebSlotInner {
    fn navigate_current(&mut self) {
        self.backdrops_retries = 6;
        self.mouse_fx_retries = 6;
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

    fn post_msg(&self, msg: &str) {
        let Some(wv) = &self.webview else {
            return;
        };
        let msg_w = wide(msg);
        unsafe {
            let _ = wv.PostWebMessageAsString(PCWSTR(msg_w.as_ptr()));
        }
    }
}

struct WebSlot {
    inner: Rc<RefCell<WebSlotInner>>,
    last_cursor: Option<(i32, i32)>,
    mouse_inside: bool,
    left_down: bool,
    occluded: bool,
    logged_move: bool,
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

/// 后台探针线程与 UI 线程共享的状态。
///
/// 目的：鼠标采样和“窗口遮挡扫描”都不该占用 UI 线程。
/// 原实现用 `SetTimer(16ms)` + `WM_TIMER` 驱动，而同线程的小部件重排经常阻塞 100~800ms，
/// `WM_TIMER` 会被合并丢弃，鼠标位置转发就被“憋成一阵一阵”，页面上的光晕自然滞后。
type MonitorRect = (i32, i32, i32, i32);

struct DesktopProbe {
    /// 需要检测遮挡的显示器矩形（UI 线程随 sync 更新）。
    targets: Mutex<Vec<RECT>>,
    /// 每块屏幕的遮挡结果：rect 元组 -> (是否被遮挡, 遮挡者描述)。
    results: Mutex<HashMap<MonitorRect, (bool, String)>>,
    /// 是否还有交互网页壁纸需要转发鼠标；没有时线程不再刷唤醒消息。
    active: AtomicBool,
}

impl DesktopProbe {
    fn new() -> Self {
        Self {
            targets: Mutex::new(Vec::new()),
            results: Mutex::new(HashMap::new()),
            active: AtomicBool::new(false),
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
    backdrops: Vec<(i32, i32, i32, i32, f32, u32)>,
    mouse_effect: MouseEffectConfig,
    probe: Arc<DesktopProbe>,
    last_forward: Instant,
}

impl WebWallpaperManager {
    pub fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let probe = Arc::new(DesktopProbe::new());
        Self::spawn_probe_thread(probe.clone());
        Self {
            host_worker: None,
            env: Rc::new(RefCell::new(None)),
            env_creating: Rc::new(RefCell::new(false)),
            pending_attach: Rc::new(RefCell::new(Vec::new())),
            slots: HashMap::new(),
            next_slot_id: 1,
            pause_when_fullscreen: true,
            backdrops: Vec::new(),
            mouse_effect: MouseEffectConfig::default(),
            probe,
            last_forward: Instant::now() - Duration::from_secs(1),
        }
    }

    /// 启动后台探针线程：8ms 采样光标（有变化就唤醒 UI 线程），400ms 扫描一次窗口遮挡。
    ///
    /// 之所以不用低层鼠标钩子：钩子回调在系统全局执行，任何阻塞都会拖慢整机鼠标；
    /// 这里只做「读坐标 + 比较 + PostMessage」，开销稳定且不依赖 UI 线程是否卡住。
    fn spawn_probe_thread(probe: Arc<DesktopProbe>) {
        std::thread::spawn(move || {
            // 提高定时器精度，否则 sleep(8ms) 会被系统取整到 ~15.6ms。
            crate::win::time_begin_period(1);
            let mut last_cursor: Option<(i32, i32, i32)> = None;
            let mut last_scan = Instant::now() - Duration::from_secs(5);
            loop {
                let btn = unsafe {
                    (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
                } as i32;
                let cur = cursor_pos().map(|(x, y)| (x, y, btn));
                if cur != last_cursor {
                    last_cursor = cur;
                    if probe.active.load(Ordering::Relaxed) {
                        crate::app::wake_mouse_tick();
                    }
                }
                if last_scan.elapsed() >= Duration::from_millis(400) {
                    last_scan = Instant::now();
                    let targets = probe
                        .targets
                        .lock()
                        .map(|v| v.clone())
                        .unwrap_or_default();
                    let mut map: HashMap<MonitorRect, (bool, String)> =
                        HashMap::with_capacity(targets.len());
                    for r in targets {
                        let occ = find_occluding_window(r);
                        map.insert(
                            (r.left, r.top, r.right, r.bottom),
                            (occ.is_some(), occ.unwrap_or_default()),
                        );
                    }
                    if let Ok(mut g) = probe.results.lock() {
                        *g = map;
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        });
    }

    pub fn has_active(&self) -> bool {
        !self.slots.is_empty()
    }

    /// 按当前壁纸配置同步所有显示器的交互网页壁纸实例。
    pub fn sync(&mut self, cfg: &WallpaperConfig, pause_when_fullscreen: bool) {
        self.pause_when_fullscreen = pause_when_fullscreen;
        self.mouse_effect = cfg.mouse_effect.clone();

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

        // 遮挡检测交给后台探针线程，UI 线程不再在鼠标路径上跑 EnumWindows + DWM 查询。
        if let Ok(mut t) = self.probe.targets.lock() {
            *t = desired.iter().map(|(_, r, _)| *r).collect();
        }
        self.probe.active.store(
            !desired.is_empty(),
            Ordering::Relaxed,
        );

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
                } else if inner.webview.is_some() {
                    Self::push_mouse_fx_to_slot(&inner, &self.mouse_effect, false);
                    inner.mouse_fx_retries = 0;
                } else {
                    inner.mouse_fx_retries = 6;
                }
                continue;
            }

            let w = (rect.right - rect.left).max(1);
            let h = (rect.bottom - rect.top).max(1);
            let cls = wide(WEB_WALLPAPER_CLASS);
            let host_hwnd = unsafe {
                match CreateWindowExW(
                    WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0),
                    PCWSTR(cls.as_ptr()),
                    PCWSTR::null(),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0),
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
                mouse_fx_retries: 6,
            }));

            self.attach_controller(inner.clone());
            self.slots.insert(
                key,
                WebSlot {
                    inner,
                    last_cursor: None,
                    mouse_inside: false,
                    left_down: false,
                    occluded: false,
                    logged_move: false,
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

    fn push_mouse_fx_to_slot(
        inner: &WebSlotInner,
        fx: &MouseEffectConfig,
        only_if_missing: bool,
    ) {
        if inner.webview.is_none() {
            return;
        }
        let kind = match fx.kind {
            MouseEffectKind::Ripple => "ripple",
            MouseEffectKind::Glow => "glow",
            MouseEffectKind::Sparkle => "sparkle",
        };
        let r = (fx.color >> 16) & 0xFF;
        let g = (fx.color >> 8) & 0xFF;
        let b = fx.color & 0xFF;
        let intensity = fx.intensity.clamp(0.2, 1.5);
        let enabled = if fx.enabled { "true" } else { "false" };
        let guard = if only_if_missing {
            "if(window.__deskfxMouseFxSynced)return;"
        } else {
            ""
        };
        let js = format!(
            "(()=>{{{guard}window.__deskfxSetMouseFx&&window.__deskfxSetMouseFx({enabled},'{kind}',{r},{g},{b},{intensity:.3});}})();"
        );
        inner.exec_js(&js);
    }

    /// 定时向各屏幕的交互网页壁纸转发桌面鼠标坐标（独立追踪每个屏幕）。
    /// 移动消息合并到约 60Hz 上限，避免高回报率鼠标把渲染进程的消息队列灌满。
    pub fn tick_mouse(&mut self) {
        if self.slots.is_empty() {
            return;
        }
        let cur = cursor_pos();
        let lbtn_down = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
        let now = Instant::now();
        let allow_move = now.duration_since(self.last_forward) >= Duration::from_millis(12);
        let mut forwarded = false;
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
                let lx = mx - r.left;
                let ly = my - r.top;

                if lbtn_down && !slot.left_down {
                    if crate::widget::desktop_icons::is_point_on_desktop_blank(POINT { x: mx, y: my }) {
                        slot.left_down = true;
                        slot.mouse_inside = true;
                        inner.post_msg(&format!("d:{lx},{ly}"));
                    }
                } else if !lbtn_down && slot.left_down {
                    slot.left_down = false;
                    inner.post_msg(&format!("u:{lx},{ly}"));
                }

                if slot.last_cursor != Some((mx, my)) && allow_move {
                    slot.last_cursor = Some((mx, my));
                    slot.mouse_inside = true;
                    if !slot.logged_move {
                        slot.logged_move = true;
                        log_info(&format!(
                            "[WEB-MOUSE] slot={} 开始转发鼠标: screen=({mx},{my}) local=({lx},{ly})",
                            inner.slot_id
                        ));
                    }
                    let buttons = if slot.left_down { 1 } else { 0 };
                    inner.post_msg(&format!("m:{lx},{ly},{buttons}"));
                    forwarded = true;
                }
            } else if slot.mouse_inside || slot.left_down {
                slot.mouse_inside = false;
                slot.left_down = false;
                slot.last_cursor = None;
                inner.post_msg("l");
            }
        }
        if forwarded {
            self.last_forward = now;
        }
    }

    /// 低频维护：补齐加载后错过的底板/特效注入，并按后台探针结果切换动画暂停状态。
    /// 由 400ms 定时器调用，不参与鼠标转发路径。
    pub fn apply_occlusion(&mut self) {
        if self.slots.is_empty() {
            return;
        }
        let results = self
            .probe
            .results
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();

        for slot in self.slots.values_mut() {
            let mut inner = slot.inner.borrow_mut();
            let rect = inner.rect;
            if inner.backdrops_retries > 0 && inner.webview.is_some() {
                if !self.backdrops.is_empty() {
                    Self::push_backdrops_to_slot(&inner, &self.backdrops, true);
                }
                inner.backdrops_retries -= 1;
            }
            if inner.mouse_fx_retries > 0 && inner.webview.is_some() {
                Self::push_mouse_fx_to_slot(&inner, &self.mouse_effect, true);
                inner.mouse_fx_retries -= 1;
            }

            let key = (rect.left, rect.top, rect.right, rect.bottom);
            let occluder = if self.pause_when_fullscreen {
                results.get(&key).cloned().unwrap_or((false, String::new()))
            } else {
                (false, String::new())
            };
            let new_occluded = occluder.0;
            if new_occluded == slot.occluded {
                continue;
            }
            if new_occluded {
                log_info(&format!(
                    "[WEB-OCCLUDE] slot={} occluded: {} -> true ({})",
                    inner.slot_id, slot.occluded, occluder.1
                ));
            } else {
                log_info(&format!(
                    "[WEB-OCCLUDE] slot={} occluded: {} -> false",
                    inner.slot_id, slot.occluded
                ));
            }
            slot.occluded = new_occluded;
            slot.mouse_inside = false;
            slot.left_down = false;
            slot.last_cursor = None;
            if new_occluded {
                // 仅暂停 rAF 动画省电，不再调用 TrySuspend/SetIsVisible(false)，
                // 避免切回桌面瞬间黑屏或唤醒卡顿。
                // 用消息而非 ExecuteScript，避免同步调用阻塞 UI 线程。
                inner.post_msg("p");
                // 通知页面鼠标已离开，避免恢复时残留上一次的光晕位置。
                inner.post_msg("l");
            } else {
                inner.post_msg("r");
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
                log_info("[WEB-ENV] WebView2 网页壁纸环境创建成功（已附加反遮挡降频参数）");
                *env_cell.borrow_mut() = Some(env.clone());
                let waiting: Vec<_> = pending_cell.borrow_mut().drain(..).collect();
                for s in waiting {
                    Self::create_controller_for_slot(&env, s);
                }
                Ok(())
            },
        ));

        let options = CoreWebView2EnvironmentOptions::default();
        unsafe {
            // 桌面壁纸窗口位于 SHELLDLL_DefView 之下，必须关闭 Chromium 原生窗口遮挡与后台降频检测，
            // 否则 Edge WebView2 会误判壁纸被遮挡并强制限帧导致严重卡顿。
            options.set_additional_browser_arguments(
                "--disable-backgrounding-occluded-windows --disable-renderer-backgrounding --disable-background-timer-throttling --disable-features=CalculateNativeWinOcclusion --autoplay-policy=no-user-gesture-required".to_string(),
            );
            let options_iface: ICoreWebView2EnvironmentOptions = options.into();
            if let Err(e) = CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(data_dir_w.as_ptr()),
                &options_iface,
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
                            let _ = settings.SetIsWebMessageEnabled(true);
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