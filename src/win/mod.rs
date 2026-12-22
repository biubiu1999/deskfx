//! Win32 基础设施封装。
//!
//! 集中处理窗口枚举、WorkerW 桌面宿主定位、开机自启注册表写入、
//! 以及全屏/最大化窗口检测（供壁纸省电暂停与任务栏自动不透明使用）。

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, IsIconic,
    IsWindowVisible, IsZoomed, LoadIconW, LoadImageW, SendMessageTimeoutW, GWL_EXSTYLE,
    GW_HWNDNEXT, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, SMTO_NORMAL,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

/// 提高系统定时器精度（单位毫秒）。
///
/// 后台鼠标采样线程按 8ms 节拍读取光标，默认 15.6ms 的调度粒度会让采样掉到 ~60Hz，
/// 在 99Hz/120Hz 屏幕上表现为互动延迟不均。这里把精度提到 1ms。
pub fn time_begin_period(ms: u32) {
    unsafe {
        windows::Win32::Media::timeBeginPeriod(ms);
    }
}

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

/// 单个显示器的几何与标识信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    /// 显示器设备名（如 `\\.\DISPLAY1`）
    pub device: String,
    /// 展示序号（1-based，按从左到右、从上到下排序）
    pub index: usize,
    /// 是否为主显示器
    pub is_primary: bool,
    /// 虚拟桌面坐标系下的显示器矩形
    pub rect: RECT,
}

impl MonitorInfo {
    pub fn width(&self) -> i32 {
        (self.rect.right - self.rect.left).max(1)
    }

    pub fn height(&self) -> i32 {
        (self.rect.bottom - self.rect.top).max(1)
    }

    pub fn display_label(&self) -> String {
        if self.is_primary {
            format!(
                "显示器 {}（主屏 {}×{}）",
                self.index,
                self.width(),
                self.height()
            )
        } else {
            format!("显示器 {}（{}×{}）", self.index, self.width(), self.height())
        }
    }
}

/// 枚举当前所有显示器，按左上角坐标稳定排序。
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        lprect: *mut RECT,
        ldata: LPARAM,
    ) -> BOOL {
        let list = &mut *(ldata.0 as *mut Vec<MonitorInfo>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmonitor, &mut mi.monitorInfo as *mut MONITORINFO).as_bool() {
            let device = from_wide(&mi.szDevice);
            let rect = mi.monitorInfo.rcMonitor;
            let is_primary = (mi.monitorInfo.dwFlags & 1) != 0; // MONITORINFOF_PRIMARY = 1
            list.push(MonitorInfo {
                device,
                index: 0,
                is_primary,
                rect,
            });
        } else if !lprect.is_null() {
            list.push(MonitorInfo {
                device: format!("DISPLAY{}", list.len() + 1),
                index: 0,
                is_primary: list.is_empty(),
                rect: *lprect,
            });
        }
        BOOL(1)
    }

    let mut list: Vec<MonitorInfo> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut list as *mut Vec<MonitorInfo> as isize),
        );
    }
    if list.is_empty() {
        list.push(MonitorInfo {
            device: "\\\\.\\DISPLAY1".to_string(),
            index: 1,
            is_primary: true,
            rect: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
        });
        return list;
    }
    list.sort_by(|a, b| {
        a.rect
            .left
            .cmp(&b.rect.left)
            .then(a.rect.top.cmp(&b.rect.top))
            .then(a.device.cmp(&b.device))
    });
    for (i, m) in list.iter_mut().enumerate() {
        m.index = i + 1;
    }
    list
}

/// 根据显示器列表计算虚拟桌面联合矩形 `(x, y, width, height)`。
pub fn virtual_screen_rect_from_monitors(monitors: &[MonitorInfo]) -> (i32, i32, i32, i32) {
    if monitors.is_empty() {
        return (0, 0, 1920, 1080);
    }
    let mut left = i32::MAX;
    let mut top = i32::MAX;
    let mut right = i32::MIN;
    let mut bottom = i32::MIN;
    for m in monitors {
        left = left.min(m.rect.left);
        top = top.min(m.rect.top);
        right = right.max(m.rect.right);
        bottom = bottom.max(m.rect.bottom);
    }
    if right <= left || bottom <= top {
        (0, 0, 1920, 1080)
    } else {
        (left, top, right - left, bottom - top)
    }
}

/// 读取当前全局鼠标屏幕坐标。
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    unsafe {
        let n = GetWindowTextW(hwnd, &mut buf);
        if n <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }
}

