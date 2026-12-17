//! 天气获取（基于原生 WinHTTP，支持 HTTPS、自动重定向与系统代理，零第三方依赖）。

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE,
};

use crate::win::wide;

/// 一条天气信息。
#[derive(Clone, Debug)]
pub struct WeatherInfo {
    pub place: String,
    pub temp: String,
    pub desc: String,
}

static CACHE: OnceLock<Mutex<Option<WeatherInfo>>> = OnceLock::new();

pub fn cache() -> Option<WeatherInfo> {
    CACHE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

fn set_cache(info: Option<WeatherInfo>) {
    if let Ok(mut g) = CACHE.get_or_init(|| Mutex::new(None)).lock() {
        *g = info;
    }
}

/// 启动后台天气线程（每 15 分钟更新一次，失败时 60 秒后重试）。
pub fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("deskfx-weather".to_string())
            .spawn(|| loop {
                match fetch() {
                    Ok(info) => {
                        set_cache(Some(info));
                        std::thread::sleep(Duration::from_secs(900));
                    }
                    Err(e) => {
                        crate::logger::log_warn(&format!("获取天气失败: {e}"));
                        std::thread::sleep(Duration::from_secs(60));
                    }
                }
            })
            .ok();
    });
}

fn fetch() -> Result<WeatherInfo, String> {
    let body = https_get("wttr.in", "/?format=%l|%C|%t&lang=zh")?;
    let mut parts = body.split('|');
    let place = parts.next().unwrap_or("").trim().to_string();
    let desc = parts.next().unwrap_or("").trim().to_string();
    let temp = parts.next().unwrap_or("").trim().to_string();
    if place.is_empty() || temp.is_empty() {
        return Err(format!("返回内容无法解析: {body}"));
    }
    Ok(WeatherInfo { place, temp, desc })
}

fn https_get(host: &str, path: &str) -> Result<String, String> {
    unsafe {
        let session = WinHttpOpen(
            w!("DeskFX/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen 失败".to_string());
        }

        let host_w = wide(host);
        let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), 443, 0);
        if connect.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttpConnect 失败".to_string());
        }

        let path_w = wide(path);
        let request = WinHttpOpenRequest(
            connect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if request.is_null() {
            let _ = WinHttpCloseHandle(connect);
            let _ = WinHttpCloseHandle(session);
            return Err("WinHttpOpenRequest 失败".to_string());
        }

        let result = (|| {
            WinHttpSendRequest(request, None, None, 0, 0, 0)
                .map_err(|e| format!("WinHttpSendRequest 失败: {e:?}"))?;
            WinHttpReceiveResponse(request, std::ptr::null_mut())
                .map_err(|e| format!("WinHttpReceiveResponse 失败: {e:?}"))?;

            let mut out = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let mut read: u32 = 0;
                WinHttpReadData(
                    request,
                    chunk.as_mut_ptr() as *mut c_void,
                    chunk.len() as u32,
                    &mut read,
                )
                .map_err(|e| format!("WinHttpReadData 失败: {e:?}"))?;
                if read == 0 {
                    break;
                }
                out.extend_from_slice(&chunk[..read as usize]);
                if out.len() > 16 * 1024 {
                    break;
                }
            }
            Ok(String::from_utf8_lossy(&out).trim().to_string())
        })();

        let _ = WinHttpCloseHandle(request);
        let _ = WinHttpCloseHandle(connect);
        let _ = WinHttpCloseHandle(session);
        result
    }
}
