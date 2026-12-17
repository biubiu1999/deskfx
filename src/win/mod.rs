//! Win32 基础设施封装。
//!
//! 集中处理窗口枚举、WorkerW 桌面宿主定位、开机自启注册表写入、
//! 以及全屏/最大化窗口检测（供壁纸省电暂停与任务栏自动不透明使用）。

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetForegroundWindow,
    GetWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, IsZoomed,
    SendMessageTimeoutW, GWL_EXSTYLE, GW_HWNDNEXT, SMTO_NORMAL, WS_EX_TOOLWINDOW,
};

/// 取当前进程模块句柄。
pub fn module_instance() -> HINSTANCE {
    unsafe {
        match GetModuleHandleW(None) {
            Ok(m) => HINSTANCE(m.0),
            Err(_) => HINSTANCE(std::ptr::null_mut()),
        }
    }
}

#[link(name = "user32")]
extern "system" {
    fn SetCapture(hwnd: HWND) -> HWND;
}

/// 把鼠标捕获绑定到指定窗口（用于拖动）。
pub fn set_capture(hwnd: HWND) {
    unsafe {
        SetCapture(hwnd);
    }
}

/// 把 UTF-8 字符串转成以 NUL 结尾的 UTF-16 缓冲区。
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 把 UTF-16 缓冲区转回 Rust 字符串（去掉尾部 NUL）。
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// 读取窗口类名。
pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    unsafe {
        let n = GetClassNameW(hwnd, &mut buf);
        if n <= 0 {
            return String::new();
        }
        from_wide(&buf[..n as usize])
    }
}

/// 读取窗口矩形。
pub fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut r).ok()?;
    }
    Some(r)
}

/// 取窗口客户区左上角的屏幕坐标。
pub fn client_origin(hwnd: HWND) -> (i32, i32) {
    let mut pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut pt);
    }
    (pt.x, pt.y)
}

/// 桌面宿主窗口（WorkerW）的定位结果。
pub struct DesktopHost {
    /// 承载桌面图标（SHELLDLL_DefView）的 WorkerW 窗口。
    pub icons_worker: HWND,
    /// 位于图标层之后、可用于承载壁纸的 WorkerW 窗口。
    pub wallpaper_worker: HWND,
}

/// 枚举所有顶层窗口，回调返回 false 可提前终止。
pub fn for_each_top_window(visit: impl FnMut(HWND) -> bool) {
    unsafe extern "system" fn trampoline(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let f = &mut *(lparam.0 as *mut Box<dyn FnMut(HWND) -> bool>);
        if (**f)(hwnd) {
            BOOL(1)
        } else {
            BOOL(0)
        }
    }
    let mut boxed: Box<dyn FnMut(HWND) -> bool> = Box::new(visit);
    let slot = &mut boxed as *mut Box<dyn FnMut(HWND) -> bool> as isize;
    unsafe {
        let _ = EnumWindows(Some(trampoline), LPARAM(slot));
    }
}

/// 查找桌面壁纸宿主（兼容 Win10 / Win11）。
pub fn find_desktop_host() -> Option<DesktopHost> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok()?;

        // 请求 Explorer 分割出壁纸宿主 WorkerW
        const MSG_CREATE_WORKERW: u32 = 0x052C;
        let _ = SendMessageTimeoutW(
            progman,
            MSG_CREATE_WORKERW,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            None,
        );

        let mut workers: Vec<HWND> = Vec::new();
        let mut icons_worker = HWND(std::ptr::null_mut());
        for_each_top_window(|hwnd| {
            if class_name(hwnd) != "WorkerW" {
                return true;
            }
            if icons_worker.is_invalid()
                && FindWindowExW(hwnd, None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok()
            {
                icons_worker = hwnd;
            }
            workers.push(hwnd);
            true
        });

        if icons_worker.is_invalid() {
            if FindWindowExW(progman, None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_err() {
                return None;
            }
            icons_worker = progman;
        }

        // Win11 24H2+ 可能将 WorkerW 作为 Progman 子窗口
        let wallpaper_worker = match workers.iter().position(|w| *w == icons_worker) {
            Some(idx) => workers.get(idx + 1).copied().unwrap_or(icons_worker),
            None => FindWindowExW(progman, None, w!("WorkerW"), PCWSTR::null())
                .ok()
                .or_else(|| GetWindow(icons_worker, GW_HWNDNEXT).ok())
                .unwrap_or(icons_worker),
        };

        Some(DesktopHost {
            icons_worker,
            wallpaper_worker,
        })
    }
}

/// 判断窗口是否为桌面/任务栏/本程序自身窗口。
fn is_shell_or_self_window(hwnd: HWND) -> bool {
    let cls = class_name(hwnd);
    matches!(
        cls.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "ApplicationFrameWindow"
    ) || cls.starts_with("DeskFX")
}

/// 判断窗口是否被 DWM 隐藏（如 UWP 后台挂起窗口）。
fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut std::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        hr.is_ok() && cloaked != 0
    }
}

/// 检测当前前台是否有全屏或最大化应用遮挡桌面（用于视频壁纸自动省电暂停）。
pub fn is_foreground_occluding_desktop() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return false;
        }
        if is_cloaked(fg) {
            return false;
        }
        let cls = class_name(fg);
        if matches!(
            cls.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) || cls.starts_with("DeskFX")
        {
            return false;
        }
        if IsZoomed(fg).as_bool() {
            return true;
        }
        let Some(rect) = window_rect(fg) else {
            return false;
        };
        let monitor = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut mi).as_bool() {
            return false;
        }
        let mr = mi.rcMonitor;
        rect.left <= mr.left && rect.top <= mr.top && rect.right >= mr.right && rect.bottom >= mr.bottom
    }
}

/// 检测与指定参考窗口（如任务栏）同显示器上是否存在可见的最大化窗口。
pub fn has_maximized_window_on_monitor(ref_hwnd: HWND) -> bool {
    let target_mon = unsafe { MonitorFromWindow(ref_hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut found = false;
    for_each_top_window(|hwnd| unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return true;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TOOLWINDOW.0) != 0 {
            return true;
        }
        if is_cloaked(hwnd) || is_shell_or_self_window(hwnd) {
            return true;
        }
        if IsZoomed(hwnd).as_bool()
            && MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == target_mon
        {
            found = true;
            return false;
        }
        true
    });
    found
}

/// 写入或删除当前用户的开机自启注册表项。
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    unsafe {
        let subkey = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let value_name = wide("DeskFX");
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status.is_err() {
            return Err(format!("打开自启注册表项失败: {status:?}"));
        }

        let res = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("读取当前可执行文件路径失败: {e}"))?;
            let cmd = format!("\"{}\"", exe.display());
            let data_w = wide(&cmd);
            let bytes = std::slice::from_raw_parts(
                data_w.as_ptr() as *const u8,
                data_w.len() * std::mem::size_of::<u16>(),
            );
            let s = RegSetValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                0,
                REG_SZ,
                Some(bytes),
            );
            if s.is_err() {
                Err(format!("写入开机自启失败: {s:?}"))
            } else {
                Ok(())
            }
        } else {
            // 不存在时忽略错误
            let _ = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        res
    }
}

/// 默认窗口过程。
pub fn default_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
