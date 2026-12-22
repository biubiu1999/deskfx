//! 基于 GDI+ 的 32bpp PARGB 抗锯齿绘制表面。
//!
//! 直接用 `GdipCreateBitmapFromScan0` 绑定 `CreateDIBSection` 的预乘像素内存，
//! 使圆角矩形、描边、指针、进度条与文字全部原生抗锯齿并直接输出给 `UpdateLayeredWindow`。

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Graphics::GdiPlus::{
    DashCapFlat, FillModeWinding, FontStyleBold, FontStyleRegular, FontStyleStrikeout,
    GdipAddPathArc, GdipAddPathLine, GdipClosePathFigure, GdipCreateBitmapFromScan0,
    GdipCreateFont, GdipCreateFontFamilyFromName, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDisposeImage, GdipDrawEllipse, GdipDrawLine, GdipDrawPath,
    GdipDrawString, GdipFillEllipse, GdipFillPath, GdipGetImageGraphicsContext, GdipGraphicsClear,
    GdipSetPenLineCap197819, GdipSetSmoothingMode, GdipSetStringFormatAlign,
    GdipSetStringFormatLineAlign, GdipSetStringFormatTrimming, GdipSetTextRenderingHint,
    GdiplusStartup, GdiplusStartupInput, GpBitmap, GpBrush, GpFont, GpFontFamily, GpGraphics,
    GpImage, GpPath, GpPen, GpSolidFill, GpStringFormat, LineCapRound, RectF, SmoothingModeAntiAlias,
    Status, StringAlignment, StringAlignmentCenter, StringAlignmentFar, StringAlignmentNear,
    StringTrimmingEllipsisCharacter, TextRenderingHintAntiAliasGridFit, UnitPixel,
};

use crate::win::wide;

/// PixelFormat32bppPARGB（预乘 Alpha，与 UpdateLayeredWindow + AC_SRC_ALPHA 完全一致）。
const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;

/// 水平/垂直文本对齐方式。
#[derive(Clone, Copy)]
pub enum Align {
    Near,
    Center,
    Far,
}

impl Align {
    fn to_gdip(self) -> StringAlignment {
        match self {
            Align::Near => StringAlignmentNear,
            Align::Center => StringAlignmentCenter,
            Align::Far => StringAlignmentFar,
        }
    }
}

/// 进程内初始化一次 GDI+。
fn ensure_gdiplus() {
    static TOKEN: OnceLock<usize> = OnceLock::new();
    TOKEN.get_or_init(|| unsafe {
        let mut token: usize = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let _ = GdiplusStartup(&mut token, &input, std::ptr::null_mut());
        token
    });
}

/// 32bpp 预乘 Alpha 表面。
pub struct Surface {
    pub width: i32,
    pub height: i32,
    mem_dc: HDC,
    dib: HBITMAP,
    old_dib: HGDIOBJ,
    bitmap: *mut GpBitmap,
    graphics: *mut GpGraphics,
    font_family: *mut GpFontFamily,
}

impl Surface {
    pub fn new(width: i32, height: i32) -> Result<Self, String> {
        ensure_gdiplus();
        if width <= 0 || height <= 0 {
            return Err(format!("表面尺寸非法: {width}x{height}"));
        }
        unsafe {
            let screen = GetDC(HWND(std::ptr::null_mut()));
            let mem_dc = CreateCompatibleDC(screen);
            ReleaseDC(HWND(std::ptr::null_mut()), screen);

            let (dib, bits) = create_dib(mem_dc, width, height)?;
            let old_dib = SelectObject(mem_dc, dib);
            let (bitmap, graphics) = create_gdip_context(width, height, bits)?;
            let font_family = create_default_font_family();

            Ok(Self {
                width,
                height,
                mem_dc,
                dib,
                old_dib,
                bitmap,
                graphics,
                font_family,
            })
        }
    }

