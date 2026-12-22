//! 设置面板（基于 Edge WebView2 的透明无边框圆角窗口）。
//!
//! - 直接复用项目已有的 `webview2-com` 与 `serde_json`，不新增任何 Cargo 依赖；
//! - 通过 `DwmExtendFrameIntoClientArea(MARGINS(-1))` + `SetDefaultBackgroundColor(A=0)`，
//!   在 Windows 10 和 Windows 11 上均呈现浏览器级 0 锯齿圆角与柔和阴影，零闪烁；
//! - 前端单文件 `src/panel/panel.html` 编译期嵌入 exe，通过 JSON IPC 与 Rust 引擎实时双向同步。

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};

use serde::Deserialize;
use serde_json::json;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Controller2, COREWEBVIEW2_COLOR,
};
use webview2_com::{
    take_pwstr, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, WebMessageReceivedEventHandler,
};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OPENFILENAMEW};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetWindowLongPtrW,
    RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    CS_HREDRAW, CS_VREDRAW, GWL_USERDATA, HTCAPTION, SWP_NOZORDER, SW_HIDE, SW_MINIMIZE, SW_SHOW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_NCLBUTTONDOWN, WM_SIZE,
    WNDCLASSW, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_POPUP,
};

use crate::config::{Config, WidgetConfig, WidgetKind};
use crate::logger::{log_error, log_info, log_warn};
use crate::taskbar::TaskbarManager;
use crate::wallpaper::WallpaperLayer;
use crate::win::{enumerate_monitors, load_app_icon, wide};

const PANEL_CLASS: &str = "DeskFXSettingsPanelWebView";
const PANEL_HTML: &str = include_str!("panel/panel.html");

/// 窗口逻辑尺寸（包含四周 14px 柔和阴影留白，实际面板卡片为 860×580）
const WIN_W: i32 = 888;
const WIN_H: i32 = 608;

static REGISTER_ONCE: Once = Once::new();

#[derive(Deserialize)]
struct IpcMessage {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    payload: serde_json::Value,
}

#[derive(Default)]
struct WebViewState {
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    initializing: bool,
}

pub struct SettingsPanel {
    hwnd: AtomicUsize,
    shared: Arc<Mutex<Config>>,
    wallpaper: Arc<Mutex<Option<Arc<WallpaperLayer>>>>,
    taskbar: Arc<TaskbarManager>,
    wv: Mutex<WebViewState>,
}

unsafe impl Send for SettingsPanel {}
unsafe impl Sync for SettingsPanel {}

impl SettingsPanel {
    pub fn new(
        shared: Arc<Mutex<Config>>,
        wallpaper: Arc<Mutex<Option<Arc<WallpaperLayer>>>>,
        taskbar: Arc<TaskbarManager>,
    ) -> Result<Box<Self>, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let cls_name = wide(PANEL_CLASS);
            REGISTER_ONCE.call_once(|| {
                let wc = WNDCLASSW {
                    style: CS_HREDRAW | CS_VREDRAW,
                    lpfnWndProc: Some(panel_wnd_proc),
                    hInstance: crate::win::module_instance(),
                    hIcon: load_app_icon(32),
                    lpszClassName: PCWSTR(cls_name.as_ptr()),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
            });

            let title = wide("DeskFX 设置");
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_APPWINDOW.0),
                PCWSTR(cls_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WINDOW_STYLE(WS_POPUP.0 | WS_CLIPCHILDREN.0),
                120,
                80,
                WIN_W,
                WIN_H,
                HWND(std::ptr::null_mut()),
                None,
                crate::win::module_instance(),
                None,
            )
            .map_err(|e| format!("创建设置面板宿主窗口失败: {e:?}"))?;

