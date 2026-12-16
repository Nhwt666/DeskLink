use desklink_common::cursor::convert_dxgi_pointer_to_rgba;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, OpenInputDesktop, SetThreadDesktop,
};
use windows::core::Interface;

/// Attaches a windowless worker thread to the active interactive input desktop so
/// DXGI Desktop Duplication & `GetCursorPos` keep working after UAC prompts, lock screens,
/// or non-default desktop launches.
pub fn attach_thread_to_input_desktop() {
    unsafe {
        if let Ok(hdesk) =
            OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x01FF))
        {
            let _ = SetThreadDesktop(hdesk);
            let _ = CloseDesktop(hdesk);
        }
    }
}

#[derive(Clone, Debug)]
pub struct CursorShapeUpdate {
    pub width: u32,
    pub height: u32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub rgba: Vec<u8>,
}

pub enum CaptureStep {
    Idle,
    CursorOnly {
        shape: Option<CursorShapeUpdate>,
    },
    Frame {
        nv12: ID3D11Texture2D,
        shape: Option<CursorShapeUpdate>,
    },
}

#[derive(Debug)]
pub enum CaptureError {
    AccessLost,
    Fatal(String),
}

pub struct DesktopCapturer {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub width: u32,
    pub height: u32,
    dupl: IDXGIOutputDuplication,
    video_ctx: ID3D11VideoContext,
    _video_enum: ID3D11VideoProcessorEnumerator,
    video_proc: ID3D11VideoProcessor,
    bgra_copy: ID3D11Texture2D,
    bgra_in_view: ID3D11VideoProcessorInputView,
    nv12_ring: [ID3D11Texture2D; 3],
    nv12_out_views: [ID3D11VideoProcessorOutputView; 3],
    ring_idx: usize,
    shape_buf: Vec<u8>,
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

impl DesktopCapturer {
    pub fn new(target_device_name: &str) -> Result<Self, String> {
        attach_thread_to_input_desktop();
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;

            let mut found: Option<(IDXGIAdapter1, IDXGIOutput1, u32, u32)> = None;
            let mut ai = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut oi = 0u32;
                while let Ok(output) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    if let Ok(desc) = output.GetDesc() {
                        let name = wide_to_string(&desc.DeviceName);
                        if name.eq_ignore_ascii_case(target_device_name) {
                            let w = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left)
                                .max(0) as u32;
                            let h = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top)
                                .max(0) as u32;
                            let out1: IDXGIOutput1 =
                                output.cast().map_err(|e| format!("cast IDXGIOutput1: {e}"))?;
                            found = Some((adapter, out1, w, h));
                            break;
                        }
                    }
                }
                if found.is_some() {
                    break;
                }
            }

            let (adapter, output1, raw_w, raw_h) = found.ok_or_else(|| {
                format!("DXGI output not found for {target_device_name}")
            })?;

            // NV12 requires even dimensions
            let width = raw_w & !1;
            let height = raw_h & !1;
            if width < 64 || height < 64 {
                return Err(format!("Invalid display dimensions: {raw_w}x{raw_h}"));
            }

            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut device_opt: Option<ID3D11Device> = None;
            let mut context_opt: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device_opt),
                None,
                Some(&mut context_opt),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;

            let device = device_opt.ok_or("D3D11CreateDevice returned None")?;
            let context = context_opt.ok_or("D3D11CreateDevice context None")?;

            // Required for Media Foundation + D3D11 concurrent VRAM access
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dupl = output1
                .DuplicateOutput(&device)
                .map_err(|e| format!("DuplicateOutput({target_device_name}): {e}"))?;

            let video_dev: ID3D11VideoDevice =
                device.cast().map_err(|e| format!("ID3D11VideoDevice: {e}"))?;
            let video_ctx: ID3D11VideoContext =
                context.cast().map_err(|e| format!("ID3D11VideoContext: {e}"))?;

            let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                InputWidth: width,
                InputHeight: height,
                OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                OutputWidth: width,
                OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let video_enum = video_dev
                .CreateVideoProcessorEnumerator(&content_desc)
                .map_err(|e| format!("CreateVideoProcessorEnumerator: {e}"))?;
            let video_proc = video_dev
                .CreateVideoProcessor(&video_enum, 0)
                .map_err(|e| format!("CreateVideoProcessor: {e}"))?;
            // Keep crisp desktop text & accurate BT.709 colorimetry: disable GPU driver auto-sharpen/denoise
            video_ctx.VideoProcessorSetStreamAutoProcessingMode(&video_proc, 0, false);
            if let Ok(vc1) = video_ctx.cast::<ID3D11VideoContext1>() {
                vc1.VideoProcessorSetStreamColorSpace1(
                    &video_proc,
                    0,
                    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
                );
                vc1.VideoProcessorSetOutputColorSpace1(
                    &video_proc,
                    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                );
            }

            let bgra_desc = D3D11_TEXTURE2D_DESC {
                Width: raw_w,
                Height: raw_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut bgra_copy_opt = None;
            device
                .CreateTexture2D(&bgra_desc, None, Some(&mut bgra_copy_opt))
                .map_err(|e| format!("CreateTexture2D(BGRA): {e}"))?;
            let bgra_copy = bgra_copy_opt.unwrap();

            let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut bgra_in_view_opt = None;
            video_dev
                .CreateVideoProcessorInputView(
                    &bgra_copy,
                    &video_enum,
                    &in_view_desc,
                    Some(&mut bgra_in_view_opt),
                )
                .map_err(|e| format!("CreateVideoProcessorInputView: {e}"))?;
            let bgra_in_view = bgra_in_view_opt.unwrap();

            let nv12_desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };

            let make_nv12 = || -> Result<(ID3D11Texture2D, ID3D11VideoProcessorOutputView), String> {
                let mut tex_opt = None;
                device
                    .CreateTexture2D(&nv12_desc, None, Some(&mut tex_opt))
                    .map_err(|e| format!("CreateTexture2D(NV12): {e}"))?;
                let tex = tex_opt.unwrap();
                let mut view_opt = None;
                video_dev
                    .CreateVideoProcessorOutputView(
                        &tex,
                        &video_enum,
                        &out_view_desc,
                        Some(&mut view_opt),
                    )
                    .map_err(|e| format!("CreateVideoProcessorOutputView: {e}"))?;
                Ok((tex, view_opt.unwrap()))
            };

            let (n0, v0) = make_nv12()?;
            let (n1, v1) = make_nv12()?;
            let (n2, v2) = make_nv12()?;

            Ok(Self {
                device,
                context,
                width,
                height,
                dupl,
                video_ctx,
                _video_enum: video_enum,
                video_proc,
                bgra_copy,
                bgra_in_view,
                nv12_ring: [n0, n1, n2],
                nv12_out_views: [v0, v1, v2],
                ring_idx: 0,
                shape_buf: Vec::new(),
            })
        }
    }

    pub fn nv12_ring_clones(&self) -> [ID3D11Texture2D; 3] {
        [
            self.nv12_ring[0].clone(),
            self.nv12_ring[1].clone(),
            self.nv12_ring[2].clone(),
        ]
    }

    pub fn acquire_step(&mut self, timeout_ms: u32) -> Result<CaptureStep, CaptureError> {
        let slot = self.ring_idx;
        self.ring_idx = (self.ring_idx + 1) % 3;
        self.acquire_step_into(timeout_ms, slot)
    }

    pub fn acquire_step_into(
        &mut self,
        timeout_ms: u32,
        slot: usize,
    ) -> Result<CaptureStep, CaptureError> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource_opt: Option<IDXGIResource> = None;

            if let Err(e) = self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut resource_opt) {
                let code = e.code();
                if code == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(CaptureStep::Idle);
                }
                if code == DXGI_ERROR_ACCESS_LOST {
                    return Err(CaptureError::AccessLost);
                }
                return Err(CaptureError::Fatal(format!("AcquireNextFrame: {e}")));
            }

            let mut cursor_shape = None;

            if info.PointerShapeBufferSize > 0 {
                let needed = info.PointerShapeBufferSize as usize;
                if self.shape_buf.len() < needed {
                    self.shape_buf.resize(needed, 0);
                }
                let mut req_size = 0u32;
                let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                if self
                    .dupl
                    .GetFramePointerShape(
                        needed as u32,
                        self.shape_buf.as_mut_ptr() as *mut std::ffi::c_void,
                        &mut req_size,
                        &mut shape_info,
                    )
                    .is_ok()
                {
                    if let Some((w, h, rgba)) = convert_dxgi_pointer_to_rgba(
                        shape_info.Type,
                        shape_info.Width,
                        shape_info.Height,
                        shape_info.Pitch,
                        &self.shape_buf[..req_size as usize],
                    ) {
                        cursor_shape = Some(CursorShapeUpdate {
                            width: w,
                            height: h,
                            hot_x: shape_info.HotSpot.x,
                            hot_y: shape_info.HotSpot.y,
                            rgba,
                        });
                    }
                }
            }

            let has_pixels = info.AccumulatedFrames > 0 || info.TotalMetadataBufferSize > 0;
            if has_pixels {
                if let Some(res) = resource_opt {
                    if let Ok(desktop_tex) = res.cast::<ID3D11Texture2D>() {
                        // Fast VRAM-to-VRAM copy so we can release DXGI frame immediately
                        self.context.CopyResource(&self.bgra_copy, &desktop_tex);
                    }
                }
                let _ = self.dupl.ReleaseFrame();

                let slot = slot % 3;
                let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(Some(self.bgra_in_view.clone())),
                    ..Default::default()
                }];
                let blt_res = self.video_ctx.VideoProcessorBlt(
                    &self.video_proc,
                    &self.nv12_out_views[slot],
                    0,
                    &streams,
                );
                let _ = std::mem::ManuallyDrop::take(&mut streams[0].pInputSurface);
                if let Err(e) = blt_res {
                    return Err(CaptureError::Fatal(format!("VideoProcessorBlt: {e}")));
                }
                self.context.Flush();

                return Ok(CaptureStep::Frame {
                    nv12: self.nv12_ring[slot].clone(),
                    shape: cursor_shape,
                });
            }

            let _ = self.dupl.ReleaseFrame();
            if cursor_shape.is_some() {
                Ok(CaptureStep::CursorOnly { shape: cursor_shape })
            } else {
                Ok(CaptureStep::Idle)
            }
        }
    }
}