    pub fn resize(&mut self, width: i32, height: i32) -> Result<(), String> {
        let width = width.max(8);
        let height = height.max(8);
        if width == self.width && height == self.height {
            return Ok(());
        }
        unsafe {
            let (dib, bits) = create_dib(self.mem_dc, width, height)?;
            let (bitmap, graphics) = create_gdip_context(width, height, bits)?;

            // 先释放旧 GDI+ 对象，再替换 DIB
            if !self.graphics.is_null() {
                let _ = GdipDeleteGraphics(self.graphics);
            }
            if !self.bitmap.is_null() {
                let _ = GdipDisposeImage(self.bitmap as *mut GpImage);
            }
            SelectObject(self.mem_dc, self.old_dib);
            let _ = DeleteObject(self.dib);

            self.old_dib = SelectObject(self.mem_dc, dib);
            self.dib = dib;
            self.bitmap = bitmap;
            self.graphics = graphics;
            self.width = width;
            self.height = height;
        }
        Ok(())
    }

    /// 清空为全透明。
    pub fn clear(&mut self) {
        unsafe {
            let _ = GdipGraphicsClear(self.graphics, 0x0000_0000);
        }
    }

    /// 填充抗锯齿圆角矩形。
    pub fn fill_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, argb: u32) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let path = build_round_rect_path(x, y, w, h, radius);
            if path.is_null() {
                return;
            }
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == Status(0) && !brush.is_null() {
                let _ = GdipFillPath(self.graphics, brush as *mut GpBrush, path);
                let _ = GdipDeleteBrush(brush as *mut GpBrush);
            }
            let _ = GdipDeletePath(path);
        }
    }

    /// 描边抗锯齿圆角矩形。
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_round_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_width: f32,
        argb: u32,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let path = build_round_rect_path(x, y, w, h, radius);
            if path.is_null() {
                return;
            }
            let mut pen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(argb, stroke_width, UnitPixel, &mut pen) == Status(0)
                && !pen.is_null()
            {
                let _ = GdipDrawPath(self.graphics, pen, path);
                let _ = GdipDeletePen(pen);
            }
            let _ = GdipDeletePath(path);
        }
    }

    /// 填充仅顶部两角圆角、底部两角直角的矩形（用于与外框无缝贴合的标题栏）。
    pub fn fill_top_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, argb: u32) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let path = build_top_round_rect_path(x, y, w, h, radius);
            if path.is_null() {
                return;
            }
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == Status(0) && !brush.is_null() {
                let _ = GdipFillPath(self.graphics, brush as *mut GpBrush, path);
                let _ = GdipDeleteBrush(brush as *mut GpBrush);
            }
            let _ = GdipDeletePath(path);
        }
    }

    /// 填充仅底部两角圆角、顶部两角直角的矩形（用于标题栏下方的底板无缝衔接）。
    pub fn fill_bottom_round_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        argb: u32,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            let path = build_bottom_round_rect_path(x, y, w, h, radius);
            if path.is_null() {
                return;
            }
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == Status(0) && !brush.is_null() {
                let _ = GdipFillPath(self.graphics, brush as *mut GpBrush, path);
                let _ = GdipDeleteBrush(brush as *mut GpBrush);
            }
            let _ = GdipDeletePath(path);
        }
    }

    /// 画抗锯齿圆头直线。
    pub fn draw_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, argb: u32) {
        unsafe {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(argb, width, UnitPixel, &mut pen) == Status(0) && !pen.is_null() {
                let _ = GdipSetPenLineCap197819(pen, LineCapRound, LineCapRound, DashCapFlat);
                let _ = GdipDrawLine(self.graphics, pen, x1, y1, x2, y2);
                let _ = GdipDeletePen(pen);
            }
        }
    }

    /// 填充抗锯齿圆。
    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, argb: u32) {
        unsafe {
            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == Status(0) && !brush.is_null() {
                let _ = GdipFillEllipse(
                    self.graphics,
                    brush as *mut GpBrush,
                    cx - r,
                    cy - r,
                    r * 2.0,
                    r * 2.0,
                );
                let _ = GdipDeleteBrush(brush as *mut GpBrush);
            }
        }
    }

    /// 描边抗锯齿圆。
    pub fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, width: f32, argb: u32) {
        unsafe {
            let mut pen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(argb, width, UnitPixel, &mut pen) == Status(0) && !pen.is_null() {
                let _ = GdipDrawEllipse(self.graphics, pen, cx - r, cy - r, r * 2.0, r * 2.0);
                let _ = GdipDeletePen(pen);
            }
        }
    }

    /// 去掉末尾多余的点号与空白（含全角空格），避免省略号叠加成四连点。
    pub fn trim_trailing_dots(s: &str) -> String {
        let t = s.trim_end_matches(['.', ' ', '\u{3000}']);
        if t.is_empty() {
            s.to_string()
        } else {
            t.to_string()
        }
    }

    /// 绘制抗锯齿文本（支持加粗、删除线、省略号裁切、对齐）。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        text: &str,
        size_px: f32,
        bold: bool,
        strikeout: bool,
        h_align: Align,
        v_align: Align,
        argb: u32,
    ) {
        if self.font_family.is_null() || text.is_empty() {
            return;
        }
        // 先去掉末尾的点号/空格，避免 GDI+ 省略号叠加出「....」这种四连点
        let cleaned = Self::trim_trailing_dots(text);
        let text: &str = &cleaned;
        let mut style = if bold {
            FontStyleBold.0
        } else {
            FontStyleRegular.0
        };
        if strikeout {
            style |= FontStyleStrikeout.0;
        }
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let rect = RectF {
            X: x,
            Y: y,
            Width: w,
            Height: h,
        };

        unsafe {
            let mut font: *mut GpFont = std::ptr::null_mut();
            if GdipCreateFont(self.font_family, size_px, style, UnitPixel, &mut font) != Status(0)
                || font.is_null()
            {
                return;
            }
            let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
            // StringFormatFlagsNoWrap = 0x00001000
            let _ = GdipCreateStringFormat(0x0000_1000, 0, &mut fmt);
            if !fmt.is_null() {
                let _ = GdipSetStringFormatAlign(fmt, h_align.to_gdip());
                let _ = GdipSetStringFormatLineAlign(fmt, v_align.to_gdip());
                let _ = GdipSetStringFormatTrimming(fmt, StringTrimmingEllipsisCharacter);
            }

            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == Status(0) && !brush.is_null() {
                let _ = GdipDrawString(
                    self.graphics,
                    PCWSTR(utf16.as_ptr()),
                    utf16.len() as i32,
                    font,
                    &rect,
                    fmt,
                    brush as *const GpBrush,
                );
                let _ = GdipDeleteBrush(brush as *mut GpBrush);
            }
            if !fmt.is_null() {
                let _ = GdipDeleteStringFormat(fmt);
            }
            let _ = GdipDeleteFont(font);
        }
    }

    /// 绘制自动换行的多行抗锯齿文本（用于记事本正文与待办内容）。
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_wrapped(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        text: &str,
        size_px: f32,
        bold: bool,
        h_align: Align,
        v_align: Align,
        argb: u32,
    ) {
        if self.font_family.is_null() || text.is_empty() || w <= 0.0 || h <= 0.0 {
            return;
        }
        let style = if bold {
            FontStyleBold.0
        } else {
            FontStyleRegular.0
        };
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let rect = RectF {
            X: x,
            Y: y,
            Width: w,
            Height: h,
        };

        unsafe {
            let mut font: *mut GpFont = std::ptr::null_mut();
            if GdipCreateFont(self.font_family, size_px, style, UnitPixel, &mut font) != Status(0)
                || font.is_null()
            {
                return;
            }
            let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
            let _ = GdipCreateStringFormat(0, 0, &mut fmt);
            if !fmt.is_null() {
                let _ = GdipSetStringFormatAlign(fmt, h_align.to_gdip());
                let _ = GdipSetStringFormatLineAlign(fmt, v_align.to_gdip());
                let _ = GdipSetStringFormatTrimming(fmt, StringTrimmingEllipsisCharacter);
            }

            let mut brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb, &mut brush) == Status(0) && !brush.is_null() {
                let _ = GdipDrawString(
                    self.graphics,
                    PCWSTR(utf16.as_ptr()),
                    utf16.len() as i32,
                    font,
                    &rect,
                    fmt,
                    brush as *const GpBrush,
                );
                let _ = GdipDeleteBrush(brush as *mut GpBrush);
            }
            if !fmt.is_null() {
                let _ = GdipDeleteStringFormat(fmt);
            }
            let _ = GdipDeleteFont(font);
        }
    }

    /// 供 `UpdateLayeredWindow` 提交的内存 DC。
    pub fn dc(&self) -> HDC {
        self.mem_dc
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.font_family.is_null() {
                let _ = GdipDeleteFontFamily(self.font_family);
            }
            if !self.graphics.is_null() {
                let _ = GdipDeleteGraphics(self.graphics);
            }
            if !self.bitmap.is_null() {
                let _ = GdipDisposeImage(self.bitmap as *mut GpImage);
            }
            SelectObject(self.mem_dc, self.old_dib);
            let _ = DeleteObject(self.dib);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

unsafe fn create_dib(mem_dc: HDC, width: i32, height: i32) -> Result<(HBITMAP, *mut u8), String> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // 自上而下
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: (width as usize * height as usize * 4) as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut u8 = std::ptr::null_mut();
    let dib = CreateDIBSection(
        mem_dc,
        &bmi,
        DIB_RGB_COLORS,
        &mut bits as *mut *mut u8 as *mut *mut c_void,
        HANDLE::default(),
        0,
    )
    .map_err(|e| format!("CreateDIBSection 失败: {e:?}"))?;
    Ok((dib, bits))
}

