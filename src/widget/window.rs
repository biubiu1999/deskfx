//! 小部件窗口（真正嵌入桌面层，永远位于普通应用下方且不受 `Win+D` 影响）。
//!
//! - 图标分类盒（`WidgetKind::Folder`）：采用纯原生桌面分组框（单窗口可见圆角边框 + 浅色磨砂标题栏）：
//!   - 框内主体 `alpha=0` 100% 跨进程穿透给 Windows 原生桌面图标（含此电脑/回收站）；
//!   - 拖动标题栏时框内唯一归属的原生图标同步跟随移动，拖动四边/四角可缩放并自动网格重排。
//! - 其他小部件（记事本、待办事项、时钟、日历、监控、天气）：浅色磨砂卡片，嵌入桌面层或按需置顶。

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, FillRect, GetDC, ReleaseDC, ScreenToClient,
    SetBkColor, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, HBRUSH, HDC, HFONT,
    OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetFocus, VK_LBUTTON,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, SHChangeNotify, SHGetKnownFolderPath, ShellExecuteW,
    FOLDERID_Desktop, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, KNOWN_FOLDER_FLAG, SHCNE_ASSOCCHANGED,
    SHCNE_UPDATEDIR, SHCNF_IDLIST, SHCNF_PATHW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, IsWindow, KillTimer, LoadCursorW, PostMessageW,
    RegisterClassW, SendMessageW, SetCursor, SetForegroundWindow, SetParent, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TrackPopupMenu, TranslateMessage,
    UpdateLayeredWindow, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW,
    CS_VREDRAW, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GWL_STYLE,
    GWL_USERDATA, HTTRANSPARENT, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, MENU_ITEM_FLAGS,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SW_SHOWNORMAL, SW_SHOWNOACTIVATE,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, ULW_ALPHA, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCHITTEST,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SETFONT, WM_TIMER, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::config::{Config, DirViewMode, WidgetConfig, WidgetKind};
use crate::logger::{log_error, log_info, log_warn};
use crate::widget::desktop_icons::{self, DesktopIconSnapshot};
use crate::widget::kinds::{self, WidgetState};
use crate::widget::surface::Surface;
use crate::win::{from_wide, wide};

const WIDGET_CLASS: &str = "DeskFXWidgetWindow";
const BACKDROP_CLASS: &str = "DeskFXFolderBackdrop";
const EDITOR_CLASS: &str = "DeskFXWidgetEditor";
const TIMER_REDRAW: usize = 1;

const CMD_TOGGLE_LOCK: usize = 1001;
const CMD_TOGGLE_TOP: usize = 1002;
const CMD_REMOVE: usize = 1003;
const CMD_NOTE_EDIT: usize = 1010;
const CMD_FOLDER_ARRANGE: usize = 1020;
const CMD_FOLDER_RENAME: usize = 1021;
const CMD_FOLDER_COLLAPSE: usize = 1022;
const CMD_TODO_EDIT: usize = 1030;
const CMD_TODO_CLEAR_DONE: usize = 1031;
const CMD_DIRS_PICK: usize = 1040;
const CMD_DIRS_OPEN: usize = 1041;
const CMD_DIRS_TOGGLE_VIEW: usize = 1042;
const CMD_DIRS_REFRESH: usize = 1043;
const CMD_COLOR_HEADER: usize = 1050;
const CMD_COLOR_BORDER: usize = 1051;
const CMD_COLOR_RESET: usize = 1052;
const CMD_COLOR_BG: usize = 1053;
/// 隐藏当前小部件（可在设置面板「已添加的小部件」里恢复）
const CMD_HIDE_SELF: usize = 1060;

const CLSID_THIS_PC: &str = "{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
const CLSID_RECYCLE_BIN: &str = "{645FF040-5081-101B-9F08-00AA002F954E}";

#[derive(Debug, Clone, Copy)]
pub enum WidgetEvent {
    Remove(usize),
}

pub type EventQueue = Arc<Mutex<Vec<WidgetEvent>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

enum DragAction {
    Move {
        offset: (i32, i32),
        start_pt: (i32, i32),
        start_xy: (i32, i32),
        moved: bool,
        fence_icons: DesktopIconSnapshot,
        last_sync: Instant,
    },
    Resize {
        edge: ResizeEdge,
        start_pt: (i32, i32),
        start_rect: (i32, i32, i32, i32),
        fence_icons: DesktopIconSnapshot,
        spacing: POINT,
    },
}

const MIN_FOLDER_W: i32 = 180;
const MIN_FOLDER_H: i32 = 120;

/// 单个小部件窗口。
pub struct WidgetWindow {
    hwnd: HWND,
    /// 当前嵌入的桌面宿主窗口（`None` 表示独立置顶）
    desktop_host: Option<HWND>,
    /// 壁纸层半透明圆角底板（仅 `WidgetKind::Folder` 使用，位于壁纸之上、原生桌面图标之下）
    backdrop_hwnd: Option<HWND>,
    backdrop_host: Option<HWND>,
    backdrop_surface: Option<Surface>,
    index: usize,
    cfg: WidgetConfig,
    state: WidgetState,
    surface: Surface,
    shared: Arc<Mutex<Config>>,
    events: EventQueue,
    drag: Option<DragAction>,
    /// 原生桌面分组框内当前统计到的唯一归属图标数量
    live_icon_count: usize,
    /// 是否处于双击桌面空白触发的快速隐藏状态
    quick_hidden: bool,
}

impl WidgetWindow {
    pub fn new(
        index: usize,
        mut cfg: WidgetConfig,
        shared: Arc<Mutex<Config>>,
        events: EventQueue,
    ) -> Result<Box<Self>, String> {
        let is_folder = cfg.kind == WidgetKind::Folder;
        if is_folder {
            // 清理旧版本遗留的 vault 路径条目，只保留合法桌面解析名
            cfg.items
                .retain(|s| !s.is_empty() && !s.contains("\\DeskFX\\vault\\"));
        }
        let h = kinds::effective_height(&cfg);
        let surface = Surface::new(cfg.w.max(8), h.max(8))?;

        let mut me = Box::new(Self {
            hwnd: HWND(std::ptr::null_mut()),
            desktop_host: None,
            backdrop_hwnd: None,
            backdrop_host: None,
            backdrop_surface: None,
            index,
            cfg,
            state: WidgetState::default(),
            surface,
            shared,
            events,
            drag: None,
            live_icon_count: 0,
            quick_hidden: false,
        });

        let hwnd = unsafe {
            register_widget_classes();
            let cls = wide(WIDGET_CLASS);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(
                    (WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as u32,
                ),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(WS_POPUP.0 as u32),
                me.cfg.x,
                me.cfg.y,
                me.cfg.w,
                h,
                HWND(std::ptr::null_mut()),
                None,
                crate::win::module_instance(),
                Some(&mut *me as *mut WidgetWindow as *mut c_void),
            )
            .map_err(|e| format!("创建部件窗口失败: {e:?}"))?;
            SetWindowLongPtrW(
                hwnd,
                GWL_USERDATA,
                &mut *me as *mut WidgetWindow as isize,
            );
            hwnd
        };
        me.hwnd = hwnd;

        if is_folder {
            me.init_backdrop();
            desktop_icons::ensure_free_icon_layout();
            if me.cfg.collapsed {
                desktop_icons::park_items_offscreen(&me.cfg.items);
                me.live_icon_count = me.cfg.items.len();
            } else {
                if !me.cfg.items.is_empty() {
                    let _ = desktop_icons::recall_items_to_fence(
                        &me.cfg.items,
                        me.screen_rect(),
                        kinds::FOLDER_HEADER_H,
                    );
                }
                let fences = me.all_fence_rects();
                let (count, names) =
                    desktop_icons::arrange_items_in_fence(me.index, &fences, kinds::FOLDER_HEADER_H);
                me.live_icon_count = count;
                if names != me.cfg.items {
                    me.cfg.items = names;
                    me.persist_self();
                }
            }
        }

        me.apply_z_order();
        unsafe {
            let interval = if is_folder { 2000 } else { 1000 };
            SetTimer(hwnd, TIMER_REDRAW, interval, None);
        }
        me.render();
        me.sync_visibility();
        Ok(me)
    }

