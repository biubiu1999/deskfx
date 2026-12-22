//! D3D11 渲染器。
//!
//! 负责把解码后的帧绘制到壁纸窗口：
//! - 视频路径：NV12 的 Y / UV 两个平面分别上传到 R8、R8G8 纹理，由 shader 做 BT.709 YUV→RGB；
//! - 静态图路径：解码为 BGRA 后上传到 B8G8R8A8 纹理；
//! - 纯色路径：直接清屏。
//!
//! 所有动态纹理均使用 `Map(D3D11_MAP_WRITE_DISCARD)` + 按行拷贝上传，支持 Fill/Fit/Stretch 缩放。

use std::ffi::c_void;

use windows::core::PCSTR;
use windows::Win32::Foundation::{BOOL, HWND, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
    D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, ID3DBlob, ID3DInclude,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_FLOAT32_MAX, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_WRITE_DISCARD, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_SAMPLER_DESC, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8_UNORM,
    DXGI_FORMAT_R8_UNORM, DXGI_MODE_DESC, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIFactory2, IDXGIOutput, IDXGISwapChain, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_PRESENT, DXGI_SCALING_NONE, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use crate::config::ScaleMode;
use crate::logger::{log_error, log_info};

/// 顶点着色器：全屏三角形（正确翻转 V 轴，使纹理原点左上角对齐屏幕左上角）。
const VS_SRC: &str = r#"
struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

VSOut VSMain(uint vid : SV_VertexID)
{
    // 顺时针（CW）绕序，避免默认背面剔除：
    // vid=0: (-1,-1) 左下 -> uv=(0, 1)
    // vid=1: (-1, 3) 左上 -> uv=(0,-1)
    // vid=2: ( 3,-1) 右下 -> uv=(2, 1)
    float2 pos = float2((vid == 2) ? 3.0 : -1.0, (vid == 1) ? 3.0 : -1.0);
    VSOut o;
    o.pos = float4(pos, 0.0, 1.0);
    o.uv = float2((vid == 2) ? 2.0 : 0.0, (vid == 1) ? -1.0 : 1.0);
    return o;
}
"#;

/// 像素着色器：NV12 → RGB（BT.709 limited range）。
const PS_YUV_SRC: &str = r#"
Texture2D<float4> texY : register(t0);
Texture2D<float4> texUV : register(t1);
SamplerState samp : register(s0);

float4 PSMain(float4 pos : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
{
    float y = texY.Sample(samp, uv).r;
    float2 uvC = texUV.Sample(samp, uv).rg;

    float yy = (y - 0.0625) * 1.164383;
    float u = uvC.r - 0.5;
    float v = uvC.g - 0.5;
    float3 rgb = saturate(float3(
        yy + 1.792741 * v,
        yy - 0.213249 * u - 0.532909 * v,
        yy + 2.112402 * u));
    return float4(rgb, 1.0);
}
"#;

/// 像素着色器：直接采样 BGRA 纹理。
const PS_BGRA_SRC: &str = r#"
Texture2D<float4> tex : register(t0);
SamplerState samp : register(s0);

float4 PSMain(float4 pos : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
{
    return tex.Sample(samp, uv);
}
"#;

/// 像素着色器：纯色填充（用于按屏绘制纯色背景）。
const PS_SOLID_SRC: &str = r#"
cbuffer SolidCB : register(b0)
{
    float4 solidColor;
};

float4 PSMain(float4 pos : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
{
    return solidColor;
}
"#;

/// 像素着色器：鼠标滑过互动特效（0=水波涟漪, 1=流光拖尾, 2=星尘粒子）。
const PS_EFFECT_SRC: &str = r#"
cbuffer EffectCB : register(b0)
{
    float2 resolution;
    uint effectKind;
    uint pointCount;
    float4 baseColor; // rgb + intensity
    float4 pts[32];   // xy = pixel pos, z = age (0..1), w = radius/size
};

float4 PSMain(float4 pos : SV_POSITION, float2 uv : TEXCOORD0) : SV_TARGET
{
    float2 p = pos.xy;
    float3 accum = float3(0.0, 0.0, 0.0);
    float alpha = 0.0;
    float intensity = baseColor.a;

    [loop]
    for (uint i = 0; i < pointCount && i < 32; ++i)
    {
        float4 pt = pts[i];
        float2 d = p - pt.xy;
        float dist = length(d);
        float age = saturate(pt.z);
        float fade = (1.0 - age) * (1.0 - age);

        if (effectKind == 0)
        {
            // 水波涟漪：双环扩散 + 柔和中心高光
            float maxR = max(pt.w, 1.0);
            float r = age * maxR;
            float ringW = lerp(10.0, 26.0, age);
            float ring1 = exp(-pow((dist - r) / ringW, 2.0));
            float ring2 = exp(-pow((dist - r * 0.68) / (ringW * 0.75), 2.0)) * 0.55;
            float core = exp(-dist * dist / (maxR * maxR * 0.08)) * (1.0 - age) * 0.35;
            float contrib = (ring1 + ring2 + core) * fade * 0.72 * intensity;
            float3 tint = lerp(baseColor.rgb, float3(1.0, 1.0, 1.0), ring1 * 0.35);
            accum += tint * contrib;
            alpha += contrib;
        }
        else if (effectKind == 1)
        {
            // 流光拖尾：丝滑径向光晕
            float radius = max(pt.w, 1.0) * lerp(1.0, 0.45, age);
            float g = exp(-(dist * dist) / (radius * radius * 0.55));
            float core = exp(-(dist * dist) / (radius * radius * 0.09)) * 0.65;
            float contrib = (g * 0.55 + core) * fade * 0.65 * intensity;
            float3 tint = lerp(baseColor.rgb, float3(1.0, 1.0, 1.0), core * 0.55);
            accum += tint * contrib;
            alpha += contrib;
        }
        else
        {
            // 星尘粒子：四角星芒 + 柔和光点
            float sz = max(pt.w, 1.0) * lerp(1.15, 0.35, age);
            float2 ad = abs(d);
            float core = exp(-(dist * dist) / (sz * sz * 0.45));
            float crossX = exp(-ad.y / (sz * 0.22)) * exp(-ad.x / (sz * 2.1));
            float crossY = exp(-ad.x / (sz * 0.22)) * exp(-ad.y / (sz * 2.1));
            float star = (core + (crossX + crossY) * 0.48) * fade * 0.85 * intensity;
            float3 tint = lerp(baseColor.rgb, float3(1.0, 1.0, 1.0), saturate(core * 0.75));
            accum += tint * star;
            alpha += star;
        }
    }

    alpha = saturate(alpha);
    if (alpha < 0.002) discard;
    return float4(saturate(accum), alpha);
}
"#;

/// 最大活跃鼠标特效点数（与 HLSL `pts[32]` 一致）。
pub const MAX_EFFECT_POINTS: usize = 32;

/// 鼠标特效着色器常量缓冲区（16 字节对齐）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MouseEffectUniform {
    pub resolution: [f32; 2],
    pub effect_kind: u32,
    pub point_count: u32,
    pub base_color: [f32; 4],
    pub pts: [[f32; 4]; MAX_EFFECT_POINTS],
}

impl Default for MouseEffectUniform {
    fn default() -> Self {
        Self {
            resolution: [1920.0, 1080.0],
            effect_kind: 0,
            point_count: 0,
            base_color: [0.38, 0.65, 0.98, 0.8],
            pts: [[0.0; 4]; MAX_EFFECT_POINTS],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SolidUniform {
    color: [f32; 4],
}

/// 渲染器使用的帧数据。
pub enum FrameData<'a> {
    /// NV12 帧
    Nv12 {
        y: &'a [u8],
        uv: &'a [u8],
        width: u32,
        height: u32,
    },
    /// BGRA 帧
    Bgra {
        pixels: &'a [u8],
        width: u32,
        height: u32,
    },
}

/// D3D11 渲染器。
pub struct Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain,
    render_target: Option<ID3D11RenderTargetView>,

    // 视频路径
    y_texture: ID3D11Texture2D,
    uv_texture: ID3D11Texture2D,
    y_srv: ID3D11ShaderResourceView,
    uv_srv: ID3D11ShaderResourceView,

    // 图片路径
    img_texture: ID3D11Texture2D,
    img_srv: ID3D11ShaderResourceView,

    ps_yuv: ID3D11PixelShader,
    ps_bgra: ID3D11PixelShader,
    ps_solid: ID3D11PixelShader,
    ps_effect: ID3D11PixelShader,
    vs: ID3D11VertexShader,
    sampler: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    blend_alpha: ID3D11BlendState,
    solid_cb: ID3D11Buffer,
    effect_cb: ID3D11Buffer,

    cur_width: u32,
    cur_height: u32,
}

impl Renderer {
    /// 为指定窗口创建渲染器。
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self, String> {
        let width = width.max(1);
        let height = height.max(1);
        unsafe {
            let (device, context) = create_device()?;
            let swap_chain = create_swap_chain(&device, hwnd, width, height)?;

            let back_buffer: ID3D11Texture2D = swap_chain
                .GetBuffer(0)
                .map_err(|e| format!("GetBuffer: {e:?}"))?;
            let mut render_target: Option<ID3D11RenderTargetView> = None;
            device
                .CreateRenderTargetView(&back_buffer, None, Some(&mut render_target))
                .map_err(|e| format!("CreateRenderTargetView: {e:?}"))?;
            let render_target = Some(render_target.ok_or("渲染目标创建返回空")?);

            let vs = create_vertex_shader(&device, VS_SRC)?;
            let ps_yuv = create_pixel_shader(&device, PS_YUV_SRC)?;
            let ps_bgra = create_pixel_shader(&device, PS_BGRA_SRC)?;
            let ps_solid = create_pixel_shader(&device, PS_SOLID_SRC)?;
            let ps_effect = create_pixel_shader(&device, PS_EFFECT_SRC)?;

            // 双线性插值采样器，避免缩放锯齿
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: D3D11_FLOAT32_MAX,
                ..Default::default()
            };
            let mut sampler: Option<ID3D11SamplerState> = None;
            device
                .CreateSamplerState(&sampler_desc, Some(&mut sampler))
                .map_err(|e| format!("CreateSamplerState: {e:?}"))?;
            let sampler = sampler.ok_or("采样器创建返回空")?;

            // 禁用背面剔除并开启 Scissor 裁剪，确保多屏分区域 Fill 缩放互不越界
            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: BOOL(1),
                ScissorEnable: BOOL(1),
                ..Default::default()
            };
            let mut rasterizer: Option<ID3D11RasterizerState> = None;
            device
                .CreateRasterizerState(&rast_desc, Some(&mut rasterizer))
                .map_err(|e| format!("CreateRasterizerState: {e:?}"))?;
            let rasterizer = rasterizer.ok_or("光栅化状态创建返回空")?;

            // Alpha 混合状态（用于鼠标特效叠加层）
            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: BOOL(1),
                SrcBlend: D3D11_BLEND_SRC_ALPHA,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend_alpha: Option<ID3D11BlendState> = None;
            device
                .CreateBlendState(&blend_desc, Some(&mut blend_alpha))
                .map_err(|e| format!("CreateBlendState: {e:?}"))?;
            let blend_alpha = blend_alpha.ok_or("混合状态创建返回空")?;

            let solid_cb = create_constant_buffer(&device, std::mem::size_of::<SolidUniform>() as u32)?;
            let effect_cb = create_constant_buffer(
                &device,
                std::mem::size_of::<MouseEffectUniform>() as u32,
            )?;

            let (y_texture, uv_texture, y_srv, uv_srv) = create_nv12_textures(&device, 2, 2)?;
            let (img_texture, img_srv) = create_bgra_texture(&device, 2, 2)?;

            Ok(Self {
                device,
                context,
                swap_chain,
                render_target,
                y_texture,
                uv_texture,
                y_srv,
                uv_srv,
                img_texture,
                img_srv,
                ps_yuv,
                ps_bgra,
                ps_solid,
                ps_effect,
                vs,
                sampler,
                rasterizer,
                blend_alpha,
                solid_cb,
                effect_cb,
                cur_width: width,
                cur_height: height,
            })
        }
    }

    /// 窗口尺寸变化时重建交换链与渲染目标。
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (width == self.cur_width && height == self.cur_height) {
            return;
        }
        unsafe {
            self.context.OMSetRenderTargets(None, None);
            self.render_target = None;
            let _ = self.swap_chain.ResizeBuffers(
                2,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            );
            if let Ok(back_buffer) = self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) {
                let mut rt: Option<ID3D11RenderTargetView> = None;
                if self
                    .device
                    .CreateRenderTargetView(&back_buffer, None, Some(&mut rt))
                    .is_ok()
                {
                    self.render_target = rt;
                }
            }
            self.cur_width = width;
            self.cur_height = height;
        }
    }

    /// 开始一帧渲染（绑定渲染目标并清屏）。
    pub fn begin_frame(&mut self) -> Result<(), String> {
        unsafe {
            let rt = self.render_target.clone().ok_or("渲染目标未就绪")?;
            self.context.OMSetRenderTargets(Some(&[Some(rt.clone())]), None);
            self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
            self.context.RSSetState(&self.rasterizer);
            self.context.ClearRenderTargetView(&rt, &[0.0, 0.0, 0.0, 1.0]);
            self.context
                .IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.IASetInputLayout(None);
            self.context.VSSetShader(&self.vs, None);
            Ok(())
        }
    }

    /// 在指定目标区域内上传并绘制一帧（支持多屏独立裁切，互不越界）。
    pub fn draw_region(
        &mut self,
        frame: &FrameData<'_>,
        scale: ScaleMode,
        dst: (i32, i32, u32, u32),
    ) -> Result<(), String> {
        let (src_w, src_h) = match frame {
            FrameData::Nv12 { width, height, .. } | FrameData::Bgra { width, height, .. } => {
                (*width, *height)
            }
        };
        if src_w == 0 || src_h == 0 || dst.2 == 0 || dst.3 == 0 {
            return Ok(());
        }

        unsafe {
            self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
            let mut viewport = compute_viewport(dst.2, dst.3, src_w, src_h, scale);
            viewport.TopLeftX += dst.0 as f32;
            viewport.TopLeftY += dst.1 as f32;
            let scissor = RECT {
                left: dst.0.max(0),
                top: dst.1.max(0),
                right: (dst.0 + dst.2 as i32).min(self.cur_width as i32),
                bottom: (dst.1 + dst.3 as i32).min(self.cur_height as i32),
            };
            self.context.RSSetViewports(Some(&[viewport]));
            self.context.RSSetScissorRects(Some(&[scissor]));

            match frame {
                FrameData::Nv12 {
                    y,
                    uv,
                    width,
                    height,
                } => {
                    self.ensure_nv12_size(*width, *height)?;
                    upload_plane(&self.context, &self.y_texture, y, *width, *height, 1);
                    upload_plane(
                        &self.context,
                        &self.uv_texture,
                        uv,
                        (*width / 2).max(1),
                        (*height / 2).max(1),
                        2,
                    );
                    self.context.PSSetShader(&self.ps_yuv, None);
                    self.context
                        .PSSetShaderResources(0, Some(&[Some(self.y_srv.clone())]));
                    self.context
                        .PSSetShaderResources(1, Some(&[Some(self.uv_srv.clone())]));
                }
                FrameData::Bgra {
                    pixels,
                    width,
                    height,
                } => {
                    self.ensure_bgra_size(*width, *height)?;
                    upload_plane(&self.context, &self.img_texture, pixels, *width, *height, 4);
                    self.context.PSSetShader(&self.ps_bgra, None);
                    self.context
                        .PSSetShaderResources(0, Some(&[Some(self.img_srv.clone())]));
                }
            }

            self.context
                .PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context.Draw(3, 0);
            Ok(())
        }
    }

    /// 在指定目标区域绘制纯色背景。
    pub fn draw_solid_region(&mut self, argb: u32, dst: (i32, i32, u32, u32)) {
        if dst.2 == 0 || dst.3 == 0 {
            return;
        }
        unsafe {
            self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
            let viewport = D3D11_VIEWPORT {
                TopLeftX: dst.0 as f32,
                TopLeftY: dst.1 as f32,
                Width: dst.2 as f32,
                Height: dst.3 as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = RECT {
                left: dst.0.max(0),
                top: dst.1.max(0),
                right: (dst.0 + dst.2 as i32).min(self.cur_width as i32),
                bottom: (dst.1 + dst.3 as i32).min(self.cur_height as i32),
            };
            self.context.RSSetViewports(Some(&[viewport]));
            self.context.RSSetScissorRects(Some(&[scissor]));

            let uniform = SolidUniform {
                color: [
                    ((argb >> 16) & 0xFF) as f32 / 255.0,
                    ((argb >> 8) & 0xFF) as f32 / 255.0,
                    (argb & 0xFF) as f32 / 255.0,
                    1.0,
                ],
            };
            upload_constant_buffer(&self.context, &self.solid_cb, &uniform);
            self.context.PSSetShader(&self.ps_solid, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.solid_cb.clone())]));
            self.context.Draw(3, 0);
        }
    }

    /// 叠加绘制鼠标滑过特效层（透明混合在所有壁纸内容之上）。
    pub fn draw_mouse_effect(&mut self, uniform: &MouseEffectUniform) {
        if uniform.point_count == 0 {
            return;
        }
        unsafe {
            let viewport = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.cur_width as f32,
                Height: self.cur_height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = RECT {
                left: 0,
                top: 0,
                right: self.cur_width as i32,
                bottom: self.cur_height as i32,
            };
            self.context.RSSetViewports(Some(&[viewport]));
            self.context.RSSetScissorRects(Some(&[scissor]));
            self.context
                .OMSetBlendState(&self.blend_alpha, None, 0xFFFF_FFFF);

            upload_constant_buffer(&self.context, &self.effect_cb, uniform);
            self.context.PSSetShader(&self.ps_effect, None);
            self.context
                .PSSetConstantBuffers(0, Some(&[Some(self.effect_cb.clone())]));
            self.context.Draw(3, 0);
            self.context.OMSetBlendState(None, None, 0xFFFF_FFFF);
        }
    }

    /// 提交当前帧到屏幕。
    pub fn present(&mut self) {
        unsafe {
            let _ = self.swap_chain.Present(1, DXGI_PRESENT(0));
        }
    }

    fn ensure_nv12_size(&mut self, width: u32, height: u32) -> Result<(), String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { self.y_texture.GetDesc(&mut desc) };
        if desc.Width == width && desc.Height == height {
            return Ok(());
        }
        let (y_texture, uv_texture, y_srv, uv_srv) =
            create_nv12_textures(&self.device, width, height)?;
        self.y_texture = y_texture;
        self.uv_texture = uv_texture;
        self.y_srv = y_srv;
        self.uv_srv = uv_srv;
        Ok(())
    }

    fn ensure_bgra_size(&mut self, width: u32, height: u32) -> Result<(), String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { self.img_texture.GetDesc(&mut desc) };
        if desc.Width == width && desc.Height == height {
            return Ok(());
        }
        let (img_texture, img_srv) = create_bgra_texture(&self.device, width, height)?;
        self.img_texture = img_texture;
        self.img_srv = img_srv;
        Ok(())
    }
}

