//! Media Foundation 视频解码器。
//!
//! 将视频解码为 NV12 帧，复用内部缓冲区（每帧零堆分配），片尾通过 `SetCurrentPosition(0)` 无缝循环。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use windows::core::{Interface, GUID, PCWSTR, PROPVARIANT};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSample, IMFSourceReader, MFCreateAttributes,
    MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown, MFStartup,
    MFVideoFormat_NV12, MFSTARTUP_LITE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use crate::win::wide;

/// 零拷贝借用的一帧 NV12 数据。
pub struct Nv12FrameRef<'a> {
    pub width: u32,
    pub height: u32,
    pub y: &'a [u8],
    pub uv: &'a [u8],
    /// 本帧按视频原生帧率应展示的时长
    pub duration: Duration,
}

/// 视频解码器。
pub struct VideoDecoder {
    reader: IMFSourceReader,
    stream_index: u32,
    width: u32,
    height: u32,
    native_frame_duration: Duration,
    /// 复用的帧缓冲区（Y + UV），避免每帧堆分配
    scratch: Vec<u8>,
}

unsafe impl Send for VideoDecoder {}

impl VideoDecoder {
    /// 打开视频文件并配置输出为 NV12。
    pub fn open(path: &str) -> Result<Self, String> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                return Err(format!("CoInitializeEx 失败: {hr:?}"));
            }

            let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);

            let url = wide(path);
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1)
                .map_err(|e| format!("MFCreateAttributes 失败: {e:?}"))?;
            let attrs = attrs.ok_or("创建 MF 属性失败")?;
            let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);

            let reader = MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), Some(&attrs))
                .map_err(|e| format!("打开视频失败: {e:?}"))?;

            let mut stream_index = u32::MAX;
            let mut native_type: Option<IMFMediaType> = None;
            for idx in 0..8u32 {
                if let Ok(mt) = reader.GetNativeMediaType(idx, 0) {
                    if mt
                        .GetGUID(&MF_MT_MAJOR_TYPE)
                        .map(|g| g == MFMediaType_Video)
                        .unwrap_or(false)
                    {
                        stream_index = idx;
                        native_type = Some(mt);
                        break;
                    }
                }
            }
            let native_type = native_type.ok_or("未找到视频流")?;

            // MF_MT_FRAME_SIZE 高 32 位为宽，低 32 位为高
            let (width, height) = match native_type.GetUINT64(&MF_MT_FRAME_SIZE) {
                Ok(size) => ((size >> 32) as u32, (size & 0xFFFF_FFFF) as u32),
                Err(_) => return Err("无法读取视频分辨率".to_string()),
            };
            if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
                return Err(format!("视频分辨率无效: {width}x{height}"));
            }

            let out_type =
                MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e:?}"))?;
            out_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| format!("设置主类型失败: {e:?}"))?;
            out_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| format!("设置子类型失败: {e:?}"))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_SIZE, ((width as u64) << 32) | height as u64)
                .map_err(|e| format!("设置尺寸失败: {e:?}"))?;
            let mut native_frame_duration = Duration::from_secs_f64(1.0 / 24.0);
            if let Ok(rate) = native_type.GetUINT64(&MF_MT_FRAME_RATE) {
                let _ = out_type.SetUINT64(&MF_MT_FRAME_RATE, rate);
                let num = (rate >> 32) as u32;
                let den = (rate & 0xFFFF_FFFF) as u32;
                if num > 0 && den > 0 {
                    let sec = (den as f64 / num as f64).clamp(1.0 / 240.0, 1.0);
                    native_frame_duration = Duration::from_secs_f64(sec);
                }
            }

            reader
                .SetCurrentMediaType(stream_index, None, &out_type)
                .map_err(|e| format!("设置输出格式失败: {e:?}"))?;

            let total = (width as usize) * (height as usize) * 3 / 2;
            Ok(Self {
                reader,
                stream_index,
                width,
                height,
                native_frame_duration,
                scratch: vec![0u8; total],
            })
        }
    }

    /// 视频原生单帧时长。
    pub fn native_frame_duration(&self) -> Duration {
        self.native_frame_duration
    }

    /// 寻址回到片头，实现零重开无缝循环。
    pub fn rewind(&mut self) -> Result<(), String> {
        unsafe {
            let guid = GUID::zeroed();
            let pos = PROPVARIANT::from(0i64);
            self.reader
                .SetCurrentPosition(&guid, &pos)
                .map_err(|e| format!("视频循环寻址失败: {e:?}"))
        }
    }

    /// 解码下一帧，返回借用自内部缓冲的 NV12 数据；返回 `None` 表示流结束或读取失败。
    pub fn decode_next(&mut self) -> Option<Nv12FrameRef<'_>> {
        unsafe {
            let mut flags: u32 = 0;
            let mut timestamp: i64 = 0;
            let mut sample: Option<IMFSample> = None;

            if self
                .reader
                .ReadSample(
                    self.stream_index,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp),
                    Some(&mut sample),
                )
                .is_err()
            {
                return None;
            }
            let sample = sample?;

            let buffer = sample.ConvertToContiguousBuffer().ok()?;
            let needed = self.scratch.len();
            if let Ok(buffer2d) = buffer.cast::<IMF2DBuffer>() {
                let avail = buffer2d.GetContiguousLength().unwrap_or(0) as usize;
                if avail < needed {
                    return None;
                }
                if buffer2d.ContiguousCopyTo(&mut self.scratch).is_err() {
                    return None;
                }
            } else {
                // 部分解码器仅实现基础 IMFMediaBuffer，回退 Lock 直接拷贝
                let mut ptr: *mut u8 = std::ptr::null_mut();
                let mut cur_len: u32 = 0;
                if buffer.Lock(&mut ptr, None, Some(&mut cur_len)).is_err() {
                    return None;
                }
                let ok = !ptr.is_null() && (cur_len as usize) >= needed;
                if ok {
                    std::ptr::copy_nonoverlapping(ptr, self.scratch.as_mut_ptr(), needed);
                }
                let _ = buffer.Unlock();
                if !ok {
                    return None;
                }
            }

            let dur_100ns = sample.GetSampleDuration().unwrap_or(0);
            let duration = if dur_100ns > 0 {
                Duration::from_nanos((dur_100ns as u64).saturating_mul(100))
                    .clamp(Duration::from_millis(4), Duration::from_secs(1))
            } else {
                self.native_frame_duration
            };

            let y_len = self.width as usize * self.height as usize;
            let (y, uv) = self.scratch.split_at(y_len);
            Some(Nv12FrameRef {
                width: self.width,
                height: self.height,
                y,
                uv,
                duration,
            })
        }
    }
}

impl Drop for VideoDecoder {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// 线程协作停止标志。
#[derive(Clone, Default)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }
    pub fn stop(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_stopped(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
