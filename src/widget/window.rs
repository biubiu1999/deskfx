//! 小部件窗口。
//!
//! 每个部件是一个 `WS_EX_LAYERED` 弹出窗口，使用 GDI+ 抗锯齿表面 + `UpdateLayeredWindow` 渲染。
//! 交互：
//! - 通用：左键拖动，右键菜单（锁定 / 置顶 / 移除）；
//! - 记事本：双击或右键“编辑内容”弹出原生多行暗色编辑窗；
//! - 图标分类盒：支持从桌面/资源管理器直接拖入文件/快捷方式/文件夹、单击启动、折叠/展开、重命名与移出；
//! - 待办：单击条目切换完成状态。

use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, GetDC, ReleaseDC, ScreenToClient, SetBkColor,
    SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DEFAULT_PITCH, FF_DONTCARE, HBRUSH, HDC, HFONT, OUT_DEFAULT_PRECIS,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
    OFN_NODEREFERENCELINKS, OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetFocus};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, ShellExecuteW, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, IsWindow, KillTimer, PostMessageW, RegisterClassW, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    TrackPopupMenu, TranslateMessage, UpdateLayeredWindow, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GWL_USERDATA, HWND_BOTTOM, HWND_NOTOPMOST,
    HWND_TOPMOST, MENU_ITEM_FLAGS, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOW, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, TPM_LEFTALIGN, TPM_RIGHTBUTTON, ULW_ALPHA, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_DROPFILES,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_RBUTTONUP,
    WM_SETFONT, WM_TIMER, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::config::{Config, WidgetConfig, WidgetKind};
use crate::logger::log_error;
use crate::widget::kinds::{self, WidgetState};
use crate::widget::surface::Surface;
use crate::win::{from_wide, wide};

const WIDGET_CLASS: &str = "DeskFXWidgetWindow";
const EDITOR_CLASS: &str = "DeskFXWidgetEditor";
const TIMER_REDRAW: usize = 1;

const CMD_TOGGLE_LOCK: usize = 1001;
const CMD_TOGGLE_TOP: usize = 1002;
const CMD_REMOVE: usize = 1003;
const CMD_NOTE_EDIT: usize = 1010;
const CMD_FOLDER_ADD: usize = 1020;
const CMD_FOLDER_RENAME: usize = 1021;
const CMD_FOLDER_TOGGLE: usize = 1022;
const CMD_FOLDER_CLEAR: usize = 1023;
const CMD_FOLDER_OPEN_ITEM: usize = 1024;
const CMD_FOLDER_REMOVE_ITEM: usize = 1025;

#[derive(Debug, Clone, Copy)]
pub enum WidgetEvent {
    Remove(usize),
}

pub type EventQueue = Arc<Mutex<Vec<WidgetEvent>>>;

/// 单个小部件窗口。
pub struct WidgetWindow {
    hwnd: HWND,
    index: usize,
    cfg: WidgetConfig,
    state: WidgetState,
    surface: Surface,
    shared: Arc<Mutex<Config>>,
    events: EventQueue,
    /// 拖动状态：(客户区按下偏移, 初始屏幕坐标, 是否已移动)
    drag: Option<((i32, i32), (i32, i32), bool)>,
    /// 最近一次右键菜单命中的图标分类盒条目索引
    context_item: Option<usize>,
}