/// 根据缩放模式计算视口（Fill 保持比例填满、Fit 保持比例留边、Stretch 拉伸铺满）。
fn compute_viewport(
    dst_w: u32,
    dst_h: u32,
    src_w: u32,
    src_h: u32,
    scale: ScaleMode,
) -> D3D11_VIEWPORT {
    let dw = dst_w as f32;
    let dh = dst_h as f32;
    let sw = src_w as f32;
    let sh = src_h as f32;

    let (x, y, w, h) = match scale {
        ScaleMode::Stretch => (0.0, 0.0, dw, dh),
        ScaleMode::Fit => {
            let src_ar = sw / sh;
            let dst_ar = dw / dh;
            if src_ar > dst_ar {
                let vh = dw / src_ar;
                (0.0, (dh - vh) * 0.5, dw, vh)
            } else {
                let vw = dh * src_ar;
                ((dw - vw) * 0.5, 0.0, vw, dh)
            }
        }
        ScaleMode::Fill => {
            let src_ar = sw / sh;
            let dst_ar = dw / dh;
            if src_ar > dst_ar {
                let vw = dh * src_ar;
                ((dw - vw) * 0.5, 0.0, vw, dh)
            } else {
                let vh = dw / src_ar;
                (0.0, (dh - vh) * 0.5, dw, vh)
            }
        }
    };

    D3D11_VIEWPORT {
        TopLeftX: x,
        TopLeftY: y,
        Width: w,
        Height: h,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    }
}

