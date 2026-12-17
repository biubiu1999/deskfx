//! WIC 图片解码。
//!
//! 把 PNG / JPEG / BMP 等图片解码成 BGRA 像素缓冲，供 D3D11 上传。

use windows::core::PCWSTR;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppBGRA, IWICBitmapDecoder, IWICBitmapFrameDecode, IWICFormatConverter,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand, CLSID_WICImagingFactory,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
};

use crate::win::wide;

/// 解码后的图片。
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// BGRA 像素，行优先
    pub pixels: Vec<u8>,
}

/// WIC 工厂（进程内复用）。
pub struct WicFactory {
    factory: IWICImagingFactory,
}

impl WicFactory {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _ = hr; // 已是 STA 时忽略
            let factory: IWICImagingFactory = CoCreateInstance(
                &CLSID_WICImagingFactory,
                None,
                windows::Win32::System::Com::CLSCTX_INPROC_SERVER,
            )
            .map_err(|e| format!("创建 WIC 工厂失败: {e:?}"))?;
            Ok(Self { factory })
        }
    }

    /// 解码图片文件。
    pub fn decode(&self, path: &str) -> Result<DecodedImage, String> {
        unsafe {
            let wpath = wide(path);
            let decoder: IWICBitmapDecoder = self
                .factory
                .CreateDecoderFromFilename(
                    PCWSTR(wpath.as_ptr()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .map_err(|e| format!("打开图片失败: {e:?}"))?;

            let frame: IWICBitmapFrameDecode = decoder
                .GetFrame(0)
                .map_err(|e| format!("读取图片帧失败: {e:?}"))?;

            let mut width: u32 = 0;
            let mut height: u32 = 0;
            frame
                .GetSize(&mut width, &mut height)
                .map_err(|e| format!("读取图片尺寸失败: {e:?}"))?;
            if width == 0 || height == 0 {
                return Err("图片尺寸无效".to_string());
            }

            // 统一转成 32bpp BGRA
            let converter: IWICFormatConverter = self
                .factory
                .CreateFormatConverter()
                .map_err(|e| format!("创建格式转换器失败: {e:?}"))?;
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .map_err(|e| format!("初始化格式转换器失败: {e:?}"))?;

            let stride = width as usize * 4;
            let size = stride * height as usize;
            let mut pixels = vec![0u8; size];
            converter
                .CopyPixels(std::ptr::null(), stride as u32, &mut pixels)
                .map_err(|e| format!("复制像素失败: {e:?}"))?;

            Ok(DecodedImage {
                width,
                height,
                pixels,
            })
        }
    }
}

impl Drop for WicFactory {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
