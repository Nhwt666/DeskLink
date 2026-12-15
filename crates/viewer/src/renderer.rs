use crate::decoder::DecodedFrame;
use windows::Win32::Foundation::{HANDLE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA,
    D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_COLOR_WRITE_ENABLE_ALL,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_POINT,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_SUBRESOURCE_DATA, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0,
    D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VIEWPORT, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11BlendState, ID3D11Device,
    ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_FEATURE_PRESENT_ALLOW_TEARING, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_PRESENT_ALLOW_TEARING, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGIFactory5, IDXGISwapChain1,
    IDXGISwapChain2,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::core::{Interface, PCSTR};

const CURSOR_HLSL: &str = r#"
Texture2D tex0 : register(t0);
SamplerState samp0 : register(s0);

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint vid : SV_VertexID) {
    float2 uv = float2((vid & 1) ? 1.0 : 0.0, (vid & 2) ? 1.0 : 0.0);
    VSOut o;
    o.pos = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    return o;
}

float4 ps_main(VSOut i) : SV_Target {
    return tex0.Sample(samp0, i.uv);
}
"#;

#[derive(Clone, Copy, Debug, Default)]
pub struct CursorState {
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub width: u32,
    pub height: u32,
    pub hot_x: i32,
    pub hot_y: i32,
}

pub struct D3D11Renderer {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    swapchain: IDXGISwapChain1,
    waitable_handle: HANDLE,
    allow_tearing: bool,
    video_dev: ID3D11VideoDevice,
    video_ctx: ID3D11VideoContext,
    video_enum: Option<ID3D11VideoProcessorEnumerator>,
    video_proc: Option<ID3D11VideoProcessor>,
    vp_src_w: u32,
    vp_src_h: u32,
    /// Cached BGRA copy of the latest decoded video frame so cursor-only updates redraw in ~0.1ms!
    cached_bgra: Option<ID3D11Texture2D>,
    cached_out_view: Option<ID3D11VideoProcessorOutputView>,
    has_video_frame: bool,
    backbuffer_rtv: Option<ID3D11RenderTargetView>,
    out_w: u32,
    out_h: u32,
    stream_w: u32,
    stream_h: u32,
    // GPU cursor overlay pipeline
    cursor_vs: ID3D11VertexShader,
    cursor_ps: ID3D11PixelShader,
    cursor_blend: ID3D11BlendState,
    cursor_sampler: ID3D11SamplerState,
    cursor_srv: Option<ID3D11ShaderResourceView>,
    pub cursor: CursorState,
}

impl D3D11Renderer {
    pub fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self, String> {
        unsafe {
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut dev_opt = None;
            let mut ctx_opt = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev_opt),
                None,
                Some(&mut ctx_opt),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;

            let device = dev_opt.ok_or("D3D11 device None")?;
            let context = ctx_opt.ok_or("D3D11 context None")?;
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dxgi_dev: IDXGIDevice = device.cast().map_err(|e| e.to_string())?;
            let adapter = dxgi_dev.GetAdapter().map_err(|e| e.to_string())?;
            let factory: IDXGIFactory2 = adapter.GetParent().map_err(|e| e.to_string())?;

            // Enable DXGI_PRESENT_ALLOW_TEARING when supported so cursor/video never stalls on 60Hz VSync
            let mut allow_tearing = false;
            if let Ok(factory5) = factory.cast::<IDXGIFactory5>() {
                let mut supported: i32 = 0;
                if factory5
                    .CheckFeatureSupport(
                        DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                        &mut supported as *mut i32 as *mut std::ffi::c_void,
                        std::mem::size_of::<i32>() as u32,
                    )
                    .is_ok()
                {
                    allow_tearing = supported != 0;
                }
            }

            let sc_flags = if allow_tearing {
                (DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0
                    | DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0) as u32
            } else {
                DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32
            };

            let w = width.max(16);
            let h = height.max(16);
            let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: sc_flags,
            };

            let swapchain = factory
                .CreateSwapChainForHwnd(&device, hwnd, &sc_desc, None, None)
                .map_err(|e| format!("CreateSwapChainForHwnd: {e}"))?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            let sc2: IDXGISwapChain2 = swapchain.cast().map_err(|e| e.to_string())?;
            let _ = sc2.SetMaximumFrameLatency(1);
            let waitable_handle = sc2.GetFrameLatencyWaitableObject();