/// 创建与窗口绑定的交换链（先试 DXGI 1.2，子窗口场景回退 DXGI 1.0）。
fn create_swap_chain(
    device: &ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
) -> Result<IDXGISwapChain, String> {
    unsafe {
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))
            .map_err(|e| format!("CreateDXGIFactory2: {e:?}"))?;

        let desc1 = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        if let Ok(sc1) =
            factory.CreateSwapChainForHwnd(device, hwnd, &desc1, None, None::<&IDXGIOutput>)
        {
            log_info("交换链: CreateSwapChainForHwnd (DXGI 1.2) 成功");
            return Ok(sc1.into());
        }

        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            OutputWindow: hwnd,
            Windowed: windows::Win32::Foundation::BOOL(1),
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: 0,
        };
        let mut swap_chain: Option<IDXGISwapChain> = None;
        factory
            .CreateSwapChain(device, &desc, &mut swap_chain)
            .ok()
            .map_err(|e| format!("CreateSwapChain: {e:?}"))?;
        let sc = swap_chain.ok_or("交换链创建返回空")?;
        log_info("交换链: CreateSwapChain (DXGI 1.0) 成功");
        Ok(sc)
    }
}

/// 创建 D3D11 设备与上下文（优先硬件，失败回退 WARP）。
fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    unsafe {
        let feature_levels = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let sdk = windows::Win32::Graphics::Direct3D11::D3D11_SDK_VERSION;

        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL_11_0;
        let hw = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            sdk,
            Some(&mut device),
            Some(&mut feature_level),
            Some(&mut context),
        );
        if hw.is_ok() {
            if let (Some(d), Some(c)) = (device, context) {
                return Ok((d, c));
            }
        }
        let hw_err = hw.err();

        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL_11_0;
        let warp = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            None,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            sdk,
            Some(&mut device),
            Some(&mut feature_level),
            Some(&mut context),
        );
        match warp {
            Ok(()) => {
                let d = device.ok_or("WARP 设备创建返回空")?;
                let c = context.ok_or("WARP 上下文创建返回空")?;
                log_error(&format!("硬件 D3D11 不可用，已回退 WARP 软件渲染: {hw_err:?}"));
                Ok((d, c))
            }
            Err(e) => Err(format!(
                "D3D11 设备创建失败（硬件: {hw_err:?}，WARP: {e:?}）"
            )),
        }
    }
}