    /// 在壁纸层（`wallpaper_worker`）创建分组框的半透明圆角底板子窗口（位于壁纸之上、原生桌面图标之下）。
    fn init_backdrop(&mut self) {
        let Some(host) = crate::win::find_desktop_host() else {
            return;
        };
        let parent = host.wallpaper_worker;
        if parent.0.is_null() {
            return;
        }
        let h = kinds::effective_height(&self.cfg).max(8);
        let Ok(surf) = Surface::new(self.cfg.w.max(8), h) else {
            return;
        };
        let (ox, oy) = crate::win::client_origin(parent);
        let bx = self.cfg.x - ox;
        let by = self.cfg.y - oy;
        let bh = unsafe {
            let cls = wide(BACKDROP_CLASS);
            CreateWindowExW(
                WINDOW_EX_STYLE(
                    (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) as u32,
                ),
                PCWSTR(cls.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE((WS_CHILD.0 | WS_VISIBLE.0) as u32),
                bx,
                by,
                self.cfg.w,
                h,
                parent,
                None,
                crate::win::module_instance(),
                None,
            )
            .ok()
        };
        if let Some(hwnd) = bh {
            self.backdrop_hwnd = Some(hwnd);
            self.backdrop_host = Some(parent);
            self.backdrop_surface = Some(surf);
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    bx,
                    by,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    }

    fn backdrop_client_pos(&self) -> (i32, i32) {
        if let Some(parent) = self.backdrop_host {
            let (ox, oy) = crate::win::client_origin(parent);
            (self.cfg.x - ox, self.cfg.y - oy)
        } else {
            (self.cfg.x, self.cfg.y)
        }
    }

    /// 同步绘制并定位壁纸层半透明圆角底板（卷起或快速隐藏时自动隐藏）。
    fn sync_backdrop(&mut self) {
        let Some(bh) = self.backdrop_hwnd else {
            return;
        };
        if self.cfg.kind != WidgetKind::Folder || self.cfg.collapsed || self.is_blanked() {
            unsafe {
                let _ = ShowWindow(bh, SW_HIDE);
            }
            return;
        }
        let w = self.cfg.w.max(8);
        let h = kinds::effective_height(&self.cfg).max(8);
        let (bx, by) = self.backdrop_client_pos();
        if let Some(surf) = self.backdrop_surface.as_mut() {
            if surf.width != w || surf.height != h {
                if let Err(e) = surf.resize(w, h) {
                    log_error(&format!("调整底板表面失败: {e}"));
                }
            }
            kinds::draw_folder_backdrop(surf, &self.cfg);
            present_layered(bh, surf, bx, by, self.cfg.w, h);
        }
        unsafe {
            let _ = ShowWindow(bh, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                bh,
                HWND_TOP,
                bx,
                by,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// 返回分组框展开且可见时的屏幕坐标、不透明度与自定义底色，供网页壁纸绘制底板。
    pub fn backdrop_rect_info(&self) -> Option<(i32, i32, i32, i32, f32, u32)> {
        if self.cfg.kind != WidgetKind::Folder || self.cfg.collapsed || self.is_blanked() {
            return None;
        }
        Some((
            self.cfg.x,
            self.cfg.y,
            self.cfg.w,
            kinds::effective_height(&self.cfg),
            self.cfg.opacity,
            self.cfg.bg_color,
        ))
    }

    /// 网页壁纸同步后将底板重新置回壁纸层顶层（仍在原生桌面图标层之下），避免被 WebView2 遮挡。
    pub fn raise_backdrop(&self) {
        if self.cfg.kind != WidgetKind::Folder || self.cfg.collapsed || self.is_blanked() {
            return;
        }
        if let Some(bh) = self.backdrop_hwnd {
            unsafe {
                let _ = SetWindowPos(
                    bh,
                    HWND_TOP,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    /// 响应双击桌面空白快速隐藏/显示。
    pub fn set_quick_hidden(&mut self, hidden: bool) {
        if self.quick_hidden == hidden {
            return;
        }
        self.quick_hidden = hidden;
        self.sync_visibility();
    }

    /// 该部件当前是否应当不可见（单独隐藏 或 双击桌面快速隐藏）。
    fn is_blanked(&self) -> bool {
        self.cfg.hidden || self.quick_hidden
    }

    /// 按隐藏状态显示/隐藏部件窗口与其壁纸底板。
    fn sync_visibility(&mut self) {
        let hide = self.is_blanked();
        unsafe {
            let _ = ShowWindow(self.hwnd, if hide { SW_HIDE } else { SW_SHOWNOACTIVATE });
        }
        self.sync_backdrop();
    }

    /// 若当前分组框处于卷起态，立即将暂存的图标召回原位（用于删除分组或程序退出）。
    pub fn recall_if_collapsed(&mut self) {
        if self.cfg.kind == WidgetKind::Folder && self.cfg.collapsed && !self.cfg.items.is_empty() {
            let full_rect = RECT {
                left: self.cfg.x,
                top: self.cfg.y,
                right: self.cfg.x + self.cfg.w,
                bottom: self.cfg.y + self.cfg.h.max(MIN_FOLDER_H),
            };
            let _ = desktop_icons::recall_items_to_fence(
                &self.cfg.items,
                full_rect,
                kinds::FOLDER_HEADER_H,
            );
        }
    }

    pub fn config(&self) -> &WidgetConfig {
        &self.cfg
    }

    pub fn set_index(&mut self, index: usize) {
        self.index = index;
    }

    fn screen_rect(&self) -> RECT {
        RECT {
            left: self.cfg.x,
            top: self.cfg.y,
            right: self.cfg.x + self.cfg.w,
            bottom: self.cfg.y + kinds::effective_height(&self.cfg),
        }
    }

    /// 收集当前所有分组框的屏幕矩形（自身采用实时坐标），用于图标唯一归属判定，避免重叠重复计数。
    fn all_fence_rects(&self) -> Vec<(usize, RECT)> {
        let mut fences = Vec::new();
        if let Ok(cfg) = self.shared.lock() {
            for (i, w) in cfg.widgets.iter().enumerate() {
                if w.kind == WidgetKind::Folder {
                    let r = if i == self.index {
                        self.screen_rect()
                    } else {
                        RECT {
                            left: w.x,
                            top: w.y,
                            right: w.x + w.w,
                            bottom: w.y + kinds::effective_height(w),
                        }
                    };
                    fences.push((i, r));
                }
            }
        }
        if !fences.iter().any(|&(i, _)| i == self.index) && self.cfg.kind == WidgetKind::Folder {
            fences.push((self.index, self.screen_rect()));
        }
        fences
    }

    fn parent_client_pos(&self) -> (i32, i32) {
        if let Some(parent) = self.desktop_host {
            let (ox, oy) = crate::win::client_origin(parent);
            (self.cfg.x - ox, self.cfg.y - oy)
        } else {
            (self.cfg.x, self.cfg.y)
        }
    }

    pub fn update(&mut self, cfg: WidgetConfig) {
        let new_h = kinds::effective_height(&cfg);
        let old_h = kinds::effective_height(&self.cfg);
        let resized = cfg.w != self.cfg.w || new_h != old_h;
        let kind_changed = cfg.kind != self.cfg.kind;
        let was_hidden = self.cfg.hidden;
        self.cfg = cfg;
        if kind_changed {
            self.state = WidgetState::default();
        }
        if resized {
            if let Err(e) = self.surface.resize(self.cfg.w.max(8), new_h.max(8)) {
                log_error(&format!("调整部件表面失败: {e}"));
            }
        }
        // 单独隐藏的部件不做 z 序调整与重绘，避免被 SWP_SHOWWINDOW 重新显示
        if self.cfg.hidden {
            if !was_hidden {
                self.sync_visibility();
            }
            return;
        }
        self.apply_z_order();
        self.render();
        self.sync_visibility();
    }

    /// 真正嵌入桌面图标宿主（`SetParent` + `WS_CHILD`）或切换为独立置顶窗口。
    ///
    /// - 非置顶（及分组框）：作为桌面 `WorkerW`/`Progman` 的子窗口，永远处于所有普通应用窗口下方，且不受 `Win+D` 影响。
    fn apply_z_order(&mut self) {
        let force_desktop = self.cfg.kind == WidgetKind::Folder || !self.cfg.on_top;
        unsafe {
            if force_desktop {
                if let Some(owner) = crate::win::find_desktop_icons_owner() {
                    self.desktop_host = Some(owner);
                    attach_as_desktop_child(self.hwnd, owner);
                    let (px, py) = self.parent_client_pos();
                    let _ = SetWindowPos(
                        self.hwnd,
                        HWND_TOP,
                        px,
                        py,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
                    );
                    return;
                }
            }

            // 置顶模式（或未找到桌面宿主时回退）
            self.desktop_host = None;
            detach_to_popup(self.hwnd);
            let insert_after = if self.cfg.on_top {
                HWND_TOPMOST
            } else {
                HWND_BOTTOM
            };
            if !self.cfg.on_top {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            let _ = SetWindowPos(
                self.hwnd,
                insert_after,
                self.cfg.x,
                self.cfg.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
            );
        }
    }

    pub fn render(&mut self) {
        let h = kinds::effective_height(&self.cfg).max(8);
        if self.surface.width != self.cfg.w.max(8) || self.surface.height != h {
            if let Err(e) = self.surface.resize(self.cfg.w.max(8), h) {
                log_error(&format!("调整部件表面失败: {e}"));
            }
        }
        if self.cfg.kind == WidgetKind::Folder {
            kinds::draw_folder_frame(&mut self.surface, &self.cfg, self.live_icon_count);
        } else {
            kinds::draw(&mut self.surface, &self.cfg, &mut self.state);
        }
        self.present();
        self.sync_backdrop();
        if self.cfg.kind == WidgetKind::Folder {
            crate::app::sync_fence_backdrops();
        }
    }

    fn present(&self) {
        let h = kinds::effective_height(&self.cfg);
        let (px, py) = self.parent_client_pos();
        present_layered(self.hwnd, &self.surface, px, py, self.cfg.w, h);
    }

    fn persist_self(&self) {
        if let Ok(mut cfg) = self.shared.lock() {
            if let Some(item) = cfg.widgets.get_mut(self.index) {
                *item = self.cfg.clone();
            }
        }
        crate::app::save_config();
    }

    fn hit_test_resize(&self, cx: i32, cy: i32) -> Option<ResizeEdge> {
        let resizable = matches!(
            self.cfg.kind,
            WidgetKind::Folder | WidgetKind::Dirs | WidgetKind::Todo
        ) && !self.cfg.collapsed;
        if !resizable || self.cfg.locked {
            return None;
        }
        let w = self.cfg.w;
        let h = kinds::effective_height(&self.cfg);
        if cx >= w - 16 && cy >= h - 16 {
            return Some(ResizeEdge::BottomRight);
        }
        let m = 8;
        let left = cx <= m;
        let right = cx >= w - m;
        let top = cy <= m;
        let bottom = cy >= h - m;
        match (left, right, top, bottom) {
            (true, _, true, _) => Some(ResizeEdge::TopLeft),
            (_, true, true, _) => Some(ResizeEdge::TopRight),
            (true, _, _, true) => Some(ResizeEdge::BottomLeft),
            (_, true, _, true) => Some(ResizeEdge::BottomRight),
            (true, _, _, _) => Some(ResizeEdge::Left),
            (_, true, _, _) => Some(ResizeEdge::Right),
            (_, _, true, _) => Some(ResizeEdge::Top),
            (_, _, _, true) => Some(ResizeEdge::Bottom),
            _ => None,
        }
    }

    /// 精确设置光标：四边/四角=拉伸双箭头；标题栏=移动十字标；其余内容区=标准箭头。
    fn update_cursor(&self) -> bool {
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() {
                return false;
            }
            let mut client = pt;
            let _ = ScreenToClient(self.hwnd, &mut client);

            let cursor_id = if let Some(edge) = self.hit_test_resize(client.x, client.y) {
                match edge {
                    ResizeEdge::TopLeft | ResizeEdge::BottomRight => IDC_SIZENWSE,
                    ResizeEdge::TopRight | ResizeEdge::BottomLeft => IDC_SIZENESW,
                    ResizeEdge::Left | ResizeEdge::Right => IDC_SIZEWE,
                    ResizeEdge::Top | ResizeEdge::Bottom => IDC_SIZENS,
                }
            } else if self.is_collapse_button(client.x, client.y)
                || kinds::dirs_back_btn_hit(&self.cfg, &self.state, client.x, client.y)
                || kinds::dirs_view_btn_hit(&self.cfg, client.x, client.y)
                || kinds::dirs_open_btn_hit(&self.cfg, client.x, client.y)
                || kinds::dirs_hit_test(&self.cfg, &self.state, client.x, client.y).is_some()
            {
                IDC_HAND
            } else if !self.cfg.locked && self.is_header_move_zone(client.x, client.y) {
                IDC_SIZEALL
            } else {
                IDC_ARROW
            };

            if let Ok(cur) = LoadCursorW(None, cursor_id) {
                SetCursor(cur);
                return true;
            }
        }
        false
    }

    fn is_collapse_button(&self, cx: i32, cy: i32) -> bool {
        matches!(
            self.cfg.kind,
            WidgetKind::Folder | WidgetKind::Dirs | WidgetKind::Todo
        ) && cy >= 0
            && cy <= kinds::FOLDER_HEADER_H
            && cx >= self.cfg.w - kinds::FOLDER_TOGGLE_W
            && cx <= self.cfg.w
    }

    fn is_header_move_zone(&self, cx: i32, cy: i32) -> bool {
        match self.cfg.kind {
            WidgetKind::Folder => {
                cy >= 0 && cy <= kinds::FOLDER_HEADER_H && !self.is_collapse_button(cx, cy)
            }
            WidgetKind::Dirs => {
                cy >= 0
                    && cy <= kinds::DIRS_HEADER_H
                    && !self.is_collapse_button(cx, cy)
                    && !kinds::dirs_back_btn_hit(&self.cfg, &self.state, cx, cy)
                    && !kinds::dirs_view_btn_hit(&self.cfg, cx, cy)
                    && !kinds::dirs_open_btn_hit(&self.cfg, cx, cy)
            }
            WidgetKind::Todo => {
                cy >= 0 && cy <= kinds::FOLDER_HEADER_H && !self.is_collapse_button(cx, cy)
            }
            WidgetKind::Note => cy >= 0 && cy <= 36 && cx >= 0 && cx <= self.cfg.w,
            _ => true,
        }
    }

    /// 切换小工具的卷起 / 展开状态（分组框卷起时同时将组内图标暂存至屏外，展开时召回并重排）。
    fn toggle_collapse(&mut self) {
        match self.cfg.kind {
            WidgetKind::Folder => {
                if !self.cfg.collapsed {
                    let fences = self.all_fence_rects();
                    let (count, names) = desktop_icons::arrange_items_in_fence(
                        self.index,
                        &fences,
                        kinds::FOLDER_HEADER_H,
                    );
                    if !names.is_empty() || count == 0 {
                        self.cfg.items = names;
                    }
                    self.cfg.collapsed = true;
                    desktop_icons::park_items_offscreen(&self.cfg.items);
                    self.live_icon_count = self.cfg.items.len();
                } else {
                    self.cfg.collapsed = false;
                    if !self.cfg.items.is_empty() {
                        let _ = desktop_icons::recall_items_to_fence(
                            &self.cfg.items,
                            self.screen_rect(),
                            kinds::FOLDER_HEADER_H,
                        );
                    }
                    let fences = self.all_fence_rects();
                    let (count, names) = desktop_icons::arrange_items_in_fence(
                        self.index,
                        &fences,
                        kinds::FOLDER_HEADER_H,
                    );
                    self.live_icon_count = count;
                    if !names.is_empty() || self.cfg.items.is_empty() {
                        self.cfg.items = names;
                    }
                }
                self.persist_self();
                self.render();
            }
            WidgetKind::Dirs | WidgetKind::Todo => {
                self.cfg.collapsed = !self.cfg.collapsed;
                self.persist_self();
                self.render();
            }
            _ => {}
        }
    }

    fn begin_pointer(&mut self, lparam: LPARAM) {
        let cx = (lparam.0 & 0xFFFF) as i16 as i32;
        let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        if self.is_collapse_button(cx, cy) {
            self.toggle_collapse();
            return;
        }
        if kinds::dirs_back_btn_hit(&self.cfg, &self.state, cx, cy) {
            if kinds::dir_go_up(&mut self.state) {
                self.render();
            }
            return;
        }
        if kinds::dirs_view_btn_hit(&self.cfg, cx, cy) {
            self.toggle_dir_view();
            return;
        }
        if kinds::dirs_open_btn_hit(&self.cfg, cx, cy) {
            let cur = kinds::dir_current_path(&self.cfg, &self.state);
            open_folder_in_explorer(&cur);
            return;
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        if let Some(edge) = self.hit_test_resize(cx, cy) {
            let (fence_icons, spacing) = if self.cfg.kind == WidgetKind::Folder {
                let fences = self.all_fence_rects();
                (
                    desktop_icons::capture_items_in_fence(
                        self.index,
                        &fences,
                        kinds::FOLDER_HEADER_H,
                        &self.cfg.items,
                    ),
                    desktop_icons::fence_grid_spacing(),
                )
            } else {
                (DesktopIconSnapshot::empty(), POINT { x: 80, y: 88 })
            };
            self.drag = Some(DragAction::Resize {
                edge,
                start_pt: (pt.x, pt.y),
                start_rect: (self.cfg.x, self.cfg.y, self.cfg.w, self.cfg.h),
                fence_icons,
                spacing,
            });
        } else {
            let fence_icons =
                if self.cfg.kind == WidgetKind::Folder && !self.cfg.locked && !self.cfg.collapsed {
                    let fences = self.all_fence_rects();
                    desktop_icons::capture_items_in_fence(
                        self.index,
                        &fences,
                        kinds::FOLDER_HEADER_H,
                        &self.cfg.items,
                    )
                } else {
                    DesktopIconSnapshot::empty()
                };
            self.drag = Some(DragAction::Move {
                offset: (cx, cy),
                start_pt: (pt.x, pt.y),
                start_xy: (self.cfg.x, self.cfg.y),
                moved: false,
                fence_icons,
                last_sync: Instant::now() - Duration::from_secs(1),
            });
        }
        crate::win::set_capture(self.hwnd);
    }

    fn move_pointer(&mut self) {
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() {
                return;
            }
        }
        let mut need_move_windows = false;
        let mut need_render = false;

        match &mut self.drag {
            Some(DragAction::Move {
                offset: (ox, oy),
                start_pt: (sx, sy),
                start_xy: (orig_x, orig_y),
                moved,
                fence_icons,
                last_sync,
            }) => {
                if !*moved && ((pt.x - *sx).abs() > 4 || (pt.y - *sy).abs() > 4) {
                    *moved = true;
                }
                if *moved && !self.cfg.locked {
                    let nx = pt.x - *ox;
                    let ny = pt.y - *oy;
                    if nx != self.cfg.x || ny != self.cfg.y {
                        self.cfg.x = nx;
                        self.cfg.y = ny;
                        need_move_windows = true;
                        let now = Instant::now();
                        if !fence_icons.is_empty()
                            && now.duration_since(*last_sync) >= Duration::from_millis(16)
                        {
                            *last_sync = now;
                            let target_rect = RECT {
                                left: self.cfg.x,
                                top: self.cfg.y,
                                right: self.cfg.x + self.cfg.w,
                                bottom: self.cfg.y + kinds::effective_height(&self.cfg),
                            };
                            fence_icons.apply_delta(
                                nx - *orig_x,
                                ny - *orig_y,
                                target_rect,
                                kinds::FOLDER_HEADER_H,
                            );
                        }
                    }
                }
            }
            Some(DragAction::Resize {
                edge,
                start_pt: (sx, sy),
                start_rect: (rx, ry, rw, rh),
                fence_icons,
                spacing,
            }) => {
                let dx = pt.x - *sx;
                let dy = pt.y - *sy;
                let mut nx = *rx;
                let mut ny = *ry;
                let mut nw = *rw;
                let mut nh = *rh;

                let min_h_for_w = |w: i32| -> i32 {
                    let count = fence_icons.len();
                    if count == 0 {
                        return MIN_FOLDER_H;
                    }
                    let inner_w = (w - desktop_icons::FENCE_PAD_X * 2).max(spacing.x);
                    let cols = (inner_w / spacing.x).max(1) as usize;
                    let rows = (count + cols - 1) / cols;
                    (kinds::FOLDER_HEADER_H
                        + desktop_icons::FENCE_PAD_TOP
                        + (rows as i32) * spacing.y
                        + 10)
                    .max(MIN_FOLDER_H)
                };

                match *edge {
                    ResizeEdge::Right => {
                        nw = (*rw + dx).max(MIN_FOLDER_W);
                        nh = nh.max(min_h_for_w(nw));
                    }
                    ResizeEdge::Bottom => {
                        nh = (*rh + dy).max(min_h_for_w(nw));
                    }
                    ResizeEdge::BottomRight => {
                        nw = (*rw + dx).max(MIN_FOLDER_W);
                        nh = (*rh + dy).max(min_h_for_w(nw));
                    }
                    ResizeEdge::Left => {
                        nw = (*rw - dx).max(MIN_FOLDER_W);
                        nx = *rx + (*rw - nw);
                        nh = nh.max(min_h_for_w(nw));
                    }
                    ResizeEdge::Top => {
                        nh = (*rh - dy).max(min_h_for_w(nw));
                        ny = *ry + (*rh - nh);
                    }
                    ResizeEdge::TopLeft => {
                        nw = (*rw - dx).max(MIN_FOLDER_W);
                        nx = *rx + (*rw - nw);
                        nh = (*rh - dy).max(min_h_for_w(nw));
                        ny = *ry + (*rh - nh);
                    }
                    ResizeEdge::TopRight => {
                        nw = (*rw + dx).max(MIN_FOLDER_W);
                        nh = (*rh - dy).max(min_h_for_w(nw));
                        ny = *ry + (*rh - nh);
                    }
                    ResizeEdge::BottomLeft => {
                        nw = (*rw - dx).max(MIN_FOLDER_W);
                        nx = *rx + (*rw - nw);
                        nh = (*rh + dy).max(min_h_for_w(nw));
                    }
                }
                if (nx, ny, nw, nh) != (self.cfg.x, self.cfg.y, self.cfg.w, self.cfg.h) {
                    self.cfg.x = nx;
                    self.cfg.y = ny;
                    self.cfg.w = nw;
                    self.cfg.h = nh;
                    need_render = true;
                }
            }
            None => {}
        }

        if need_move_windows {
            let (px, py) = self.parent_client_pos();
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOP,
                    px,
                    py,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            if !self.cfg.collapsed && !self.quick_hidden {
                if let Some(bh) = self.backdrop_hwnd {
                    let (bx, by) = self.backdrop_client_pos();
                    unsafe {
                        let _ = SetWindowPos(
                            bh,
                            HWND_TOP,
                            bx,
                            by,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                        );
                    }
                }
                if self.cfg.kind == WidgetKind::Folder {
                    crate::app::sync_fence_backdrops();
                }
            }
        }
        if need_render {
            self.render();
        }
    }

    fn end_pointer(&mut self) {
        let Some(action) = self.drag.take() else {
            return;
        };
        unsafe {
            let _ = ReleaseCapture();
        }
        let (cx, cy) = match action {
            DragAction::Resize { fence_icons, .. } => {
                if self.cfg.kind == WidgetKind::Folder && !self.cfg.collapsed {
                    if !fence_icons.is_empty() {
                        fence_icons.arrange_in_fence(self.screen_rect(), kinds::FOLDER_HEADER_H);
                    }
                    let fences = self.all_fence_rects();
                    let (count, names) = desktop_icons::arrange_items_in_fence(
                        self.index,
                        &fences,
                        kinds::FOLDER_HEADER_H,
                    );
                    self.live_icon_count = count;
                    self.cfg.items = names;
                    self.render();
                }
                self.persist_self();
                return;
            }
            DragAction::Move {
                moved: true,
                start_xy: (orig_x, orig_y),
                fence_icons,
                ..
            } => {
                if !self.cfg.locked {
                    if self.cfg.kind == WidgetKind::Folder && !self.cfg.collapsed {
                        if !fence_icons.is_empty() {
                            fence_icons.apply_delta(
                                self.cfg.x - orig_x,
                                self.cfg.y - orig_y,
                                self.screen_rect(),
                                kinds::FOLDER_HEADER_H,
                            );
                        }
                        let fences = self.all_fence_rects();
                        let (count, names) = desktop_icons::arrange_items_in_fence(
                            self.index,
                            &fences,
                            kinds::FOLDER_HEADER_H,
                        );
                        self.live_icon_count = count;
                        self.cfg.items = names;
                        self.render();
                    }
                    self.persist_self();
                }
                return;
            }
            DragAction::Move {
                offset,
                moved: false,
                ..
            } => offset,
        };

        if let Some(todo_idx) = kinds::todo_hit_test(&self.cfg, cx, cy) {
            if self.cfg.done.len() < self.cfg.items.len() {
                self.cfg.done.resize(self.cfg.items.len(), false);
            }
            self.cfg.done[todo_idx] = !self.cfg.done[todo_idx];
            self.persist_self();
            self.render();
            return;
        }
    }

    fn on_mouse_wheel(&mut self, wparam: WPARAM) {
        if self.cfg.kind != WidgetKind::Dirs {
            return;
        }
        let delta = ((wparam.0 >> 16) as u16) as i16;
        let step = if delta > 0 { -1 } else { 1 };
        if kinds::dir_scroll(&self.cfg, &mut self.state, step) {
            self.render();
        }
    }

    fn toggle_dir_view(&mut self) {
        if self.cfg.kind != WidgetKind::Dirs {
            return;
        }
        self.cfg.dir_view = match self.cfg.dir_view {
            DirViewMode::Grid => DirViewMode::List,
            DirViewMode::List => DirViewMode::Grid,
        };
        if let WidgetState::DirBrowse { scroll, .. } = &mut self.state {
            *scroll = 0;
        }
        self.persist_self();
        self.render();
    }

    fn on_double_click(&mut self, lparam: LPARAM) {
        let cx = (lparam.0 & 0xFFFF) as i16 as i32;
        let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        match self.cfg.kind {
            WidgetKind::Note => self.edit_note_dialog(),
            WidgetKind::Todo
                if !self.is_collapse_button(cx, cy)
                    && kinds::todo_hit_test(&self.cfg, cx, cy).is_none() =>
            {
                self.edit_todo_dialog();
            }
            WidgetKind::Dirs => {
                if cy <= kinds::DIRS_HEADER_H
                    && !self.is_collapse_button(cx, cy)
                    && !kinds::dirs_back_btn_hit(&self.cfg, &self.state, cx, cy)
                    && !kinds::dirs_view_btn_hit(&self.cfg, cx, cy)
                    && !kinds::dirs_open_btn_hit(&self.cfg, cx, cy)
                {
                    self.pick_bound_dir_dialog();
                } else if let Some(entry) = kinds::dirs_hit_test(&self.cfg, &self.state, cx, cy) {
                    open_folder_in_explorer(&entry.path);
                }
            }
            WidgetKind::Folder
                if cy <= kinds::FOLDER_HEADER_H && !self.is_collapse_button(cx, cy) =>
            {
                self.rename_folder_dialog();
            }
            _ => {}
        }
    }

    fn on_timer(&mut self) {
        // 单独隐藏的部件完全跳过周期任务（不排图标、不重绘）
        if self.cfg.hidden {
            return;
        }
        match self.cfg.kind {
            WidgetKind::Note | WidgetKind::Dirs => {}
            WidgetKind::Folder => {
                if self.drag.is_some() || self.quick_hidden {
                    return;
                }
                // 左键按下期间不干预，避免在用户拖拽桌面图标中途打断
                let lbutton_down = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
                if lbutton_down {
                    return;
                }
                if self.cfg.collapsed {
                    if !self.cfg.items.is_empty() {
                        desktop_icons::park_items_offscreen(&self.cfg.items);
                    }
                    return;
                }
                let fences = self.all_fence_rects();
                let (count, names) = desktop_icons::arrange_items_in_fence(
                    self.index,
                    &fences,
                    kinds::FOLDER_HEADER_H,
                );
                let items_changed = names != self.cfg.items;
                if items_changed {
                    self.cfg.items = names;
                    self.persist_self();
                }
                if count != self.live_icon_count {
                    self.live_icon_count = count;
                    self.render();
                }
            }
            _ => self.render(),
        }
    }

    fn edit_todo_dialog(&mut self) {
        let cur_title = if self.cfg.title.trim().is_empty() {
            "待办事项"
        } else {
            self.cfg.title.as_str()
        };
        let body = self.cfg.items.join("\n");
        if let Some((new_title, new_body)) = show_edit_dialog(
            self.hwnd,
            "编辑待办事项（每行一条）",
            cur_title,
            Some(body.as_str()),
        ) {
            self.cfg.title = if new_title.trim().is_empty() {
                "待办事项".to_string()
            } else {
                new_title.trim().to_string()
            };
            let prev_items = std::mem::take(&mut self.cfg.items);
            let prev_done = std::mem::take(&mut self.cfg.done);
            let new_items: Vec<String> = new_body
                .lines()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let mut new_done = Vec::with_capacity(new_items.len());
            for item in &new_items {
                let was_done = prev_items
                    .iter()
                    .enumerate()
                    .find(|(_, old)| *old == item)
                    .and_then(|(i, _)| prev_done.get(i).copied())
                    .unwrap_or(false);
                new_done.push(was_done);
            }
            self.cfg.items = new_items;
            self.cfg.done = new_done;
            self.persist_self();
            self.render();
        }
    }

    fn edit_note_dialog(&mut self) {
        let cur_title = if self.cfg.title.is_empty() {
            "记事本"
        } else {
            self.cfg.title.as_str()
        };
        if let Some((new_title, new_body)) = show_edit_dialog(
            self.hwnd,
            "编辑记事本",
            cur_title,
            Some(self.cfg.note.as_str()),
        ) {
            self.cfg.title = if new_title.trim().is_empty() {
                "记事本".to_string()
            } else {
                new_title.trim().to_string()
            };
            self.cfg.note = new_body;
            self.persist_self();
            self.render();
        }
    }

    fn rename_folder_dialog(&mut self) {
        let cur_title = if self.cfg.title.is_empty() {
            "常用工具"
        } else {
            self.cfg.title.as_str()
        };
        if let Some((new_title, _)) =
            show_edit_dialog(self.hwnd, "重命名图标分组框", cur_title, None)
        {
            if !new_title.trim().is_empty() {
                self.cfg.title = new_title.trim().to_string();
                self.persist_self();
                self.render();
            }
        }
    }

    fn pick_bound_dir_dialog(&mut self) {
        if let Some(dir) = pick_folder_dialog(self.hwnd) {
            let trimmed = dir.trim().to_string();
            if !trimmed.is_empty() {
                let name = Path::new(&trimmed)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("文件夹")
                    .to_string();
                self.cfg.note = trimmed;
                self.cfg.title = name;
                kinds::dir_refresh(&self.cfg, &mut self.state);
                self.persist_self();
                self.render();
            }
        }
    }

    fn pick_custom_color(&mut self, target: u8) {
        let cur = match target {
            0 => {
                if self.cfg.header_color != 0 {
                    self.cfg.header_color
                } else {
                    0xFFF4_F7FB
                }
            }
            1 => {
                if self.cfg.border_color != 0 {
                    self.cfg.border_color
                } else {
                    0xFFF8_FAFC
                }
            }
            _ => {
                if self.cfg.bg_color != 0 {
                    self.cfg.bg_color
                } else {
                    0xFFF8_FAFC
                }
            }
        };
        if let Some(chosen) = pick_color_dialog(self.hwnd, cur) {
            match target {
                0 => self.cfg.header_color = chosen,
                1 => self.cfg.border_color = chosen,
                _ => self.cfg.bg_color = chosen,
            }
            self.persist_self();
            self.render();
        }
    }

    fn show_context_menu(&mut self) {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            let menu = match CreatePopupMenu() {
                Ok(m) => m,
                Err(e) => {
                    log_error(&format!("创建菜单失败: {e:?}"));
                    return;
                }
            };

            match self.cfg.kind {
                WidgetKind::Note => {
                    let t_edit = wide("编辑内容...");
                    let _ = AppendMenuW(menu, MF_STRING, CMD_NOTE_EDIT, PCWSTR(t_edit.as_ptr()));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                WidgetKind::Todo => {
                    let t_edit = wide("编辑待办事项...");
                    let t_clear = wide("清除已完成项");
                    let t_col = wide(if self.cfg.collapsed { "展开" } else { "卷起" });
                    let _ = AppendMenuW(menu, MF_STRING, CMD_TODO_EDIT, PCWSTR(t_edit.as_ptr()));
                    let _ = AppendMenuW(
                        menu,
                        MF_STRING,
                        CMD_TODO_CLEAR_DONE,
                        PCWSTR(t_clear.as_ptr()),
                    );
                    let _ =
                        AppendMenuW(menu, MF_STRING, CMD_FOLDER_COLLAPSE, PCWSTR(t_col.as_ptr()));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                WidgetKind::Dirs => {
                    let t_view = wide(match self.cfg.dir_view {
                        DirViewMode::Grid => "切换为列表视图",
                        DirViewMode::List => "切换为图标视图",
                    });
                    let t_col = wide(if self.cfg.collapsed { "展开" } else { "卷起" });
                    let t_pick = wide("选择文件夹...");
                    let t_open = wide("在资源管理器中打开");
                    let t_refresh = wide("刷新");
                    let _ = AppendMenuW(
                        menu,
                        MF_STRING,
                        CMD_DIRS_TOGGLE_VIEW,
                        PCWSTR(t_view.as_ptr()),
                    );
                    let _ =
                        AppendMenuW(menu, MF_STRING, CMD_FOLDER_COLLAPSE, PCWSTR(t_col.as_ptr()));
                    let _ = AppendMenuW(menu, MF_STRING, CMD_DIRS_PICK, PCWSTR(t_pick.as_ptr()));
                    let _ = AppendMenuW(menu, MF_STRING, CMD_DIRS_OPEN, PCWSTR(t_open.as_ptr()));
                    let _ =
                        AppendMenuW(menu, MF_STRING, CMD_DIRS_REFRESH, PCWSTR(t_refresh.as_ptr()));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                WidgetKind::Folder => {
                    let t_collapse = wide(if self.cfg.collapsed {
                        "展开分组"
                    } else {
                        "卷起分组"
                    });
                    let t_arrange = wide("整理框内图标（网格对齐）");
                    let t_rename = wide("重命名分组...");
                    let _ = AppendMenuW(
                        menu,
                        MF_STRING,
                        CMD_FOLDER_COLLAPSE,
                        PCWSTR(t_collapse.as_ptr()),
                    );
                    if !self.cfg.collapsed {
                        let _ = AppendMenuW(
                            menu,
                            MF_STRING,
                            CMD_FOLDER_ARRANGE,
                            PCWSTR(t_arrange.as_ptr()),
                        );
                    }
                    let _ = AppendMenuW(
                        menu,
                        MF_STRING,
                        CMD_FOLDER_RENAME,
                        PCWSTR(t_rename.as_ptr()),
                    );
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                _ => {}
            }

            if matches!(
                self.cfg.kind,
                WidgetKind::Folder | WidgetKind::Dirs | WidgetKind::Note | WidgetKind::Todo
            ) {
                let t_hdr_col = wide("自定义标题栏颜色...");
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_COLOR_HEADER,
                    PCWSTR(t_hdr_col.as_ptr()),
                );
            }
            let t_bdr_col = wide("自定义边框颜色...");
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                CMD_COLOR_BORDER,
                PCWSTR(t_bdr_col.as_ptr()),
            );
            let t_bg_col = wide("自定义底色...");
            let _ = AppendMenuW(menu, MF_STRING, CMD_COLOR_BG, PCWSTR(t_bg_col.as_ptr()));
            if self.cfg.header_color != 0 || self.cfg.border_color != 0 || self.cfg.bg_color != 0 {
                let t_rst_col = wide("恢复默认配色");
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_COLOR_RESET,
                    PCWSTR(t_rst_col.as_ptr()),
                );
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let lock_flags =
                MENU_ITEM_FLAGS(MF_STRING.0 | if self.cfg.locked { MF_CHECKED.0 } else { 0 });
            let t_lock = wide("锁定位置");
            let _ = AppendMenuW(menu, lock_flags, CMD_TOGGLE_LOCK, PCWSTR(t_lock.as_ptr()));

            if self.cfg.kind != WidgetKind::Folder {
                let top_flags =
                    MENU_ITEM_FLAGS(MF_STRING.0 | if self.cfg.on_top { MF_CHECKED.0 } else { 0 });
                let t_top = wide("显示在最前");
                let _ = AppendMenuW(menu, top_flags, CMD_TOGGLE_TOP, PCWSTR(t_top.as_ptr()));
            }

            let t_remove = wide(if self.cfg.kind == WidgetKind::Folder {
                "移除此分组框"
            } else {
                "移除此部件"
            });
            let t_hide = wide("隐藏此部件");
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_HIDE_SELF, PCWSTR(t_hide.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, CMD_REMOVE, PCWSTR(t_remove.as_ptr()));

            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_LEFTALIGN,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
        }
    }

    fn handle_command(&mut self, cmd: usize) {
        match cmd {
            CMD_NOTE_EDIT => {
                self.edit_note_dialog();
                return;
            }
            CMD_TODO_EDIT => {
                self.edit_todo_dialog();
                return;
            }
            CMD_TODO_CLEAR_DONE => {
                let mut kept_items = Vec::new();
                let mut kept_done = Vec::new();
                for (i, item) in self.cfg.items.drain(..).enumerate() {
                    let done = self.cfg.done.get(i).copied().unwrap_or(false);
                    if !done {
                        kept_items.push(item);
                        kept_done.push(false);
                    }
                }
                self.cfg.items = kept_items;
                self.cfg.done = kept_done;
                self.persist_self();
                self.render();
                return;
            }
            CMD_DIRS_PICK => {
                self.pick_bound_dir_dialog();
                return;
            }
            CMD_DIRS_OPEN => {
                let cur = kinds::dir_current_path(&self.cfg, &self.state);
                open_folder_in_explorer(&cur);
                return;
            }
            CMD_DIRS_TOGGLE_VIEW => {
                self.toggle_dir_view();
                return;
            }
            CMD_DIRS_REFRESH => {
                kinds::dir_refresh(&self.cfg, &mut self.state);
                self.render();
                return;
            }
            CMD_COLOR_HEADER => {
                self.pick_custom_color(0);
                return;
            }
            CMD_COLOR_BORDER => {
                self.pick_custom_color(1);
                return;
            }
            CMD_COLOR_BG => {
                self.pick_custom_color(2);
                return;
            }
            CMD_COLOR_RESET => {
                self.cfg.header_color = 0;
                self.cfg.border_color = 0;
                self.cfg.bg_color = 0;
                self.persist_self();
                self.render();
                return;
            }
            CMD_FOLDER_COLLAPSE => {
                self.toggle_collapse();
                return;
            }
            CMD_FOLDER_ARRANGE => {
                if !self.cfg.collapsed {
                    let fences = self.all_fence_rects();
                    let (count, names) = desktop_icons::arrange_items_in_fence(
                        self.index,
                        &fences,
                        kinds::FOLDER_HEADER_H,
                    );
                    self.live_icon_count = count;
                    self.cfg.items = names;
                    self.persist_self();
                    self.render();
                }
                return;
            }
            CMD_FOLDER_RENAME => {
                self.rename_folder_dialog();
                return;
            }
            CMD_TOGGLE_LOCK => {
                self.cfg.locked = !self.cfg.locked;
                self.render();
            }
            CMD_TOGGLE_TOP => self.cfg.on_top = !self.cfg.on_top,
            CMD_HIDE_SELF => {
                self.cfg.hidden = true;
                self.persist_self();
                self.sync_visibility();
                log_info(&format!(
                    "已隐藏第 {} 个桌面小部件（{}）",
                    self.index + 1,
                    self.cfg.kind.label()
                ));
                return;
            }
            CMD_REMOVE => {
                self.events
                    .lock()
                    .unwrap()
                    .push(WidgetEvent::Remove(self.index));
                unsafe {
                    PostMessageW(
                        crate::app::main_hwnd(),
                        crate::app::WM_PUMP,
                        WPARAM(0),
                        LPARAM(0),
                    )
                    .ok();
                }
                return;
            }
            _ => return,
        }
        self.persist_self();
        self.apply_z_order();
    }

    pub fn destroy(&mut self) {
        if let Some(bh) = self.backdrop_hwnd.take() {
            unsafe {
                let _ = DestroyWindow(bh);
            }
        }
        self.backdrop_surface = None;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_REDRAW);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe fn attach_as_desktop_child(hwnd: HWND, parent: HWND) {
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
    let new_style = (style & !WS_POPUP.0) | WS_CHILD.0;
    if new_style != style {
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);
    }
    let _ = SetParent(hwnd, parent);
}

unsafe fn detach_to_popup(hwnd: HWND) {
    let _ = SetParent(hwnd, HWND(std::ptr::null_mut()));
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
    let new_style = (style & !WS_CHILD.0) | WS_POPUP.0;
    if new_style != style {
        SetWindowLongPtrW(hwnd, GWL_STYLE, new_style as isize);
    }
}

fn present_layered(hwnd: HWND, surface: &Surface, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let screen = GetDC(HWND(std::ptr::null_mut()));
        let size = SIZE { cx: w, cy: h };
        let dst = POINT { x, y };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let result = UpdateLayeredWindow(
            hwnd,
            screen,
            Some(&dst),
            Some(&size),
            surface.dc(),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        ReleaseDC(HWND(std::ptr::null_mut()), screen);
        if result.is_err() {
            log_error(&format!("UpdateLayeredWindow 失败: {result:?}"));
        }
    }
}

// ---------------------------------------------------------------- 旧版 vault 迁移还原

fn user_desktop_dir() -> Option<PathBuf> {
    unsafe {
        if let Ok(raw) = SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None) {
            let s = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0 as *const c_void));
            if let Some(p) = s.filter(|p| !p.is_empty()) {
                return Some(PathBuf::from(p));
            }
        }
    }
    std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Desktop"))
}

fn vault_root_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("DeskFX").join("vault")
}

/// 启动时自动将旧版本曾移入 `%APPDATA%\DeskFX\vault` 的桌面文件安全还原回用户桌面，并恢复系统桌面图标显示。
pub fn restore_legacy_vault_items() {
    let vault = vault_root_dir();
    let mut restored_any = false;
    if let Ok(slots) = std::fs::read_dir(&vault) {
        for slot in slots.flatten() {
            let slot_path = slot.path();
            if slot_path.is_dir() {
                if let Ok(entries) = std::fs::read_dir(&slot_path) {
                    for entry in entries.flatten() {
                        restore_from_vault(&entry.path().to_string_lossy());
                        restored_any = true;
                    }
                }
                let _ = std::fs::remove_dir(&slot_path);
            } else {
                restore_from_vault(&slot_path.to_string_lossy());
                restored_any = true;
            }
        }
    }
    if restored_any {
        let _ = crate::win::set_system_desktop_icon_hidden(CLSID_THIS_PC, false);
        let _ = crate::win::set_system_desktop_icon_hidden(CLSID_RECYCLE_BIN, false);
        unsafe {
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
    }
}

/// 兼容旧配置路径：若条目仍在 `vault` 目录中，安全移回用户桌面。
pub fn restore_from_vault(raw_path: &str) {
    let src = Path::new(raw_path);
    let vault = vault_root_dir();
    let p_norm = src.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let v_norm = vault
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    if !p_norm.starts_with(&v_norm) || !src.exists() {
        return;
    }
    let Some(desktop) = user_desktop_dir() else {
        return;
    };
    let Some(file_name) = src.file_name() else {
        return;
    };
    let mut dst = desktop.join(file_name);
    if dst.exists() {
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "item".to_string());
        let ext = src.extension().map(|e| e.to_string_lossy().to_string());
        for idx in 2..1000u32 {
            let candidate = match &ext {
                Some(e) => desktop.join(format!("{stem} ({idx}).{e}")),
                None => desktop.join(format!("{stem} ({idx})")),
            };
            if !candidate.exists() {
                dst = candidate;
                break;
            }
        }
    }
    if let Err(e) = std::fs::rename(src, &dst) {
        log_warn(&format!("还原桌面文件失败 ({raw_path}): {e}"));
        return;
    }
    if let Some(parent) = src.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    let w = wide(&desktop.to_string_lossy());
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEDIR,
            SHCNF_PATHW,
            Some(w.as_ptr() as *const c_void),
            None,
        );
    }
}

// ---------------------------------------------------------------- 轻量浅色编辑弹窗

const IDC_EDIT_TITLE: isize = 201;
const IDC_EDIT_BODY: isize = 202;
const IDC_EDIT_SAVE: isize = 203;
const IDC_EDIT_CANCEL: isize = 204;

struct EditorDialogState {
    hwnd_title: HWND,
    hwnd_body: Option<HWND>,
    bg_brush: HBRUSH,
    edit_brush: HBRUSH,
    font: HFONT,
    accepted: bool,
    result_title: String,
    result_body: String,
    closed: bool,
}

unsafe fn read_control_text(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let n = GetWindowTextW(hwnd, &mut buf);
    from_wide(&buf[..n.max(0) as usize])
}

/// 弹出轻量浅色编辑窗：当 `initial_body` 为 `Some` 时显示标题 + 多行正文；为 `None` 时仅编辑标题。
fn show_edit_dialog(
    owner: HWND,
    caption: &str,
    initial_title: &str,
    initial_body: Option<&str>,
) -> Option<(String, String)> {
    unsafe {
        let cls = wide(EDITOR_CLASS);
        let bg_brush = CreateSolidBrush(COLORREF(0x00FB_F8F6)); // #F6F8FB
        let edit_brush = CreateSolidBrush(COLORREF(0x00FF_FFFF)); // #FFFFFF
        let font_name = wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -14,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(editor_wnd_proc),
            hInstance: crate::win::module_instance(),
            hIcon: crate::win::load_app_icon(0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH::default(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let multiline = initial_body.is_some();
        let w = 420;
        let h = if multiline { 330 } else { 145 };
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let x = (pt.x - w / 2).max(40);
        let y = (pt.y - h / 2).max(40);

        let mut state = Box::new(EditorDialogState {
            hwnd_title: HWND(std::ptr::null_mut()),
            hwnd_body: None,
            bg_brush,
            edit_brush,
            font,
            accepted: false,
            result_title: initial_title.to_string(),
            result_body: initial_body.unwrap_or("").to_string(),
            closed: false,
        });

        let cap_w = wide(caption);
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR(cap_w.as_ptr()),
            WINDOW_STYLE((WS_CAPTION.0 | WS_SYSMENU.0 | WS_POPUP.0) as u32),
            x,
            y,
            w,
            h,
            owner,
            None,
            crate::win::module_instance(),
            Some(&mut *state as *mut EditorDialogState as *mut c_void),
        ) {
            Ok(h) => h,
            Err(_) => {
                let _ = DeleteObject(bg_brush);
                let _ = DeleteObject(edit_brush);
                let _ = DeleteObject(font);
                return None;
            }
        };

        let dark: BOOL = BOOL(0);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            std::mem::size_of_val(&corner) as u32,
        );

        let hinst = crate::win::module_instance();
        let mk_label = |text: &str, lx: i32, ly: i32, lw: i32, lh: i32| {
            let t = wide(text);
            if let Ok(c) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(t.as_ptr()),
                WINDOW_STYLE((WS_CHILD.0 | WS_VISIBLE.0) as u32),
                lx,
                ly,
                lw,
                lh,
                hwnd,
                None,
                hinst,
                None,
            ) {
                SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        };

        mk_label("标题：", 16, 16, 60, 22);
        if let Ok(c) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR::null(),
            WINDOW_STYLE(
                (WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32)
                    as u32,
            ),
            72,
            14,
            320,
            26,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(IDC_EDIT_TITLE as *mut c_void),
            hinst,
            None,
        ) {
            SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            let t = wide(initial_title);
            let _ = SetWindowTextW(c, PCWSTR(t.as_ptr()));
            state.hwnd_title = c;
        }

        let btn_y = if let Some(body) = initial_body {
            mk_label("内容：", 16, 52, 60, 22);
            if let Ok(c) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                PCWSTR::null(),
                WINDOW_STYLE(
                    (WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_BORDER.0
                        | WS_TABSTOP.0
                        | WS_VSCROLL.0
                        | ES_MULTILINE as u32
                        | ES_AUTOVSCROLL as u32
                        | ES_WANTRETURN as u32) as u32,
                ),
                16,
                76,
                376,
                168,
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::HMENU(IDC_EDIT_BODY as *mut c_void),
                hinst,
                None,
            ) {
                SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
                let crlf = body.replace("\r\n", "\n").replace('\n', "\r\n");
                let t = wide(&crlf);
                let _ = SetWindowTextW(c, PCWSTR(t.as_ptr()));
                state.hwnd_body = Some(c);
            }
            256
        } else {
            60
        };

        let t_save = wide("保存");
        if let Ok(c) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            PCWSTR(t_save.as_ptr()),
            WINDOW_STYLE(
                (WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32) as u32,
            ),
            216,
            btn_y,
            82,
            28,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(IDC_EDIT_SAVE as *mut c_void),
            hinst,
            None,
        ) {
            SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }

        let t_cancel = wide("取消");
        if let Ok(c) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            PCWSTR(t_cancel.as_ptr()),
            WINDOW_STYLE((WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_PUSHBUTTON as u32) as u32),
            310,
            btn_y,
            82,
            28,
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::HMENU(IDC_EDIT_CANCEL as *mut c_void),
            hinst,
            None,
        ) {
            SendMessageW(c, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        }

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if let Some(body_hwnd) = state.hwnd_body {
            let _ = SetFocus(body_hwnd);
        } else {
            let _ = SetFocus(state.hwnd_title);
        }

        let mut msg = MSG::default();
        while !state.closed && IsWindow(hwnd).as_bool() {
            let ret = GetMessageW(&mut msg, HWND(std::ptr::null_mut()), 0, 0).0;
            if ret <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if IsWindow(hwnd).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        let _ = DeleteObject(state.bg_brush);
        let _ = DeleteObject(state.edit_brush);
        let _ = DeleteObject(state.font);

        if state.accepted {
            Some((state.result_title, state.result_body))
        } else {
            None
        }
    }
}

unsafe extern "system" fn editor_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            if !cs.lpCreateParams.is_null() {
                SetWindowLongPtrW(hwnd, GWL_USERDATA, cs.lpCreateParams as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ERASEBKGND => {
            let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut EditorDialogState;
            if !ptr.is_null() {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as *mut c_void);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let _ = FillRect(hdc, &rc, st.bg_brush);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLORSTATIC => {
            let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut EditorDialogState;
            if !ptr.is_null() {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(0x002A_170F));
                SetBkColor(hdc, COLORREF(0x00FB_F8F6));
                return LRESULT(st.bg_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT => {
            let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut EditorDialogState;
            if !ptr.is_null() {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(0x002A_170F));
                SetBkColor(hdc, COLORREF(0x00FF_FFFF));
                return LRESULT(st.edit_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as isize;
            let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut EditorDialogState;
            if !ptr.is_null() {
                let st = &mut *ptr;
                if id == IDC_EDIT_SAVE {
                    st.result_title = read_control_text(st.hwnd_title);
                    if let Some(bh) = st.hwnd_body {
                        st.result_body = read_control_text(bh).replace("\r\n", "\n");
                    }
                    st.accepted = true;
                    st.closed = true;
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                } else if id == IDC_EDIT_CANCEL {
                    st.closed = true;
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut EditorDialogState;
            if !ptr.is_null() {
                (*ptr).closed = true;
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut EditorDialogState;
            if !ptr.is_null() {
                (*ptr).closed = true;
            }
            SetWindowLongPtrW(hwnd, GWL_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------------------------------------------------------- 小部件窗口过程

unsafe extern "system" fn backdrop_wnd_proc(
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

unsafe fn register_widget_classes() {
    let hinst = crate::win::module_instance();
    let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();

    let class_name_w = wide(WIDGET_CLASS);
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(widget_wnd_proc),
        hInstance: hinst,
        hCursor: arrow,
        lpszClassName: PCWSTR(class_name_w.as_ptr()),
        ..Default::default()
    };
    let _ = RegisterClassW(&wc);

    let bg_class_w = wide(BACKDROP_CLASS);
    let bg_wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(backdrop_wnd_proc),
        hInstance: hinst,
        lpszClassName: PCWSTR(bg_class_w.as_ptr()),
        ..Default::default()
    };
    let _ = RegisterClassW(&bg_wc);
}

unsafe fn widget_of(hwnd: HWND) -> Option<&'static mut WidgetWindow> {
    let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut WidgetWindow;
    if ptr.is_null() {
        None
    } else {
        Some(&mut *ptr)
    }
}

unsafe extern "system" fn widget_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            let ptr = cs.lpCreateParams as *mut WidgetWindow;
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWL_USERDATA, ptr as isize);
            }
            crate::win::default_wnd_proc(hwnd, msg, wparam, lparam)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_REDRAW {
                if let Some(w) = widget_of(hwnd) {
                    w.on_timer();
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if let Some(w) = widget_of(hwnd) {
                if w.update_cursor() {
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            if let Some(w) = widget_of(hwnd) {
                w.begin_pointer(lparam);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(w) = widget_of(hwnd) {
                w.on_double_click(lparam);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(w) = widget_of(hwnd) {
                w.move_pointer();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(w) = widget_of(hwnd) {
                w.end_pointer();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(w) = widget_of(hwnd) {
                w.show_context_menu();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(w) = widget_of(hwnd) {
                w.on_mouse_wheel(wparam);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if let Some(w) = widget_of(hwnd) {
                w.handle_command(wparam.0 as usize);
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

/// 弹出系统取色器，返回选中的 ARGB（`0xFFRRGGBB`）。
fn pick_color_dialog(owner: HWND, current_argb: u32) -> Option<u32> {
    let r = (current_argb >> 16) & 0xFF;
    let g = (current_argb >> 8) & 0xFF;
    let b = current_argb & 0xFF;
    let mut custom = [COLORREF(0x00FF_FFFF); 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: owner,
        rgbResult: COLORREF(r | (g << 8) | (b << 16)),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    unsafe {
        if ChooseColorW(&mut cc).as_bool() {
            let cr = cc.rgbResult.0;
            let nr = cr & 0xFF;
            let ng = (cr >> 8) & 0xFF;
            let nb = (cr >> 16) & 0xFF;
            Some(0xFF00_0000 | (nr << 16) | (ng << 8) | nb)
        } else {
            None
        }
    }
}

/// 弹出 Windows 原生文件夹选择对话框，返回所选目录绝对路径。
fn pick_folder_dialog(owner: HWND) -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        let title = wide("选择常用文件夹");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        dialog.Show(owner).ok()?;
        let item = dialog.GetResult().ok()?;
        let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = pw.to_string().ok();
        CoTaskMemFree(Some(pw.0 as *const c_void));
        path
    }
}

/// 使用 Windows 资源管理器直接打开指定文件夹。
fn open_folder_in_explorer(path: &str) {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return;
    }
    let op = wide("open");
    let target = wide(trimmed);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}