            let video_dev: ID3D11VideoDevice = device.cast().map_err(|e| e.to_string())?;
            let video_ctx: ID3D11VideoContext = context.cast().map_err(|e| e.to_string())?;

            // Compile tiny GPU cursor overlay shaders
            let vs_blob = compile_hlsl("vs_main\0", "vs_5_0\0")?;
            let ps_blob = compile_hlsl("ps_main\0", "ps_5_0\0")?;
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );
            let mut cursor_vs = None;
            device
                .CreateVertexShader(vs_bytes, None, Some(&mut cursor_vs))
                .map_err(|e| format!("CreateVertexShader: {e}"))?;
            let mut cursor_ps = None;
            device
                .CreatePixelShader(ps_bytes, None, Some(&mut cursor_ps))
                .map_err(|e| format!("CreatePixelShader: {e}"))?;

            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_SRC_ALPHA,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut cursor_blend = None;
            device
                .CreateBlendState(&blend_desc, Some(&mut cursor_blend))
                .map_err(|e| format!("CreateBlendState: {e}"))?;

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut cursor_sampler = None;
            device
                .CreateSamplerState(&samp_desc, Some(&mut cursor_sampler))
                .map_err(|e| format!("CreateSamplerState: {e}"))?;

            let mut renderer = Self {
                device,
                context,
                swapchain,
                waitable_handle,
                allow_tearing,
                video_dev,
                video_ctx,
                video_enum: None,
                video_proc: None,
                vp_src_w: 0,
                vp_src_h: 0,
                cached_bgra: None,
                cached_out_view: None,
                has_video_frame: false,
                backbuffer_rtv: None,
                out_w: w,
                out_h: h,
                stream_w: w,
                stream_h: h,
                cursor_vs: cursor_vs.unwrap(),
                cursor_ps: cursor_ps.unwrap(),
                cursor_blend: cursor_blend.unwrap(),
                cursor_sampler: cursor_sampler.unwrap(),
                cursor_srv: None,
                cursor: CursorState::default(),
            };
            renderer.rebuild_backbuffer_resources(w, h)?;
            Ok(renderer)
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        let w = width.max(16);
        let h = height.max(16);
        if w == self.out_w && h == self.out_h {
            return Ok(());
        }
        unsafe {
            self.backbuffer_rtv = None;
            self.cached_out_view = None;
            self.cached_bgra = None;
            self.video_proc = None;
            self.video_enum = None;
            self.context.Flush();
            let sc_flags = if self.allow_tearing {
                DXGI_SWAP_CHAIN_FLAG(
                    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0
                        | DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0,
                )
            } else {
                DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
            };
            self.swapchain
                .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, sc_flags)
                .map_err(|e| format!("ResizeBuffers({w}x{h}): {e}"))?;
            self.out_w = w;
            self.out_h = h;
            self.has_video_frame = false;
            self.rebuild_backbuffer_resources(w, h)
        }
    }

    unsafe fn rebuild_backbuffer_resources(&mut self, w: u32, h: u32) -> Result<(), String> {
        let bb: ID3D11Texture2D = self
            .swapchain
            .GetBuffer(0)
            .map_err(|e| format!("GetBuffer(0): {e}"))?;
        let mut rtv = None;
        self.device
            .CreateRenderTargetView(&bb, None, Some(&mut rtv))
            .map_err(|e| format!("CreateRenderTargetView: {e}"))?;
        self.backbuffer_rtv = rtv;

        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        self.device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| format!("CreateTexture2D(cached BGRA): {e}"))?;
        self.cached_bgra = tex;
        Ok(())
    }

    unsafe fn ensure_video_processor(&mut self, src_w: u32, src_h: u32) -> Result<(), String> {
        if self.video_proc.is_some()
            && self.cached_out_view.is_some()
            && self.vp_src_w == src_w
            && self.vp_src_h == src_h
        {
            return Ok(());
        }
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            InputWidth: src_w,
            InputHeight: src_h,
            OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            OutputWidth: self.out_w,
            OutputHeight: self.out_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let ve = self
            .video_dev
            .CreateVideoProcessorEnumerator(&content_desc)
            .map_err(|e| format!("CreateVideoProcessorEnumerator: {e}"))?;
        let vp = self
            .video_dev
            .CreateVideoProcessor(&ve, 0)
            .map_err(|e| format!("CreateVideoProcessor: {e}"))?;
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 },
            },
        };
        self.video_ctx.VideoProcessorSetOutputBackgroundColor(&vp, false, &black);

        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut out_view = None;
        self.video_dev
            .CreateVideoProcessorOutputView(
                self.cached_bgra.as_ref().unwrap(),
                &ve,
                &out_view_desc,
                Some(&mut out_view),
            )
            .map_err(|e| format!("CreateVideoProcessorOutputView: {e}"))?;

        self.video_enum = Some(ve);
        self.video_proc = Some(vp);
        self.cached_out_view = out_view;
        self.vp_src_w = src_w;
        self.vp_src_h = src_h;
        Ok(())
    }

    pub fn update_cursor_shape(&mut self, width: u32, height: u32, hot_x: i32, hot_y: i32, rgba: &[u8]) {
        if width == 0 || height == 0 || rgba.len() != (width * height * 4) as usize {
            return;
        }
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: rgba.as_ptr() as *const _,
                SysMemPitch: width * 4,
                SysMemSlicePitch: 0,
            };
            let mut tex_opt = None;
            if self.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex_opt)).is_ok() {
                if let Some(tex) = tex_opt {
                    let mut srv = None;
                    if self.device.CreateShaderResourceView(&tex, None, Some(&mut srv)).is_ok() {
                        self.cursor_srv = srv;
                        self.cursor.width = width;
                        self.cursor.height = height;
                        self.cursor.hot_x = hot_x;
                        self.cursor.hot_y = hot_y;
                    }
                }
            }
        }
    }

    pub fn render_video_frame(&mut self, frame: &DecodedFrame, logical_w: u32, logical_h: u32) -> Result<(), String> {
        unsafe {
            let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
            frame.texture.GetDesc(&mut tex_desc);
            let src_w = logical_w.min(tex_desc.Width).max(2);
            let src_h = logical_h.min(tex_desc.Height).max(2);
            self.stream_w = src_w;
            self.stream_h = src_h;

            self.ensure_video_processor(tex_desc.Width, tex_desc.Height)?;

            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: frame.subresource_index,
                    },
                },
            };
            let mut in_view_opt = None;
            self.video_dev
                .CreateVideoProcessorInputView(
                    &frame.texture,
                    self.video_enum.as_ref().unwrap(),
                    &in_desc,
                    Some(&mut in_view_opt),
                )
                .map_err(|e| format!("CreateVideoProcessorInputView: {e}"))?;
            let in_view = in_view_opt.unwrap();

            let vp = self.video_proc.as_ref().unwrap();
            let src_rect = RECT { left: 0, top: 0, right: src_w as i32, bottom: src_h as i32 };
            let dst_rect = self.compute_fit_rect(src_w, src_h);
            self.video_ctx.VideoProcessorSetStreamSourceRect(vp, 0, true, Some(&src_rect));
            self.video_ctx.VideoProcessorSetStreamDestRect(vp, 0, true, Some(&dst_rect));
            self.video_ctx.VideoProcessorSetOutputTargetRect(vp, true, Some(&RECT {
                left: 0,
                top: 0,
                right: self.out_w as i32,
                bottom: self.out_h as i32,
            }));

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
                ..Default::default()
            }];
            let blt = self.video_ctx.VideoProcessorBlt(
                vp,
                self.cached_out_view.as_ref().unwrap(),
                0,
                &streams,
            );
            let _ = std::mem::ManuallyDrop::take(&mut streams[0].pInputSurface);
            blt.map_err(|e| format!("VideoProcessorBlt: {e}"))?;

            self.has_video_frame = true;
            self.present_cached()
        }
    }

    pub fn present_cached(&self) -> Result<(), String> {
        if !self.has_video_frame {
            return Ok(());
        }
        unsafe {
            let wait_ms = if self.allow_tearing { 1 } else { 8 };
            let _ = WaitForSingleObject(self.waitable_handle, wait_ms);

            let bb: ID3D11Texture2D = self
                .swapchain
                .GetBuffer(0)
                .map_err(|e| format!("GetBuffer(0): {e}"))?;
            if let Some(cached) = self.cached_bgra.as_ref() {
                self.context.CopyResource(&bb, cached);
            }

            // Composite hardware PC cursor directly on top of the backbuffer
            if self.cursor.visible && self.cursor.width > 0 && self.cursor.height > 0 {
                if let (Some(rtv), Some(srv)) = (self.backbuffer_rtv.as_ref(), self.cursor_srv.as_ref()) {
                    let dst = self.compute_fit_rect(self.stream_w, self.stream_h);
                    let scale_x = (dst.right - dst.left) as f32 / self.stream_w.max(1) as f32;
                    let scale_y = (dst.bottom - dst.top) as f32 / self.stream_h.max(1) as f32;
                    let cx = dst.left as f32 + (self.cursor.x - self.cursor.hot_x) as f32 * scale_x;
                    let cy = dst.top as f32 + (self.cursor.y - self.cursor.hot_y) as f32 * scale_y;
                    let cw = (self.cursor.width as f32 * scale_x).max(1.0);
                    let ch = (self.cursor.height as f32 * scale_y).max(1.0);

                    let vp = D3D11_VIEWPORT {
                        TopLeftX: cx,
                        TopLeftY: cy,
                        Width: cw,
                        Height: ch,
                        MinDepth: 0.0,
                        MaxDepth: 1.0,
                    };
                    self.context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                    self.context.OMSetBlendState(&self.cursor_blend, None, 0xFFFF_FFFF);
                    self.context.RSSetViewports(Some(&[vp]));
                    self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                    self.context.IASetInputLayout(None);
                    self.context.VSSetShader(&self.cursor_vs, None);
                    self.context.PSSetShader(&self.cursor_ps, None);
                    self.context.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                    self.context.PSSetSamplers(0, Some(&[Some(self.cursor_sampler.clone())]));
                    self.context.Draw(4, 0);
                    // Unbind RTV/SRV so DXGI Flip swapchain stays clean
                    self.context.OMSetRenderTargets(None, None);
                    self.context.PSSetShaderResources(0, Some(&[None]));
                }
            }

            let present_flags = if self.allow_tearing {
                DXGI_PRESENT_ALLOW_TEARING
            } else {
                DXGI_PRESENT(0)
            };
            let hr = self.swapchain.Present(0, present_flags);
            if hr.is_err() {
                // Retry without tearing flag if windowed/DWM briefly rejected tearing
                let hr2 = self.swapchain.Present(0, DXGI_PRESENT(0));
                if hr2.is_err() {
                    return Err(format!("Present failed: {:?}", hr2));
                }
            }
            Ok(())
        }
    }

    fn compute_fit_rect(&self, src_w: u32, src_h: u32) -> RECT {
        let ow = self.out_w as f32;
        let oh = self.out_h as f32;
        let sw = src_w.max(1) as f32;
        let sh = src_h.max(1) as f32;
        let scale = (ow / sw).min(oh / sh);
        let dw = (sw * scale).round() as i32;
        let dh = (sh * scale).round() as i32;
        let left = (self.out_w as i32 - dw) / 2;
        let top = (self.out_h as i32 - dh) / 2;
        RECT {
            left,
            top,
            right: left + dw,
            bottom: top + dh,
        }
    }
}

unsafe fn compile_hlsl(entry: &str, target: &str) -> Result<ID3DBlob, String> {
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let res = D3DCompile(
        CURSOR_HLSL.as_ptr() as *const _,
        CURSOR_HLSL.len(),
        None,
        None,
        None,
        PCSTR(entry.as_ptr()),
        PCSTR(target.as_ptr()),
        0,
        0,
        &mut blob,
        Some(&mut err),
    );
    if res.is_err() {
        let msg = err
            .map(|b| {
                let s = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
                String::from_utf8_lossy(s).into_owned()
            })
            .unwrap_or_else(|| "D3DCompile failed".into());
        return Err(msg);
    }
    blob.ok_or_else(|| "D3DCompile returned None".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_hlsl_shaders_compile() {
        unsafe {
            let vs = compile_hlsl("vs_main\0", "vs_5_0\0").expect("compile cursor VS");
            let ps = compile_hlsl("ps_main\0", "ps_5_0\0").expect("compile cursor PS");
            assert!(vs.GetBufferSize() > 0 && ps.GetBufferSize() > 0);
        }
    }
}