fn texture_desc_default(
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: 0,
        Height: 0,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
    }
}

/// 创建 NV12 的 Y（width x height, R8）与 UV（width/2 x height/2, R8G8）纹理及视图。
fn create_nv12_textures(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<
    (
        ID3D11Texture2D,
        ID3D11Texture2D,
        ID3D11ShaderResourceView,
        ID3D11ShaderResourceView,
    ),
    String,
> {
    unsafe {
        let y_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_R8_UNORM,
            ..texture_desc_default(DXGI_FORMAT_R8_UNORM)
        };
        let mut y_texture: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&y_desc, None, Some(&mut y_texture))
            .map_err(|e| format!("创建 Y 纹理失败: {e:?}"))?;
        let y_texture = y_texture.ok_or("Y 纹理创建返回空")?;
        let mut y_srv: Option<ID3D11ShaderResourceView> = None;
        device
            .CreateShaderResourceView(&y_texture, None, Some(&mut y_srv))
            .map_err(|e| format!("创建 Y 视图失败: {e:?}"))?;
        let y_srv = y_srv.ok_or("Y 视图创建返回空")?;

        let uv_desc = D3D11_TEXTURE2D_DESC {
            Width: (width / 2).max(1),
            Height: (height / 2).max(1),
            Format: DXGI_FORMAT_R8G8_UNORM,
            ..texture_desc_default(DXGI_FORMAT_R8G8_UNORM)
        };
        let mut uv_texture: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&uv_desc, None, Some(&mut uv_texture))
            .map_err(|e| format!("创建 UV 纹理失败: {e:?}"))?;
        let uv_texture = uv_texture.ok_or("UV 纹理创建返回空")?;
        let mut uv_srv: Option<ID3D11ShaderResourceView> = None;
        device
            .CreateShaderResourceView(&uv_texture, None, Some(&mut uv_srv))
            .map_err(|e| format!("创建 UV 视图失败: {e:?}"))?;
        let uv_srv = uv_srv.ok_or("UV 视图创建返回空")?;

        Ok((y_texture, uv_texture, y_srv, uv_srv))
    }
}

