use std::ptr;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample, IMFTransform,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_VERSION, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSTARTUP_NOSOCKET, MFStartup, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{GUID, Interface, VARIANT};

/// Microsoft H.264 Video Decoder MFT CLSID (`CLSID_CMSH264DecoderMFT`).
const CLSID_MS_H264_DECODER: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);
const CODECAPI_AV_LOW_LATENCY_MODE: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

pub struct DecodedFrame {
    pub texture: ID3D11Texture2D,
    pub subresource_index: u32,
}

pub struct H264Decoder {
    mft: IMFTransform,
    _dxgi_mgr: Option<IMFDXGIDeviceManager>,
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    sw_nv12_tex: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    mft_provides_samples: bool,
    output_buf_size: u32,
    pub is_hardware: bool,
}

impl H264Decoder {
    pub fn new(
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self, String> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .map_err(|e| format!("MFStartup: {e}"))?;

            let mft: IMFTransform =
                CoCreateInstance(&CLSID_MS_H264_DECODER, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("CoCreateInstance(H264 Decoder MFT): {e}"))?;

            // Enable low-latency 0-reorder decode
            if let Ok(attrs) = mft.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            if let Ok(api) = mft.cast::<ICodecAPI>() {
                let _ = api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &VARIANT::from(true));
            }