unsafe fn create_gdip_context(
    width: i32,
    height: i32,
    bits: *mut u8,
) -> Result<(*mut GpBitmap, *mut GpGraphics), String> {
    let mut bitmap: *mut GpBitmap = std::ptr::null_mut();
    let st = GdipCreateBitmapFromScan0(
        width,
        height,
        width * 4,
        PIXEL_FORMAT_32BPP_PARGB,
        Some(bits as *const u8),
        &mut bitmap,
    );
    if st != Status(0) || bitmap.is_null() {
        return Err(format!("GdipCreateBitmapFromScan0 失败: {st:?}"));
    }

    let mut graphics: *mut GpGraphics = std::ptr::null_mut();
    let st = GdipGetImageGraphicsContext(bitmap as *mut GpImage, &mut graphics);
    if st != Status(0) || graphics.is_null() {
        let _ = GdipDisposeImage(bitmap as *mut GpImage);
        return Err(format!("GdipGetImageGraphicsContext 失败: {st:?}"));
    }

    let _ = GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
    let _ = GdipSetTextRenderingHint(graphics, TextRenderingHintAntiAliasGridFit);
    Ok((bitmap, graphics))
}

unsafe fn create_default_font_family() -> *mut GpFontFamily {
    for name in ["Microsoft YaHei UI", "Segoe UI", "SimHei"] {
        let w = wide(name);
        let mut family: *mut GpFontFamily = std::ptr::null_mut();
        if GdipCreateFontFamilyFromName(PCWSTR(w.as_ptr()), std::ptr::null_mut(), &mut family)
            == Status(0)
            && !family.is_null()
        {
            return family;
        }
    }
    std::ptr::null_mut()
}