fn create_bgra_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView), String> {
    unsafe {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ..texture_desc_default(DXGI_FORMAT_B8G8R8A8_UNORM)
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|e| format!("创建图片纹理失败: {e:?}"))?;
        let texture = texture.ok_or("图片纹理创建返回空")?;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        device
            .CreateShaderResourceView(&texture, None, Some(&mut srv))
            .map_err(|e| format!("创建图片视图失败: {e:?}"))?;
        let srv = srv.ok_or("图片视图创建返回空")?;
        Ok((texture, srv))
    }
}

/// 通过 Map(WRITE_DISCARD) 按行上传像素到 DYNAMIC 纹理（遵守 D3D11 规范并处理 RowPitch 对齐）。
fn upload_plane(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    data: &[u8],
    tex_width: u32,
    tex_height: u32,
    bytes_per_texel: usize,
) {
    let row_bytes = tex_width as usize * bytes_per_texel;
    let needed = row_bytes * tex_height as usize;
    if data.len() < needed || row_bytes == 0 || tex_height == 0 {
        return;
    }
    unsafe {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if context
            .Map(texture, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .is_err()
        {
            return;
        }
        let dst_pitch = mapped.RowPitch as usize;
        let dst_base = mapped.pData as *mut u8;
        if dst_pitch == row_bytes {
            std::ptr::copy_nonoverlapping(data.as_ptr(), dst_base, needed);
        } else {
            for row in 0..tex_height as usize {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr().add(row * row_bytes),
                    dst_base.add(row * dst_pitch),
                    row_bytes,
                );
            }
        }
        context.Unmap(texture, 0);
    }
}