impl WidgetWindow {
    pub fn new(
        index: usize,
        cfg: WidgetConfig,
        shared: Arc<Mutex<Config>>,
        events: EventQueue,
    ) -> Result<Box<Self>, String> {
        let h = kinds::effective_height(&cfg);
        let surface = Surface::new(cfg.w.max(8), h.max(8))?;
        let mut me = Box::new(Self {
            hwnd: HWND(std::ptr::null_mut()),
            index,
            cfg,
            state: WidgetState::default(),
            surface,
            shared,
            events,
            drag: None,
            context_item: None,
        });

        let hwnd = unsafe {
            register_widget_class();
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
            DragAcceptFiles(hwnd, true);
            hwnd
        };
        me.hwnd = hwnd;

        unsafe {
            SetTimer(hwnd, TIMER_REDRAW, 1000, None);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        me.apply_z_order();
        me.render();
        Ok(me)
    }

    pub fn config(&self) -> &WidgetConfig {
        &self.cfg
    }

    /// 删除其它部件后同步本部件在配置数组中的索引。
    pub fn set_index(&mut self, index: usize) {
        self.index = index;
    }

    pub fn update(&mut self, cfg: WidgetConfig) {
        let new_h = kinds::effective_height(&cfg);
        let old_h = kinds::effective_height(&self.cfg);
        let resized = cfg.w != self.cfg.w || new_h != old_h;
        let kind_changed = cfg.kind != self.cfg.kind;
        self.cfg = cfg;
        if kind_changed {
            self.state = WidgetState::default();
        }
        if resized {
            if let Err(e) = self.surface.resize(self.cfg.w.max(8), new_h.max(8)) {
                log_error(&format!("调整部件表面失败: {e}"));
            }
        }
        self.apply_z_order();
        self.render();
    }

    /// 真正切换置顶（`HWND_TOPMOST`）或贴近桌面（`HWND_NOTOPMOST` + `HWND_BOTTOM`）。
    fn apply_z_order(&self) {
        unsafe {
            if self.cfg.on_top {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            } else {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    }

    pub fn render(&mut self) {
        let h = kinds::effective_height(&self.cfg).max(8);
        if self.surface.width != self.cfg.w.max(8) || self.surface.height != h {
            if let Err(e) = self.surface.resize(self.cfg.w.max(8), h) {
                log_error(&format!("调整部件表面失败: {e}"));
            }
        }
        kinds::draw(&mut self.surface, &self.cfg, &mut self.state);
        self.present();
    }

    fn present(&self) {
        let h = kinds::effective_height(&self.cfg);
        unsafe {
            let screen = GetDC(HWND(std::ptr::null_mut()));
            let size = SIZE {
                cx: self.cfg.w,
                cy: h,
            };
            let dst = POINT {
                x: self.cfg.x,
                y: self.cfg.y,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let result = UpdateLayeredWindow(
                self.hwnd,
                screen,
                Some(&dst),
                Some(&size),
                self.surface.dc(),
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

    /// 将当前部件配置同步回全局共享配置并持久化到磁盘。
    fn persist_self(&self) {
        if let Ok(mut cfg) = self.shared.lock() {
            if let Some(item) = cfg.widgets.get_mut(self.index) {
                *item = self.cfg.clone();
            }
        }
        crate::app::save_config();
    }

    fn begin_pointer(&mut self, lparam: LPARAM) {
        let cx = (lparam.0 & 0xFFFF) as i16 as i32;
        let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        self.drag = Some(((cx, cy), (pt.x, pt.y), false));
        crate::win::set_capture(self.hwnd);
    }

    fn move_pointer(&mut self) {
        let Some(((ox, oy), (sx, sy), moved)) = &mut self.drag else {
            return;
        };
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() {
                return;
            }
        }
        if !*moved && ((pt.x - *sx).abs() > 4 || (pt.y - *sy).abs() > 4) {
            *moved = true;
        }
        if *moved && !self.cfg.locked {
            self.cfg.x = pt.x - *ox;
            self.cfg.y = pt.y - *oy;
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_BOTTOM,
                    self.cfg.x,
                    self.cfg.y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
        }
    }

    fn end_pointer(&mut self) {
        let Some(((cx, cy), _, moved)) = self.drag.take() else {
            return;
        };
        unsafe {
            let _ = ReleaseCapture();
        }
        if moved {
            if !self.cfg.locked {
                self.persist_self();
            }
            return;
        }

        // 未发生拖动：按部件类型响应点击
        if kinds::folder_toggle_hit_test(&self.cfg, cx, cy) {
            self.cfg.collapsed = !self.cfg.collapsed;
            self.persist_self();
            self.render();
            return;
        }
        if let Some(item_idx) = kinds::folder_item_hit_test(&self.cfg, cx, cy) {
            if let Some(path) = self.cfg.items.get(item_idx) {
                open_shell_item(self.hwnd, path);
            }
            return;
        }
        if let Some(todo_idx) = kinds::todo_hit_test(&self.cfg, cx, cy) {
            if self.cfg.done.len() < self.cfg.items.len() {
                self.cfg.done.resize(self.cfg.items.len(), false);
            }
            self.cfg.done[todo_idx] = !self.cfg.done[todo_idx];
            self.persist_self();
            self.render();
        }
    }

    fn on_double_click(&mut self, lparam: LPARAM) {
        let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
        match self.cfg.kind {
            WidgetKind::Note => self.edit_note_dialog(),
            WidgetKind::Folder if cy <= kinds::FOLDER_HEADER_H => {
                self.cfg.collapsed = !self.cfg.collapsed;
                self.persist_self();
                self.render();
            }
            _ => {}
        }
    }

    fn on_drop_files(&mut self, hdrop: HDROP) {
        unsafe {
            if self.cfg.kind == WidgetKind::Folder {
                let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
                let mut added = false;
                for i in 0..count {
                    let len = DragQueryFileW(hdrop, i, None);
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; (len as usize) + 1];
                    let written = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if written > 0 {
                        let path = from_wide(&buf[..written as usize]);
                        if !path.is_empty() && !self.cfg.items.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
                            self.cfg.items.push(path);
                            added = true;
                        }
                    }
                }
                if added {
                    self.cfg.collapsed = false;
                    self.persist_self();
                    self.render();
                }
            }
            DragFinish(hdrop);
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
            show_edit_dialog(self.hwnd, "重命名图标分类盒", cur_title, None)
        {
            if !new_title.trim().is_empty() {
                self.cfg.title = new_title.trim().to_string();
                self.persist_self();
                self.render();
            }
        }
    }

    fn add_folder_files(&mut self) {
        let paths = pick_files_for_folder(self.hwnd);
        if paths.is_empty() {
            return;
        }
        let mut added = false;
        for path in paths {
            if !self.cfg.items.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
                self.cfg.items.push(path);
                added = true;
            }
        }
        if added {
            self.cfg.collapsed = false;
            self.persist_self();
            self.render();
        }
    }

    fn show_context_menu(&mut self) {
        unsafe {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut client_pt = pt;
            let _ = ScreenToClient(self.hwnd, &mut client_pt);
            self.context_item = kinds::folder_item_hit_test(&self.cfg, client_pt.x, client_pt.y);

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
                WidgetKind::Folder => {
                    if self.context_item.is_some() {
                        let t_open = wide("打开此项");
                        let t_rm_item = wide("从此分类移出（不删原文件）");
                        let _ = AppendMenuW(
                            menu,
                            MF_STRING,
                            CMD_FOLDER_OPEN_ITEM,
                            PCWSTR(t_open.as_ptr()),
                        );
                        let _ = AppendMenuW(
                            menu,
                            MF_STRING,
                            CMD_FOLDER_REMOVE_ITEM,
                            PCWSTR(t_rm_item.as_ptr()),
                        );
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    }
                    let t_add = wide("添加文件/快捷方式...");
                    let t_rename = wide("重命名分类...");
                    let t_toggle = wide(if self.cfg.collapsed {
                        "展开分类盒"
                    } else {
                        "折叠分类盒"
                    });
                    let t_clear = wide("清空此分类盒");
                    let _ = AppendMenuW(menu, MF_STRING, CMD_FOLDER_ADD, PCWSTR(t_add.as_ptr()));
                    let _ =
                        AppendMenuW(menu, MF_STRING, CMD_FOLDER_RENAME, PCWSTR(t_rename.as_ptr()));
                    let _ =
                        AppendMenuW(menu, MF_STRING, CMD_FOLDER_TOGGLE, PCWSTR(t_toggle.as_ptr()));
                    let _ =
                        AppendMenuW(menu, MF_STRING, CMD_FOLDER_CLEAR, PCWSTR(t_clear.as_ptr()));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                _ => {}
            }

            let lock_flags =
                MENU_ITEM_FLAGS(MF_STRING.0 | if self.cfg.locked { MF_CHECKED.0 } else { 0 });
            let top_flags =
                MENU_ITEM_FLAGS(MF_STRING.0 | if self.cfg.on_top { MF_CHECKED.0 } else { 0 });

            let t_lock = wide("锁定位置");
            let t_top = wide("显示在最前");
            let t_remove = wide("移除此部件");
            let _ = AppendMenuW(menu, lock_flags, CMD_TOGGLE_LOCK, PCWSTR(t_lock.as_ptr()));
            let _ = AppendMenuW(menu, top_flags, CMD_TOGGLE_TOP, PCWSTR(t_top.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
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
            CMD_FOLDER_ADD => {
                self.add_folder_files();
                return;
            }
            CMD_FOLDER_RENAME => {
                self.rename_folder_dialog();
                return;
            }
            CMD_FOLDER_TOGGLE => {
                self.cfg.collapsed = !self.cfg.collapsed;
                self.persist_self();
                self.render();
                return;
            }
            CMD_FOLDER_CLEAR => {
                self.cfg.items.clear();
                self.persist_self();
                self.render();
                return;
            }
            CMD_FOLDER_OPEN_ITEM => {
                if let Some(idx) = self.context_item {
                    if let Some(path) = self.cfg.items.get(idx) {
                        open_shell_item(self.hwnd, path);
                    }
                }
                return;
            }
            CMD_FOLDER_REMOVE_ITEM => {
                if let Some(idx) = self.context_item {
                    if idx < self.cfg.items.len() {
                        self.cfg.items.remove(idx);
                        self.persist_self();
                        self.render();
                    }
                }
                return;
            }
            CMD_TOGGLE_LOCK => self.cfg.locked = !self.cfg.locked,
            CMD_TOGGLE_TOP => self.cfg.on_top = !self.cfg.on_top,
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
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_REDRAW);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// 通过 Windows Shell 打开快捷方式、可执行文件、文档或目录。
fn open_shell_item(owner: HWND, path: &str) {
    let path_w = wide(path);
    unsafe {
        let _ = ShellExecuteW(
            owner,
            w!("open"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// 打开多选文件对话框供图标分类盒添加快捷方式/文件（保留 `.lnk` 本身不解引用）。
fn pick_files_for_folder(owner: HWND) -> Vec<String> {
    let mut buf = vec![0u16; 32768];
    let filter: Vec<u16> = "所有文件与快捷方式 (*.*)\0*.*\0快捷方式 (*.lnk)\0*.lnk\0\0"
        .encode_utf16()
        .collect();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_ALLOWMULTISELECT | OFN_NODEREFERENCELINKS,
        ..Default::default()
    };
    unsafe {
        if !GetOpenFileNameW(&mut ofn).as_bool() {
            return Vec::new();
        }
    }
    // 解析以单 NUL 分隔、双 NUL 结尾的多选结果
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    for i in 0..buf.len() {
        if buf[i] == 0 {
            if i == start {
                break;
            }
            parts.push(String::from_utf16_lossy(&buf[start..i]));
            start = i + 1;
        }
    }
    match parts.len() {
        0 => Vec::new(),
        1 => parts,
        _ => {
            let dir = &parts[0];
            parts[1..]
                .iter()
                .map(|name| format!("{}\\{}", dir.trim_end_matches('\\'), name))
                .collect()
        }
    }
}

// ---------------------------------------------------------------- 轻量暗色编辑弹窗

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

/// 弹出轻量暗色编辑窗：当 `initial_body` 为 `Some` 时显示标题 + 多行正文；为 `None` 时仅编辑标题。
fn show_edit_dialog(
    owner: HWND,
    caption: &str,
    initial_title: &str,
    initial_body: Option<&str>,
) -> Option<(String, String)> {
    unsafe {
        let cls = wide(EDITOR_CLASS);
        let bg_brush = CreateSolidBrush(COLORREF(0x0024_1E1B));
        let edit_brush = CreateSolidBrush(COLORREF(0x0032_2A26));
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
            hbrBackground: bg_brush,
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

        let dark: BOOL = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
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
        WM_CTLCOLORSTATIC => {
            let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut EditorDialogState;
            if !ptr.is_null() {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(0x00F0_E6E0));
                SetBkColor(hdc, COLORREF(0x0024_1E1B));
                return LRESULT(st.bg_brush.0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CTLCOLOREDIT => {
            let ptr = GetWindowLongPtrW(hwnd, GWL_USERDATA) as *mut EditorDialogState;
            if !ptr.is_null() {
                let st = &*ptr;
                let hdc = HDC(wparam.0 as *mut c_void);
                SetTextColor(hdc, COLORREF(0x00FF_FFFF));
                SetBkColor(hdc, COLORREF(0x0032_2A26));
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

unsafe fn register_widget_class() {
    let class_name_w = wide(WIDGET_CLASS);
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(widget_wnd_proc),
        hInstance: crate::win::module_instance(),
        lpszClassName: PCWSTR(class_name_w.as_ptr()),
        ..Default::default()
    };
    let _ = RegisterClassW(&wc);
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
                    // 静态部件（记事本/图标分类盒）无需每秒重绘，零占用
                    if !matches!(w.cfg.kind, WidgetKind::Note | WidgetKind::Folder) {
                        w.render();
                    }
                }
            }
            LRESULT(0)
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
        WM_DROPFILES => {
            if let Some(w) = widget_of(hwnd) {
                w.on_drop_files(HDROP(wparam.0 as *mut c_void));
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(w) = widget_of(hwnd) {
                w.show_context_menu();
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
