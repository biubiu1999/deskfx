//! 系统托盘图标与快捷菜单。

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    NOTIFY_ICON_DATA_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, LoadIconW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    TrackPopupMenu, CS_HREDRAW, CS_VREDRAW, HICON, IDI_APPLICATION, MF_SEPARATOR, MF_STRING,
    TPM_LEFTALIGN, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

use crate::config::TaskbarStyle;
use crate::logger::log_info;
use crate::win::wide;

pub const WM_TRAY: u32 = WM_APP + 1;

const TRAY_CLASS: &str = "DeskFXTrayWindow";
const TRAY_ICON_ID: u32 = 1;

const CMD_PANEL: usize = 2001;
const CMD_TOGGLE_PAUSE: usize = 2003;
const CMD_RELOAD: usize = 2004;
const CMD_TB_CLEAR: usize = 2010;
const CMD_TB_ACRYLIC: usize = 2011;
const CMD_TB_NORMAL: usize = 2012;
const CMD_EXIT: usize = 2005;

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAR_CREATED: AtomicIsize = AtomicIsize::new(0);
static NID: OnceLock<MainOnly<NOTIFYICONDATAW>> = OnceLock::new();

struct MainOnly<T>(T);
unsafe impl<T> Sync for MainOnly<T> {}
unsafe impl<T> Send for MainOnly<T> {}

pub struct Tray {
    hwnd: HWND,
}

impl Tray {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let msg_name = wide("TaskbarCreated");
            TASKBAR_CREATED.store(
                RegisterWindowMessageW(PCWSTR(msg_name.as_ptr())) as isize,
                Ordering::Relaxed,
            );

            let cls_name = wide(TRAY_CLASS);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(tray_wnd_proc),
                hInstance: crate::win::module_instance(),
                lpszClassName: PCWSTR(cls_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
                PCWSTR(cls_name.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(WS_POPUP.0),
                0,
                0,
                0,
                0,
                HWND(std::ptr::null_mut()),
                None,
                crate::win::module_instance(),
                None,
            )
            .map_err(|e| format!("创建托盘窗口失败: {e:?}"))?;
            TRAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);

            let mut tip = [0u16; 128];
            let text = wide("DeskFX 桌面美化（双击打开设置）");
            let n = text.len().min(127);
            tip[..n].copy_from_slice(&text[..n]);

            let icon: HICON =
                LoadIconW(HINSTANCE(std::ptr::null_mut()), IDI_APPLICATION).unwrap_or_default();

            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: TRAY_ICON_ID,
                uFlags: NOTIFY_ICON_DATA_FLAGS(NIF_ICON.0 | NIF_MESSAGE.0 | NIF_TIP.0),
                uCallbackMessage: WM_TRAY,
                hIcon: icon,
                szTip: tip,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
            let _ = NID.set(MainOnly(nid));
            log_info("托盘图标已创建");
            Ok(Self { hwnd })
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            if let Some(nid) = NID.get() {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid.0);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe fn append_item(menu: windows::Win32::UI::WindowsAndMessaging::HMENU, id: usize, text: &str) {
    let w = wide(text);
    let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(w.as_ptr()));
}

unsafe fn show_tray_menu(hwnd: HWND) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    append_item(menu, CMD_PANEL, "打开设置面板");
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_item(menu, CMD_TOGGLE_PAUSE, "暂停 / 继续壁纸");
    append_item(menu, CMD_RELOAD, "重新加载壁纸");
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_item(menu, CMD_TB_CLEAR, "任务栏：全透明");
    append_item(menu, CMD_TB_ACRYLIC, "任务栏：亚克力");
    append_item(menu, CMD_TB_NORMAL, "任务栏：恢复系统默认");
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    append_item(menu, CMD_EXIT, "退出 DeskFX");

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_RIGHTBUTTON | TPM_LEFTALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_msg = TASKBAR_CREATED.load(Ordering::Relaxed) as u32;
    if taskbar_msg != 0 && msg == taskbar_msg {
        if let Some(nid) = NID.get() {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid.0);
        }
        return LRESULT(0);
    }

    match msg {
        WM_TRAY => {
            match lparam.0 as u32 {
                WM_LBUTTONDBLCLK => {
                    if let Some(h) = crate::app::hooks() {
                        (h.open_panel)();
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let Some(h) = crate::app::hooks() else {
                return LRESULT(0);
            };
            match wparam.0 {
                CMD_PANEL => (h.open_panel)(),
                CMD_TOGGLE_PAUSE => (h.toggle_pause)(),
                CMD_RELOAD => (h.reload_wallpaper)(),
                CMD_TB_CLEAR => (h.set_taskbar_style)(TaskbarStyle::Clear),
                CMD_TB_ACRYLIC => (h.set_taskbar_style)(TaskbarStyle::Acrylic),
                CMD_TB_NORMAL => (h.set_taskbar_style)(TaskbarStyle::Normal),
                CMD_EXIT => (h.quit)(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