fn create_constant_buffer(device: &ID3D11Device, byte_width: u32) -> Result<ID3D11Buffer, String> {
    let aligned = (byte_width + 15) & !15;
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: aligned,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    unsafe {
        let mut buf: Option<ID3D11Buffer> = None;
        device
            .CreateBuffer(&desc, None, Some(&mut buf))
            .map_err(|e| format!("创建常量缓冲区失败: {e:?}"))?;
        buf.ok_or_else(|| "常量缓冲区创建返回空".to_string())
    }
}

fn upload_constant_buffer<T: Copy>(
    context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    value: &T,
) {
    unsafe {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if context
            .Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
            .is_ok()
        {
            std::ptr::copy_nonoverlapping(
                value as *const T as *const u8,
                mapped.pData as *mut u8,
                std::mem::size_of::<T>(),
            );
            context.Unmap(buffer, 0);
        }
    }
}

fn create_vertex_shader(device: &ID3D11Device, src: &str) -> Result<ID3D11VertexShader, String> {
    let bytecode = compile_shader(src, "VSMain", "vs_4_0")?;
    unsafe {
        let mut shader: Option<ID3D11VertexShader> = None;
        device
            .CreateVertexShader(&bytecode, None, Some(&mut shader))
            .map_err(|e| format!("创建顶点着色器失败: {e:?}"))?;
        shader.ok_or_else(|| "顶点着色器创建返回空".to_string())
    }
}