/// 查找遮挡指定显示器的首个全屏/最大化应用窗口，返回其诊断描述（无遮挡返回 `None`）。
pub fn find_occluding_window(mon_rect: RECT) -> Option<String> {
    // 前台焦点本身就在桌面、任务栏或本程序小部件/面板时，不误判为全屏遮挡
    let fg = unsafe { GetForegroundWindow() };
    if !fg.0.is_null() {
        let fg_cls = class_name(fg);
        if matches!(
            fg_cls.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) || fg_cls.starts_with("DeskFX")
        {
            return None;
        }
    }

    let mon_w = (mon_rect.right - mon_rect.left).max(1);
    let mon_h = (mon_rect.bottom - mon_rect.top).max(1);
    let mut hit: Option<String> = None;
    for_each_top_window(|hwnd| unsafe {
        // EnumWindows 按 Z-order 从上到下枚举：一旦扫描到桌面图标层（WorkerW/Progman），
        // 其下方的全屏窗口此时被桌面盖在后面（例如 Win+D 切回桌面），立即停止枚举，不再误判遮挡。
        let cls = class_name(hwnd);
        if cls == "Progman"
            || (cls == "WorkerW"
                && FindWindowExW(hwnd, None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok())
        {
            return false;
        }
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return true;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        // 忽略工具窗口、鼠标穿透浮层、无激活覆盖层（如截图/显卡/桌面辅助浮层）
        if (ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0)) != 0 {
            return true;
        }
        if is_cloaked(hwnd) || is_shell_or_self_window(hwnd) {
            return true;
        }
        let title = window_title(hwnd);
        // 忽略无标题的分层透明辅助窗口（如微信/Electron/系统全屏透明占位层）
        if (ex & WS_EX_LAYERED.0) != 0 && title.is_empty() {
            return true;
        }
        let Some(rect) = window_rect(hwnd) else {
            return true;
        };
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        if cx < mon_rect.left || cx >= mon_rect.right || cy < mon_rect.top || cy >= mon_rect.bottom
        {
            return true;
        }
        let zoomed = IsZoomed(hwnd).as_bool();
        let inter_w = (rect.right.min(mon_rect.right) - rect.left.max(mon_rect.left)).max(0);
        let inter_h = (rect.bottom.min(mon_rect.bottom) - rect.top.max(mon_rect.top)).max(0);
        if zoomed || (inter_w * 100 >= mon_w * 95 && inter_h * 100 >= mon_h * 92) {
            hit = Some(format!(
                "cls={} title={:?} zoomed={} ex=0x{:x} size={}x{}",
                cls,
                title,
                zoomed,
                ex,
                rect.right - rect.left,
                rect.bottom - rect.top
            ));
            return false;
        }
        true
    });
    hit
}

/// 检测指定显示器是否被任意可见的全屏或最大化窗口遮挡（不依赖焦点所在屏幕，多屏均可准确省电）。
pub fn is_monitor_occluded(mon_rect: RECT) -> bool {
    find_occluding_window(mon_rect).is_some()
}

/// 查找承载桌面图标层（`SHELLDLL_DefView`）的宿主窗口（用于绑定小部件避免被 `Win+D` 收走）。
pub fn find_desktop_icons_owner() -> Option<HWND> {
    unsafe {
        let mut owner = HWND(std::ptr::null_mut());
        for_each_top_window(|hwnd| {
            if class_name(hwnd) == "WorkerW"
                && FindWindowExW(hwnd, None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok()
            {
                owner = hwnd;
                return false;
            }
            true
        });
        if !owner.0.is_null() {
            return Some(owner);
        }
        FindWindowW(w!("Progman"), PCWSTR::null()).ok()
    }
}

/// 读取当前 Windows 桌面的图标像素尺寸（小=32，中=48，大=96），读取失败默认 48。
pub fn desktop_icon_size() -> i32 {
    unsafe {
        let subkey = wide("Software\\Microsoft\\Windows\\Shell\\Bags\\1\\Desktop");
        let val_name = wide("IconSize");
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return 48;
        }
        let mut val: u32 = 48;
        let mut cb = std::mem::size_of::<u32>() as u32;
        let mut ty = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut ty),
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut cb),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok && ty == REG_DWORD {
            (val as i32).clamp(32, 96)
        } else {
            48
        }
    }
}

/// 设置系统桌面虚拟图标（如“此电脑”、“回收站”）是否在桌面上隐藏。
pub fn set_system_desktop_icon_hidden(clsid: &str, hidden: bool) -> Result<(), String> {
    unsafe {
        let val: u32 = if hidden { 1 } else { 0 };
        let bytes = val.to_le_bytes();
        let val_name = wide(clsid);
        for sub in [
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\HideDesktopIcons\\NewStartPanel",
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\HideDesktopIcons\\ClassicStartMenu",
        ] {
            let sub_w = wide(sub);
            let mut hkey = HKEY::default();
            let status = RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(sub_w.as_ptr()), &mut hkey);
            if status.is_ok() {
                let _ = RegSetValueExW(
                    hkey,
                    PCWSTR(val_name.as_ptr()),
                    0,
                    REG_DWORD,
                    Some(&bytes),
                );
                let _ = RegCloseKey(hkey);
            }
        }
        Ok(())
    }
}

/// 加载内嵌的应用图标（资源 ID = 1）；`size == 0` 时按系统默认图标尺寸加载。
pub fn load_app_icon(size: i32) -> HICON {
    unsafe {
        let flags = if size == 0 {
            LR_DEFAULTSIZE | LR_SHARED
        } else {
            LR_SHARED
        };
        if let Ok(handle) = LoadImageW(
            module_instance(),
            // 资源 ID 1 的 MAKEINTRESOURCE 写法：低 16 位为整数 ID，必须原样传指针 0x1
            #[allow(clippy::manual_dangling_ptr)]
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            size,
            size,
            flags,
        ) {
            if !handle.0.is_null() {
                return HICON(handle.0);
            }
        }
        LoadIconW(HINSTANCE(std::ptr::null_mut()), IDI_APPLICATION).unwrap_or_default()
    }
}

/// 默认窗口过程。
pub fn default_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}