            // Attach D3D11 DXGI Device Manager for DXVA/D3D11VA hardware decode
            let mut dxgi_mgr = None;
            let mut is_hardware = false;
            let mut token = 0u32;
            let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
            if MFCreateDXGIDeviceManager(&mut token, &mut mgr_opt).is_ok() {
                if let Some(mgr) = mgr_opt {
                    if mgr.ResetDevice(d3d_device, token).is_ok()
                        && mft
                            .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)
                            .is_ok()
                    {
                        is_hardware = true;
                        dxgi_mgr = Some(mgr);
                    }
                }
            }

            let in_type: IMFMediaType =
                MFCreateMediaType().map_err(|e| format!("MFCreateMediaType: {e}"))?;
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height)).map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(30), 1)).map_err(|e| e.to_string())?;
            in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1)).map_err(|e| e.to_string())?;
            mft.SetInputType(0, &in_type, 0)
                .map_err(|e| format!("Decoder SetInputType: {e}"))?;

            Self::select_nv12_output(&mft)?;

            let out_info = mft.GetOutputStreamInfo(0).unwrap_or_default();
            let mft_provides_samples =
                (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let output_buf_size = out_info.cbSize.max(width * height * 3 / 2);

            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

            Ok(Self {
                mft,
                _dxgi_mgr: dxgi_mgr,
                d3d_device: d3d_device.clone(),
                d3d_context: d3d_context.clone(),
                sw_nv12_tex: None,
                width,
                height,
                mft_provides_samples,
                output_buf_size,
                is_hardware,
            })
        }
    }

    unsafe fn select_nv12_output(mft: &IMFTransform) -> Result<(u32, u32), String> {
        for idx in 0..32u32 {
            let Ok(mt) = mft.GetOutputAvailableType(0, idx) else {
                break;
            };
            if let Ok(sub) = mt.GetGUID(&MF_MT_SUBTYPE) {
                if sub == MFVideoFormat_NV12 {
                    mft.SetOutputType(0, &mt, 0)
                        .map_err(|e| format!("Decoder SetOutputType(NV12): {e}"))?;
                    let size = mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    let w = (size >> 32) as u32;
                    let h = (size & 0xFFFF_FFFF) as u32;
                    return Ok((w, h));
                }
            }
        }
        Err("H.264 decoder did not expose NV12 output".into())
    }

    pub fn decode(&mut self, annexb: &[u8], pts_us: u64) -> Result<Option<DecodedFrame>, String> {
        if annexb.is_empty() {
            return Ok(None);
        }
        unsafe {
            let sample = MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
            let buf = MFCreateMemoryBuffer(annexb.len() as u32)
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;
            let mut ptr_dst: *mut u8 = ptr::null_mut();
            buf.Lock(&mut ptr_dst, None, None)
                .map_err(|e| format!("Lock in buf: {e}"))?;
            ptr::copy_nonoverlapping(annexb.as_ptr(), ptr_dst, annexb.len());
            let _ = buf.Unlock();
            let _ = buf.SetCurrentLength(annexb.len() as u32);
            sample.AddBuffer(&buf).map_err(|e| format!("AddBuffer: {e}"))?;
            let _ = sample.SetSampleTime((pts_us * 10) as i64);

            // Feed compressed Annex-B frame (if decoder queue is full, drain once then retry)
            if self.mft.ProcessInput(0, &sample, 0).is_err() {
                let _ = self.drain_latest()?;
                self.mft
                    .ProcessInput(0, &sample, 0)
                    .map_err(|e| format!("Decoder ProcessInput: {e}"))?;
            }

            self.drain_latest()
        }
    }

    unsafe fn drain_latest(&mut self) -> Result<Option<DecodedFrame>, String> {
        let mut latest: Option<DecodedFrame> = None;

        for _ in 0..8 {
            let mut out_sample: Option<IMFSample> = None;
            if !self.mft_provides_samples {
                let s = MFCreateSample().map_err(|e| format!("MFCreateSample(out): {e}"))?;
                let b = MFCreateMemoryBuffer(self.output_buf_size)
                    .map_err(|e| format!("MFCreateMemoryBuffer(out): {e}"))?;
                s.AddBuffer(&b).map_err(|e| format!("AddBuffer(out): {e}"))?;
                out_sample = Some(s);
            }

            let mut out_bufs = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(out_sample),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;

            let hr = self.mft.ProcessOutput(0, &mut out_bufs, &mut status);
            let taken_sample = std::mem::ManuallyDrop::take(&mut out_bufs[0].pSample);
            let _taken_events = std::mem::ManuallyDrop::take(&mut out_bufs[0].pEvents);

            match hr {
                Ok(()) => {
                    if let Some(sample) = taken_sample {
                        if let Some(frame) = self.extract_frame(&sample)? {
                            latest = Some(frame);
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let (w, h) = Self::select_nv12_output(&self.mft)?;
                    if w > 0 && h > 0 {
                        self.width = w;
                        self.height = h;
                    }
                    let info = self.mft.GetOutputStreamInfo(0).unwrap_or_default();
                    self.mft_provides_samples =
                        (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                    self.output_buf_size = info.cbSize.max(self.width * self.height * 3 / 2);
                    self.sw_nv12_tex = None;
                }
                Err(e) => return Err(format!("Decoder ProcessOutput: {e}")),
            }
        }
        Ok(latest)
    }

    unsafe fn extract_frame(&mut self, sample: &IMFSample) -> Result<Option<DecodedFrame>, String> {
        let buf = sample
            .GetBufferByIndex(0)
            .map_err(|e| format!("GetBufferByIndex: {e}"))?;

        // Fast zero-copy D3D11VA/DXVA GPU path
        if let Ok(dxgi_buf) = buf.cast::<IMFDXGIBuffer>() {
            let mut tex_ptr: *mut std::ffi::c_void = ptr::null_mut();
            if dxgi_buf
                .GetResource(&ID3D11Texture2D::IID, &mut tex_ptr)
                .is_ok()
                && !tex_ptr.is_null()
            {
                let texture = ID3D11Texture2D::from_raw(tex_ptr);
                let subresource_index = dxgi_buf.GetSubresourceIndex().unwrap_or(0);
                return Ok(Some(DecodedFrame {
                    texture,
                    subresource_index,
                }));
            }
        }

        // Software fallback path: upload CPU NV12 memory buffer to D3D11 NV12 texture
        self.is_hardware = false;
        let w = self.width & !1;
        let h = self.height & !1;
        if w == 0 || h == 0 {
            return Ok(None);
        }

        if self.sw_nv12_tex.is_none() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            self.d3d_device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| format!("CreateTexture2D(sw NV12): {e}"))?;
            self.sw_nv12_tex = tex;
        }

        let mut src_ptr: *mut u8 = ptr::null_mut();
        let mut cur_len = 0u32;
        buf.Lock(&mut src_ptr, None, Some(&mut cur_len))
            .map_err(|e| format!("Lock sw out buf: {e}"))?;
        let needed = w * h * 3 / 2;
        if cur_len >= needed {
            let tex = self.sw_nv12_tex.as_ref().unwrap();
            self.d3d_context
                .UpdateSubresource(tex, 0, None, src_ptr as *const _, w, 0);
        }
        let _ = buf.Unlock();

        Ok(self.sw_nv12_tex.as_ref().map(|t| DecodedFrame {
            texture: t.clone(),
            subresource_index: 0,
        }))
    }
}

impl Drop for H264Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
        D3D11CreateDevice, ID3D11Multithread,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    #[test]
    fn real_gpu_h264_decoder_init_smoke_test() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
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
            .expect("D3D11 device");
            let dev = dev_opt.unwrap();
            let ctx = ctx_opt.unwrap();
            let _ = dev.cast::<ID3D11Multithread>().unwrap().SetMultithreadProtected(true);

            let dec = H264Decoder::new(&dev, &ctx, 1920, 1080, 60).expect("H264Decoder::new");
            println!("Decoder hardware D3D11VA enabled: {}", dec.is_hardware);
            assert!(dec.is_hardware, "expected hardware DXVA/D3D11VA decode on RTX 3060");
        }
    }
}