fn create_pixel_shader(device: &ID3D11Device, src: &str) -> Result<ID3D11PixelShader, String> {
    let bytecode = compile_shader(src, "PSMain", "ps_4_0")?;
    unsafe {
        let mut shader: Option<ID3D11PixelShader> = None;
        device
            .CreatePixelShader(&bytecode, None, Some(&mut shader))
            .map_err(|e| format!("创建像素着色器失败: {e:?}"))?;
        shader.ok_or_else(|| "像素着色器创建返回空".to_string())
    }
}

fn compile_shader(src: &str, entry: &str, target: &str) -> Result<Vec<u8>, String> {
    let bytes = src.as_bytes();
    let mut entry_z = entry.as_bytes().to_vec();
    entry_z.push(0);
    let mut target_z = target.as_bytes().to_vec();
    target_z.push(0);
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let hr = D3DCompile(
            bytes.as_ptr() as *const c_void,
            bytes.len(),
            PCSTR(c"shader.hlsl".as_ptr() as *const u8),
            None,
            None::<&ID3DInclude>,
            PCSTR(entry_z.as_ptr()),
            PCSTR(target_z.as_ptr()),
            1,
            0,
            &mut code,
            Some(&mut errors),
        );
        if hr.is_err() {
            let msg = match errors.as_ref() {
                Some(e) => {
                    let p = e.GetBufferPointer();
                    if p.is_null() {
                        "未知错误".to_string()
                    } else {
                        String::from_utf8_lossy(std::slice::from_raw_parts(
                            p as *const u8,
                            e.GetBufferSize(),
                        ))
                        .to_string()
                    }
                }
                None => "未知错误".to_string(),
            };
            log_error(&format!("着色器编译失败: {msg}"));
            return Err(format!("着色器编译失败: {msg}"));
        }
        let blob = code.ok_or("着色器编译返回空")?;
        let data = blob.GetBufferPointer();
        let size = blob.GetBufferSize();
        Ok(std::slice::from_raw_parts(data as *const u8, size).to_vec())
    }
}