unsafe fn build_round_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> *mut GpPath {
    let mut path: *mut GpPath = std::ptr::null_mut();
    if GdipCreatePath(FillModeWinding, &mut path) != Status(0) || path.is_null() {
        return std::ptr::null_mut();
    }
    let r = radius.clamp(0.0, (w.min(h) * 0.5).max(0.0));
    let d = (r * 2.0).max(0.1);
    let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    let _ = GdipClosePathFigure(path);
    path
}

unsafe fn build_top_round_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> *mut GpPath {
    let mut path: *mut GpPath = std::ptr::null_mut();
    if GdipCreatePath(FillModeWinding, &mut path) != Status(0) || path.is_null() {
        return std::ptr::null_mut();
    }
    let r = radius.clamp(0.0, (w * 0.5).min(h).max(0.0));
    let d = (r * 2.0).max(0.1);
    let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    let _ = GdipAddPathLine(path, x + w, y + r, x + w, y + h);
    let _ = GdipAddPathLine(path, x + w, y + h, x, y + h);
    let _ = GdipAddPathLine(path, x, y + h, x, y + r);
    let _ = GdipClosePathFigure(path);
    path
}

unsafe fn build_bottom_round_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> *mut GpPath {
    let mut path: *mut GpPath = std::ptr::null_mut();
    if GdipCreatePath(FillModeWinding, &mut path) != Status(0) || path.is_null() {
        return std::ptr::null_mut();
    }
    let r = radius.clamp(0.0, (w * 0.5).min(h).max(0.0));
    let d = (r * 2.0).max(0.1);
    let _ = GdipAddPathLine(path, x, y, x + w, y);
    let _ = GdipAddPathLine(path, x + w, y, x + w, y + h - r);
    let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    let _ = GdipAddPathLine(path, x, y + h - r, x, y);
    let _ = GdipClosePathFigure(path);
    path
}