            // 向整个客户区扩展 DWM 透明玻璃层，配合 WebView2 透明背景在 Win10/Win11 实现 0 锯齿圆角与阴影
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            let dpi = (GetDpiForWindow(hwnd) as i32).max(96);
            let outer_w = WIN_W * dpi / 96;
            let outer_h = WIN_H * dpi / 96;
            let mut cursor = POINT::default();
            let _ = GetCursorPos(&mut cursor);
            let hmon = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let (mut px, mut py) = (120, 80);
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let work = mi.rcWork;
                px = work.left + ((work.right - work.left) - outer_w) / 2;
                py = work.top + ((work.bottom - work.top) - outer_h) / 2;
            }
            let _ = SetWindowPos(
                hwnd,
                HWND(std::ptr::null_mut()),
                px,
                py,
                outer_w,
                outer_h,
                SWP_NOZORDER,
            );

            let panel = Box::new(Self {
                hwnd: AtomicUsize::new(hwnd.0 as usize),
                shared,
                wallpaper,
                taskbar,
                wv: Mutex::new(WebViewState::default()),
            });

            let ptr = &*panel as *const SettingsPanel as usize;
            SetWindowLongPtrW(hwnd, GWL_USERDATA, ptr as isize);

            // 延迟到 show() 时再创建 WebView2，关闭面板时立即释放，避免后台常驻占用 GPU/DWM 拖慢桌面
            Ok(panel)
        }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd.load(Ordering::Relaxed) as *mut c_void)
    }

    pub fn show(&self) {
        let h = self.hwnd();
        if h.0.is_null() {
            return;
        }
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
        let has_wv = self.wv.lock().map(|g| g.webview.is_some()).unwrap_or(false);
        if !has_wv {
            self.ensure_webview(self as *const SettingsPanel as usize);
            return;
        }
        if let Ok(guard) = self.wv.lock() {
            if let Some(ctrl) = &guard.controller {
                unsafe {
                    let _ = ctrl.SetIsVisible(true);
                }
            }
        }
        self.push_state_to_js();
    }

    pub fn hide(&self) {
        let h = self.hwnd();
        if h.0.is_null() {
            return;
        }
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
        // 关闭面板时销毁 WebView2，避免后台常驻占用 GPU/DWM 拖慢桌面
        if let Ok(mut guard) = self.wv.lock() {
            if let Some(ctrl) = guard.controller.take() {
                unsafe {
                    let _ = ctrl.Close();
                }
            }
            guard.webview = None;
            guard.initializing = false;
        }
    }

    fn exec_js(&self, js: &str) {
        let wv = self.wv.lock().ok().and_then(|g| g.webview.clone());
        if let Some(wv) = wv {
            let w = wide(js);
            unsafe {
                let _ = wv.ExecuteScript(PCWSTR(w.as_ptr()), None);
            }
        }
    }

    fn sync_bounds(&self) {
        let h = self.hwnd();
        if h.0.is_null() {
            return;
        }
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(h, &mut rc);
        }
        if let Ok(guard) = self.wv.lock() {
            if let Some(ctrl) = &guard.controller {
                unsafe {
                    let _ = ctrl.SetBounds(rc);
                }
            }
        }
    }

    fn push_state_to_js(&self) {
        let cfg = match self.shared.lock() {
            Ok(c) => c.clone(),
            Err(_) => return,
        };
        let monitors: Vec<_> = enumerate_monitors()
            .into_iter()
            .map(|m| json!({ "device": m.device, "label": m.display_label() }))
            .collect();
        let payload = json!({
            "config": cfg,
            "monitors": monitors,
        });
        if let Ok(s) = serde_json::to_string(&payload) {
            self.exec_js(&format!("window.__deskfx_sync&&window.__deskfx_sync({s});"));
        }
    }

    fn ensure_webview(&self, panel_ptr: usize) {
        {
            let mut st = self.wv.lock().unwrap();
            if st.webview.is_some() || st.initializing {
                return;
            }
            st.initializing = true;
        }

        let data_dir = webview_user_data_dir();
        let _ = std::fs::create_dir_all(&data_dir);
        let data_dir_w = wide(&data_dir.to_string_lossy());
        let host_hwnd = self.hwnd();

        let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |result, environment| {
                let panel = unsafe { &*(panel_ptr as *const SettingsPanel) };
                if let Err(e) = result {
                    log_error(&format!("初始化设置面板 WebView2 环境失败: {e:?}"));
                    panel.wv.lock().unwrap().initializing = false;
                    return Ok(());
                }
                let Some(env) = environment else {
                    panel.wv.lock().unwrap().initializing = false;
                    return Ok(());
                };

                let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |res, controller| {
                        let panel = unsafe { &*(panel_ptr as *const SettingsPanel) };
                        panel.wv.lock().unwrap().initializing = false;
                        if let Err(e) = res {
                            log_error(&format!("创建设置面板 WebView2 控制器失败: {e:?}"));
                            return Ok(());
                        }
                        let Some(ctrl) = controller else {
                            return Ok(());
                        };

                        unsafe {
                            if let Ok(ctrl2) = ctrl.cast::<ICoreWebView2Controller2>() {
                                let _ = ctrl2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                                    A: 0,
                                    R: 0,
                                    G: 0,
                                    B: 0,
                                });
                            }
                            let _ = ctrl.SetIsVisible(true);

                            if let Ok(wv) = ctrl.CoreWebView2() {
                                if let Ok(settings) = wv.Settings() {
                                    let _ = settings.SetAreDefaultContextMenusEnabled(false);
                                    let _ = settings.SetIsStatusBarEnabled(false);
                                    let _ = settings.SetAreDevToolsEnabled(false);
                                    let _ = settings.SetIsZoomControlEnabled(false);
                                }

                                let msg_handler = WebMessageReceivedEventHandler::create(Box::new(
                                    move |_wv, args| {
                                        let Some(args) = args else {
                                            return Ok(());
                                        };
                                        let mut raw = PWSTR::null();
                                        if args.TryGetWebMessageAsString(&mut raw).is_ok() {
                                            let text = take_pwstr(raw);
                                            let panel = &*(panel_ptr as *const SettingsPanel);
                                            panel.handle_ipc(&text);
                                        }
                                        Ok(())
                                    },
                                ));
                                let mut token = Default::default();
                                let _ = wv.add_WebMessageReceived(&msg_handler, &mut token);

                                let html_w = wide(PANEL_HTML);
                                let _ = wv.NavigateToString(PCWSTR(html_w.as_ptr()));

                                let mut st = panel.wv.lock().unwrap();
                                st.controller = Some(ctrl);
                                st.webview = Some(wv);
                            }
                        }
                        panel.sync_bounds();
                        Ok(())
                    },
                ));

                unsafe {
                    if let Err(e) = env.CreateCoreWebView2Controller(host_hwnd, &ctrl_handler) {
                        panel.wv.lock().unwrap().initializing = false;
                        log_error(&format!("请求创建设置面板 WebView2 控制器失败: {e:?}"));
                    }
                }
                Ok(())
            },
        ));

        unsafe {
            if let Err(e) = CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(data_dir_w.as_ptr()),
                None,
                &env_handler,
            ) {
                self.wv.lock().unwrap().initializing = false;
                log_error(&format!("调用 WebView2 环境创建失败: {e:?}"));
            }
        }
    }

    fn handle_ipc(&self, raw: &str) {
        let Ok(msg) = serde_json::from_str::<IpcMessage>(raw) else {
            return;
        };
        match msg.kind.as_str() {
            "ready" => self.push_state_to_js(),
            "window_drag" => unsafe {
                let _ = ReleaseCapture();
                let _ = SendMessageW(
                    self.hwnd(),
                    WM_NCLBUTTONDOWN,
                    WPARAM(HTCAPTION as usize),
                    LPARAM(0),
                );
            },
            "window_minimize" => unsafe {
                let _ = ShowWindow(self.hwnd(), SW_MINIMIZE);
            },
            "window_close" => self.handle_close(),
            "pick_wallpaper_file" => {
                if let Some(path) = unsafe { pick_media_file(self.hwnd()) } {
                    if let Ok(js_str) = serde_json::to_string(&path) {
                        self.exec_js(&format!(
                            "window.__deskfx_set_path&&window.__deskfx_set_path({js_str});"
                        ));
                    }
                }
            }
            "add_widget" => {
                if let Some(kind_val) = msg.payload.get("kind") {
                    if let Ok(kind) = serde_json::from_value::<WidgetKind>(kind_val.clone()) {
                        {
                            let mut cfg = self.shared.lock().unwrap();
                            let offset = (cfg.widgets.len() as i32 % 8) * 28;
                            cfg.widgets.push(WidgetConfig::new(kind, 120 + offset, 120 + offset));
                        }
                        crate::app::save_config();
                        crate::app::notify_config_changed();
                        self.push_state_to_js();
                    }
                }
            }
            "apply_config" => {
                if let Ok(new_cfg) = serde_json::from_value::<Config>(msg.payload) {
                    let (wall_cfg, tb_cfg, pause_fs, autostart) = {
                        let mut cfg = self.shared.lock().unwrap();
                        *cfg = new_cfg;
                        (
                            cfg.wallpaper.clone(),
                            cfg.taskbar.clone(),
                            cfg.general.pause_when_fullscreen,
                            cfg.general.autostart,
                        )
                    };
                    if let Err(e) = crate::win::set_autostart(autostart) {
                        log_warn(&format!("更新开机自启失败: {e}"));
                    }
                    crate::app::save_config();
                    if let Ok(guard) = self.wallpaper.lock() {
                        if let Some(layer) = guard.as_ref() {
                            layer.apply(wall_cfg, pause_fs);
                        }
                    }
                    crate::app::sync_web_wallpaper();
                    self.taskbar.apply(tb_cfg);
                    crate::app::notify_config_changed();
                    log_info("设置面板配置已通过 WebView2 IPC 应用");
                }
            }
            _ => {}
        }
    }

    fn handle_close(&self) {
        let to_tray = self
            .shared
            .lock()
            .map(|c| c.general.close_to_tray)
            .unwrap_or(true);
        crate::app::save_config();
        if to_tray {
            self.hide();
        } else if let Some(hooks) = crate::app::hooks() {
            (hooks.quit)();
        }
    }
}

