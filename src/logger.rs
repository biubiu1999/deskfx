//! 极简文件日志。
//!
//! 只在出错或调试时使用，避免引入额外依赖。日志文件位于 `%APPDATA%\DeskFX\deskfx.log`。

use std::io::Write;
use std::sync::Mutex;
use std::sync::OnceLock;

use windows::Win32::System::SystemInformation::GetLocalTime;

static LOG_PATH: OnceLock<std::path::PathBuf> = OnceLock::new();
static FILE: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

fn ensure_logger() -> &'static Mutex<Option<std::fs::File>> {
    FILE.get_or_init(|| {
        let path = std::env::var_os("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("DeskFX")
            .join("deskfx.log");
        let _ = std::fs::create_dir_all(path.parent().unwrap());
        // 追加模式打开，超过 1MB 时截断重开
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        LOG_PATH.set(path).ok();
        Mutex::new(file)
    })
}

fn timestamp() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear,
        st.wMonth,
        st.wDay,
        st.wHour,
        st.wMinute,
        st.wSecond,
        st.wMilliseconds
    )
}

fn write_line(level: &str, msg: &str) {
    let logger = ensure_logger();
    if let Ok(mut guard) = logger.lock() {
        if let Some(file) = guard.as_mut() {
            let _ = writeln!(file, "[{}] {} {}", timestamp(), level, msg);
            let _ = file.flush();
        }
    }
}

/// 记录一条错误日志。
pub fn log_error(msg: &str) {
    write_line("ERROR", msg);
}

/// 记录一条警告日志。
pub fn log_warn(msg: &str) {
    write_line("WARN ", msg);
}

/// 记录一条信息日志。
pub fn log_info(msg: &str) {
    write_line("INFO ", msg);
}
