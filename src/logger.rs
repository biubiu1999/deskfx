//! 极简文件日志。
//!
//! 默认不写日志文件；排查问题时设置环境变量 `DESKFX_LOG=1` 再启动，
//! 日志会追加到 `%APPDATA%\DeskFX\deskfx.log`。

use std::io::Write;
use std::sync::Mutex;
use std::sync::OnceLock;

use windows::Win32::System::SystemInformation::GetLocalTime;

static FILE: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

fn ensure_logger() -> &'static Mutex<Option<std::fs::File>> {
    FILE.get_or_init(|| {
        let enabled = std::env::var_os("DESKFX_LOG")
            .is_some_and(|v| !v.is_empty() && v != "0");
        let file = if enabled {
            let path = std::env::var_os("APPDATA")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join("DeskFX")
                .join("deskfx.log");
            let _ = std::fs::create_dir_all(path.parent().unwrap());
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .ok()
        } else {
            None
        };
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