impl Drop for SettingsPanel {
    fn drop(&mut self) {
        if let Ok(mut st) = self.wv.lock() {
            if let Some(ctrl) = st.controller.take() {
                unsafe {
                    let _ = ctrl.Close();
                }
            }
            st.webview = None;
        }
        let h = self.hwnd();
        if !h.0.is_null() {
            unsafe {
                SetWindowLongPtrW(h, GWL_USERDATA, 0);
                let _ = DestroyWindow(h);
            }
        }
    }
}

fn webview_user_data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("DeskFX").join("webview2")
}

unsafe fn pick_media_file(owner: HWND) -> Option<String> {
    let mut buf = [0u16; 520];
    let filter: Vec<u16> = "壁纸文件 (*.jpg;*.png;*.mp4;*.webm;*.html)\0*.jpg;*.jpeg;*.png;*.bmp;*.webp;*.mp4;*.mkv;*.webm;*.mov;*.html;*.htm\0所有文件 (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST,
        ..Default::default()
    };
    if GetOpenFileNameW(&mut ofn).as_bool() {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

unsafe fn panel_of(hwnd: HWND) -> Option<&'static SettingsPanel> {
    let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *const SettingsPanel;
    if ptr.is_null() {
        None
    } else {
        Some(&*ptr)
    }
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            if let Some(p) = panel_of(hwnd) {
                p.sync_bounds();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(p) = panel_of(hwnd) {
                p.handle_close();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWL_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}