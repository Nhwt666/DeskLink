use std::ptr;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVScenarioInfo, ICodecAPI, IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, METransformHaveOutput, METransformNeedInput,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_EVENT_FLAG_NO_WAIT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    MF_VERSION, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFNominalRange_16_235,
    MFSTARTUP_NOSOCKET, MFStartup, MFSampleExtension_CleanPoint, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709,
    MFVideoTransferMatrix_BT709, eAVScenarioInfo_DisplayRemoting,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, Interface, VARIANT};

// Official Windows SDK codecapi.h GUIDs
const CODECAPI_AV_LOW_LATENCY_MODE: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_AVENC_COMMON_LOW_LATENCY: GUID =
    GUID::from_u128(0x9d3ecd55_89e8_490a_970a_0c9548d5a56e);
const CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE: GUID =
    GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
const CODECAPI_AVENC_COMMON_MEAN_BITRATE: GUID =
    GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_AVENC_COMMON_MAX_BITRATE: GUID =
    GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465);
const CODECAPI_AVENC_COMMON_BUFFER_SIZE: GUID =
    GUID::from_u128(0x0db96574_b6a4_4c8b_8106_3773de0310cd);
const CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED: GUID =
    GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
const CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
const CODECAPI_AVENC_MPV_GOP_SIZE: GUID = GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
const CODECAPI_AVENC_VIDEO_FORCE_KEYFRAME: GUID =
    GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);

/// H.264 MPEG2 profile IDs for `MF_MT_MPEG2_PROFILE` (all encoded with 0 B-frames & 0-frame reorder).
pub const H264_PROFILE_BASE: u32 = 66;
pub const H264_PROFILE_MAIN: u32 = 77;
pub const H264_PROFILE_HIGH: u32 = 100;
/// eAVEncCommonRateControlMode_CBR = 0 (NVENC emits tiny static frames with zero filler bloat
/// and obeys dynamic set_bitrate both down and up, unlike PeakConstrainedVBR which ignores mid-stream updates).
const RATE_CONTROL_CBR: u32 = 0;

fn compute_vbv_bytes(bitrate_bps: u32) -> u32 {
    // 125ms VBV window (bytes), capped at 220 KB so a single IDR never overflows Wi-Fi/pacer queues
    ((bitrate_bps as u64 * 125) / 8_000).clamp(120_000, 220_000) as u32
}

pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

pub struct H264Encoder {
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    _dxgi_mgr: Option<IMFDXGIDeviceManager>,
    _d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    staging_nv12: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    is_hardware: bool,
    is_async: bool,
    mft_provides_output_samples: bool,
    output_buf_size: u32,
    sps_pps: Vec<u8>,
    pending_need_input: u32,
    pub backend_name: String,
}

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn has_sps_nal(annexb: &[u8]) -> bool {
    extract_sps_profile_level_id(annexb).is_some()
}

/// Splits an Annex-B H.264 bitstream into individual NAL payloads (without start codes).
pub fn split_annexb_nals(annexb: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= annexb.len() {
        if annexb[i] == 0 && annexb[i + 1] == 0 {
            if annexb[i + 2] == 1 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            } else if i + 4 <= annexb.len() && annexb[i + 2] == 0 && annexb[i + 3] == 1 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut out = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let (_, payload_start) = starts[idx];
        let payload_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            annexb.len()
        };
        if payload_start < payload_end {
            out.push(&annexb[payload_start..payload_end]);
        }
    }
    out
}

/// Extracts `(profile_idc, profile_iop, level_idc)` from the first SPS NAL (type 7) in an Annex-B stream.
pub fn extract_sps_profile_level_id(annexb: &[u8]) -> Option<[u8; 3]> {
    for nal in split_annexb_nals(annexb) {
        if nal.len() >= 4 && (nal[0] & 0x1F) == 7 {
            return Some([nal[1], nal[2], nal[3]]);
        }
    }
    None
}

/// Extracts all SPS (type 7) and PPS (type 8) NALs in Annex-B form for caching across keyframes.
pub fn extract_sps_pps_annexb(annexb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in split_annexb_nals(annexb) {
        let ty = nal[0] & 0x1F;
        if ty == 7 || ty == 8 {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(nal);
        }
    }
    out
}

impl H264Encoder {
    pub fn new(
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        Self::new_with_profile(
            d3d_device,
            d3d_context,
            width,
            height,
            fps,
            bitrate_bps,
            H264_PROFILE_HIGH,
        )
    }

    pub fn new_with_profile(
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        profile: u32,
    ) -> Result<Self, String> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .map_err(|e| format!("MFStartup: {e}"))?;

            // Try hardware zero-copy MFT (NVENC / QSV / AMF) first, then software fallback
            if let Ok(enc) = Self::try_create(
                d3d_device,
                d3d_context,
                width,
                height,
                fps,
                bitrate_bps,
                profile,
                true,
            ) {
                return Ok(enc);
            }
            Self::try_create(
                d3d_device,
                d3d_context,
                width,
                height,
                fps,
                bitrate_bps,
                profile,
                false,
            )
        }
    }

    unsafe fn apply_codec_api(api: &ICodecAPI, bitrate_bps: u32, fps: u32) {
        let v_true = VARIANT::from(true);
        let max_br = (bitrate_bps as u64 * 125 / 100).min(u32::MAX as u64) as u32;
        let vbv_buf = compute_vbv_bytes(bitrate_bps);
        let _ = api.SetValue(&CODECAPI_AV_LOW_LATENCY_MODE, &v_true);
        let _ = api.SetValue(&CODECAPI_AVENC_COMMON_LOW_LATENCY, &v_true);
        let _ = api.SetValue(
            &CODECAPI_AVENC_COMMON_RATE_CONTROL_MODE,
            &VARIANT::from(RATE_CONTROL_CBR),
        );
        let _ = api.SetValue(&CODECAPI_AVENC_COMMON_MEAN_BITRATE, &VARIANT::from(bitrate_bps));
        let _ = api.SetValue(&CODECAPI_AVENC_COMMON_MAX_BITRATE, &VARIANT::from(max_br));
        let _ = api.SetValue(&CODECAPI_AVENC_COMMON_BUFFER_SIZE, &VARIANT::from(vbv_buf));
        let _ = api.SetValue(&CODECAPI_AVENC_COMMON_QUALITY_VS_SPEED, &VARIANT::from(85u32));
        let _ = api.SetValue(
            &CODECAPI_AVScenarioInfo,
            &VARIANT::from(eAVScenarioInfo_DisplayRemoting.0 as u32),
        );
        let _ = api.SetValue(&CODECAPI_AVENC_MPV_DEFAULT_B_PICTURE_COUNT, &VARIANT::from(0u32));
        // 4s GOP avoids 1s IDR spikes while keeping Wi-Fi loss self-recovery snappy
        let _ = api.SetValue(&CODECAPI_AVENC_MPV_GOP_SIZE, &VARIANT::from(fps.max(30) * 4));
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn try_create(
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        profile: u32,
        hardware: bool,
    ) -> Result<Self, String> {
        let in_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let flags = if hardware {
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
        } else {
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
        };

        let mut activates_ptr: *mut Option<IMFActivate> = ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&in_info),
            Some(&out_info),
            &mut activates_ptr,
            &mut count,
        )
        .map_err(|e| format!("MFTEnumEx(hw={hardware}): {e}"))?;

        if count == 0 || activates_ptr.is_null() {
            return Err(format!("No H.264 MFT found (hw={hardware})"));
        }

        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        let mut chosen: Option<IMFTransform> = None;
        for act_opt in slice.iter_mut() {
            if chosen.is_none() {
                if let Some(act) = act_opt.as_ref() {
                    if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                        chosen = Some(mft);
                    }
                }
            }
            *act_opt = None;
        }
        CoTaskMemFree(Some(activates_ptr as *const _));

        let mft = chosen.ok_or_else(|| format!("Failed to activate H.264 MFT (hw={hardware})"))?;

        // Check async capability & unlock
        let mut is_async = false;
        if let Ok(attrs) = mft.GetAttributes() {
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                is_async = true;
            }
        }

        // Bind D3D11 DXGI Device Manager for zero-copy VRAM encoding
        let mut dxgi_mgr = None;
        let mut use_d3d_surfaces = false;
        if hardware {
            let mut token = 0u32;
            let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
            if MFCreateDXGIDeviceManager(&mut token, &mut mgr_opt).is_ok() {
                if let Some(mgr) = mgr_opt {
                    if mgr.ResetDevice(d3d_device, token).is_ok() {
                        let raw_ptr = mgr.as_raw() as usize;
                        if mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, raw_ptr).is_ok() {
                            use_d3d_surfaces = true;
                            dxgi_mgr = Some(mgr);
                        }
                    }
                }
            }
        }

        // Configure ICodecAPI BEFORE SetOutputType: NVIDIA NVENC MFT silently ignores SetValue
        // calls made only after SetInputType (leaving LowLatency=false, GOP=60, VBV=2.75MB).
        let codec_api = mft.cast::<ICodecAPI>().ok();
        if let Some(api) = codec_api.as_ref() {
            Self::apply_codec_api(api, bitrate_bps, fps);
        }

        // Output type MUST be set BEFORE input type on MF video encoders
        let out_type: IMFMediaType =
            MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(out): {e}"))?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| e.to_string())?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps).map_err(|e| e.to_string())?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| e.to_string())?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height)).map_err(|e| e.to_string())?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(30), 1)).map_err(|e| e.to_string())?;
        out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1)).map_err(|e| e.to_string())?;
        let _ = out_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = out_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = out_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        let _ = out_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        let req_profile = match profile {
            H264_PROFILE_HIGH | H264_PROFILE_MAIN | H264_PROFILE_BASE => profile,
            _ => H264_PROFILE_BASE,
        };
        let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, req_profile);
        if mft.SetOutputType(0, &out_type, 0).is_err() {
            let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_BASE);
            mft.SetOutputType(0, &out_type, 0)
                .map_err(|e| format!("SetOutputType(H264, hw={hardware}): {e}"))?;
        }

        let in_type: IMFMediaType =
            MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(in): {e}"))?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| e.to_string())?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| e.to_string())?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height)).map_err(|e| e.to_string())?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(30), 1)).map_err(|e| e.to_string())?;
        in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1)).map_err(|e| e.to_string())?;
        let _ = in_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = in_type.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        let _ = in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        mft.SetInputType(0, &in_type, 0)
            .map_err(|e| format!("SetInputType(NV12, hw={hardware}): {e}"))?;

        // Re-apply after SetInputType for MFTs (Intel QSV / AMD AMF / MS SW) that reset defaults on type change
        if let Some(api) = codec_api.as_ref() {
            Self::apply_codec_api(api, bitrate_bps, fps);
        }

        // Read optional SPS/PPS sequence header
        let mut sps_pps = Vec::new();
        if let Ok(cur_out) = mft.GetOutputCurrentType(0) {
            if let Ok(len) = cur_out.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                if len > 0 && len < 4096 {
                    sps_pps.resize(len as usize, 0);
                    if cur_out.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut sps_pps, None).is_err() {
                        sps_pps.clear();
                    }
                }
            }
        }

        let out_stream_info = mft.GetOutputStreamInfo(0).unwrap_or_default();
        let mft_provides_output_samples =
            (out_stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
        let output_buf_size = out_stream_info.cbSize.max(width * height);

        let event_gen = if is_async {
            Some(mft.cast::<IMFMediaEventGenerator>().map_err(|e| format!("IMFMediaEventGenerator: {e}"))?)
        } else {
            None
        };

        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|e| format!("BEGIN_STREAMING: {e}"))?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|e| format!("START_OF_STREAM: {e}"))?;

        // Software fallback needs a CPU-readable staging texture
        let staging_nv12 = if !use_d3d_surfaces {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut tex = None;
            d3d_device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| format!("CreateTexture2D(staging NV12): {e}"))?;
            tex
        } else {
            None
        };

        let backend_name = if use_d3d_surfaces {
            "Hardware MFT (Zero-Copy D3D11/NVENC)".to_string()
        } else if hardware {
            "Hardware MFT (Staging)".to_string()
        } else {
            "Software MFT (CPU Fallback)".to_string()
        };

        Ok(Self {
            mft,
            event_gen,
            codec_api,
            _dxgi_mgr: dxgi_mgr,
            _d3d_device: d3d_device.clone(),
            d3d_context: d3d_context.clone(),
            staging_nv12,
            width,
            height,
            is_hardware: use_d3d_surfaces,
            is_async,
            mft_provides_output_samples,
            output_buf_size,
            sps_pps,
            pending_need_input: 0,
            backend_name,
        })
    }

    /// Dynamically updates target bitrate & VBV window without recreating the MFT.
    pub fn set_bitrate(&mut self, bitrate_bps: u32) {
        let bps = bitrate_bps.clamp(2_000_000, 35_000_000);
        let max_br = (bps as u64 * 125 / 100).min(u32::MAX as u64) as u32;
        let vbv_buf = compute_vbv_bytes(bps);
        if let Some(api) = self.codec_api.as_ref() {
            unsafe {
                let _ = api.SetValue(&CODECAPI_AVENC_COMMON_MEAN_BITRATE, &VARIANT::from(bps));
                let _ = api.SetValue(&CODECAPI_AVENC_COMMON_MAX_BITRATE, &VARIANT::from(max_br));
                let _ = api.SetValue(&CODECAPI_AVENC_COMMON_BUFFER_SIZE, &VARIANT::from(vbv_buf));
            }
        }
    }

    pub fn encode(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        pts_100ns: i64,
        duration_100ns: i64,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>, String> {
        unsafe {
            if force_keyframe {
                if let Some(api) = self.codec_api.as_ref() {
                    let _ = api.SetValue(&CODECAPI_AVENC_VIDEO_FORCE_KEYFRAME, &VARIANT::from(1u32));
                }
            }

            let sample = self.build_input_sample(nv12_tex, pts_100ns, duration_100ns)?;
            let mut frames = Vec::new();

            if self.is_async {
                // Wait until MFT signals METransformNeedInput (draining any pending output first)
                while self.pending_need_input == 0 {
                    let ev = self
                        .event_gen
                        .as_ref()
                        .unwrap()
                        .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))
                        .map_err(|e| format!("GetEvent(wait input): {e}"))?;
                    let ty = ev.GetType().map_err(|e| format!("GetType: {e}"))?;
                    if ty == METransformNeedInput.0 as u32 {
                        self.pending_need_input += 1;
                    } else if ty == METransformHaveOutput.0 as u32 {
                        if let Some(f) = self.pull_output()? {
                            frames.push(f);
                        }
                    }
                }
                self.pending_need_input -= 1;
                self.mft
                    .ProcessInput(0, &sample, 0)
                    .map_err(|e| format!("ProcessInput(async): {e}"))?;

                // Pump output events: wait for at least 1 output or next NeedInput to minimize latency
                let mut got_output = false;
                for _ in 0..8 {
                    let flags = if got_output {
                        MF_EVENT_FLAG_NO_WAIT
                    } else {
                        MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)
                    };
                    match self.event_gen.as_ref().unwrap().GetEvent(flags) {
                        Ok(ev) => {
                            let ty = ev.GetType().unwrap_or(0);
                            if ty == METransformHaveOutput.0 as u32 {
                                if let Some(f) = self.pull_output()? {
                                    frames.push(f);
                                    got_output = true;
                                }
                            } else if ty == METransformNeedInput.0 as u32 {
                                self.pending_need_input += 1;
                                // Encoder wants another frame before emitting (e.g. first 1 frame warmup)
                                if !got_output {
                                    break;
                                }
                            }
                        }
                        Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                        Err(e) => return Err(format!("GetEvent(drain): {e}")),
                    }
                }
            } else {
                self.mft
                    .ProcessInput(0, &sample, 0)
                    .map_err(|e| format!("ProcessInput(sync): {e}"))?;
                while let Some(f) = self.pull_output()? {
                    frames.push(f);
                }
            }

            Ok(frames)
        }
    }

    unsafe fn build_input_sample(
        &self,
        nv12_tex: &ID3D11Texture2D,
        pts_100ns: i64,
        duration_100ns: i64,
    ) -> Result<IMFSample, String> {
        let sample = MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
        let buf: IMFMediaBuffer = if self.is_hardware {
            MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)
                .map_err(|e| format!("MFCreateDXGISurfaceBuffer: {e}"))?
        } else {
            let staging = self.staging_nv12.as_ref().ok_or("missing staging NV12")?;
            self.d3d_context.CopyResource(staging, nv12_tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d_context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map staging NV12: {e}"))?;

            let w = self.width as usize;
            let h = self.height as usize;
            let total = w * h * 3 / 2;
            let mbuf = MFCreateMemoryBuffer(total as u32)
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;
            let mut dst_ptr: *mut u8 = ptr::null_mut();
            mbuf.Lock(&mut dst_ptr, None, None)
                .map_err(|e| format!("Lock input buffer: {e}"))?;

            let src_base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            // Copy Y plane (h rows of w bytes)
            for row in 0..h {
                ptr::copy_nonoverlapping(src_base.add(row * pitch), dst_ptr.add(row * w), w);
            }
            // Copy interleaved UV plane (h/2 rows of w bytes)
            let uv_dst = dst_ptr.add(w * h);
            let uv_src = src_base.add(h * pitch);
            for row in 0..(h / 2) {
                ptr::copy_nonoverlapping(uv_src.add(row * pitch), uv_dst.add(row * w), w);
            }

            let _ = mbuf.Unlock();
            let _ = mbuf.SetCurrentLength(total as u32);
            self.d3d_context.Unmap(staging, 0);
            mbuf
        };

        sample.AddBuffer(&buf).map_err(|e| format!("AddBuffer: {e}"))?;
        let _ = sample.SetSampleTime(pts_100ns);
        let _ = sample.SetSampleDuration(duration_100ns);
        Ok(sample)
    }

    unsafe fn pull_output(&mut self) -> Result<Option<EncodedFrame>, String> {
        let mut out_sample: Option<IMFSample> = None;
        if !self.mft_provides_output_samples {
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
        // Take ownership of COM objects back from ManuallyDrop so they always get released
        let sample_taken = std::mem::ManuallyDrop::take(&mut out_bufs[0].pSample);
        let _events_taken = std::mem::ManuallyDrop::take(&mut out_bufs[0].pEvents);

        match hr {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                if let Ok(new_type) = self.mft.GetOutputAvailableType(0, 0) {
                    let _ = self.mft.SetOutputType(0, &new_type, 0);
                }
                return Ok(None);
            }
            Err(e) => return Err(format!("ProcessOutput: {e}")),
        }

        let Some(sample) = sample_taken else {
            return Ok(None);
        };
        let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
        let buf = sample
            .ConvertToContiguousBuffer()
            .map_err(|e| format!("ConvertToContiguousBuffer: {e}"))?;

        let mut ptr_data: *mut u8 = ptr::null_mut();
        let mut cur_len = 0u32;
        buf.Lock(&mut ptr_data, None, Some(&mut cur_len))
            .map_err(|e| format!("Lock output buffer: {e}"))?;
        let slice = std::slice::from_raw_parts(ptr_data, cur_len as usize);

        let mut data = Vec::with_capacity(cur_len as usize + self.sps_pps.len());
        // Cache SPS+PPS from the first emitted keyframe if MF_MT_MPEG_SEQUENCE_HEADER was empty
        if self.sps_pps.is_empty() && has_sps_nal(slice) {
            self.sps_pps = extract_sps_pps_annexb(slice);
        }
        if keyframe && !self.sps_pps.is_empty() && !has_sps_nal(slice) {
            data.extend_from_slice(&self.sps_pps);
        }
        data.extend_from_slice(slice);
        let _ = buf.Unlock();

        if data.is_empty() {
            return Ok(None);
        }
        Ok(Some(EncodedFrame { data, keyframe }))
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_USAGE_DEFAULT,
        D3D11CreateDevice, ID3D11Multithread,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    #[test]
    fn real_gpu_h264_encode_smoke_test() {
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
            .expect("D3D11 hardware device");
            let dev = dev_opt.unwrap();
            let ctx = ctx_opt.unwrap();
            let _ = dev.cast::<ID3D11Multithread>().unwrap().SetMultithreadProtected(true);

            let nv12_desc = D3D11_TEXTURE2D_DESC {
                Width: 1920,
                Height: 1080,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex_opt = None;
            dev.CreateTexture2D(&nv12_desc, None, Some(&mut tex_opt))
                .expect("create NV12");
            let tex = tex_opt.unwrap();

            let mut enc = H264Encoder::new(&dev, &ctx, 1920, 1080, 60, 20_000_000)
                .expect("create H264Encoder");
            println!("Encoder backend: {}", enc.backend_name);
            // Regression guard: NVIDIA NVENC MFT silently ignores ICodecAPI if set only after SetInputType
            if enc.is_hardware {
                if let Some(api) = enc.codec_api.as_ref() {
                    if let Ok(v) = api.GetValue(&CODECAPI_AV_LOW_LATENCY_MODE) {
                        assert_eq!(bool::try_from(&v).ok(), Some(true), "LowLatency must be active: {v:?}");
                    }
                    if let Ok(v) = api.GetValue(&CODECAPI_AVENC_MPV_GOP_SIZE) {
                        assert_eq!(u32::try_from(&v).ok(), Some(240), "GOP must be 240 (4s), not default 60: {v:?}");
                    }
                    if let Ok(v) = api.GetValue(&CODECAPI_AVENC_COMMON_BUFFER_SIZE) {
                        let vbv = u32::try_from(&v).unwrap_or(0);
                        assert!((120_000..=220_000).contains(&vbv), "125ms VBV must be capped <= 220KB, got {vbv}");
                    }
                }
            }

            // Feed changing high-entropy frames so NVENC rate control actively spends its bitrate budget
            let mut stage_desc = nv12_desc;
            stage_desc.Usage = D3D11_USAGE_STAGING;
            stage_desc.BindFlags = 0;
            stage_desc.CPUAccessFlags = windows::Win32::Graphics::Direct3D11::D3D11_CPU_ACCESS_WRITE.0 as u32;
            let mut st_opt = None;
            dev.CreateTexture2D(&stage_desc, None, Some(&mut st_opt)).expect("create staging");
            let st_tex = st_opt.unwrap();

            let mut total_frames = 0usize;
            let mut total_bytes = 0usize;
            let mut idr_bytes = 0usize;
            let mut bytes_hi = 0usize;
            let mut bytes_lo = 0usize;
            let mut bytes_up = 0usize;
            let mut saw_keyframe = false;
            let mut saw_sps = false;
            let mut sps_plid: Option<[u8; 3]> = None;
            let mut encoded_stream: Vec<Vec<u8>> = Vec::new();
            for i in 0..60i64 {
                let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&st_tex, 0, windows::Win32::Graphics::Direct3D11::D3D11_MAP_WRITE, 0, Some(&mut map)).unwrap();
                let dst = map.pData as *mut u8;
                let pitch = map.RowPitch as usize;
                let seed = (i as u32).wrapping_mul(2654435761);
                for y in 0..1080usize {
                    let row = std::slice::from_raw_parts_mut(dst.add(y * pitch), 1920);
                    let mut xstate = seed ^ ((y as u32).wrapping_mul(2246822519));
                    for px in row.iter_mut() {
                        xstate ^= xstate << 13;
                        xstate ^= xstate >> 17;
                        xstate ^= xstate << 5;
                        *px = (xstate & 0xFF) as u8;
                    }
                }
                ctx.Unmap(&st_tex, 0);
                ctx.CopyResource(&tex, &st_tex);

                if i == 20 {
                    enc.set_bitrate(6_000_000);
                } else if i == 40 {
                    enc.set_bitrate(20_000_000);
                }
                let out = enc
                    .encode(&tex, i * 166_666, 166_666, i == 0)
                    .expect("encode frame");
                for f in out {
                    total_frames += 1;
                    total_bytes += f.data.len();
                    if i == 0 && idr_bytes == 0 {
                        idr_bytes = f.data.len();
                    }
                    if (5..20).contains(&i) {
                        bytes_hi += f.data.len();
                    } else if (25..40).contains(&i) {
                        bytes_lo += f.data.len();
                    } else if (45..60).contains(&i) {
                        bytes_up += f.data.len();
                    }
                    if f.keyframe {
                        saw_keyframe = true;
                    }
                    if let Some(plid) = extract_sps_profile_level_id(&f.data) {
                        saw_sps = true;
                        sps_plid = Some(plid);
                    }
                    if encoded_stream.len() < 8 {
                        encoded_stream.push(f.data);
                    }
                }
            }
            println!(
                "Encoded {total_frames} frames, idr={idr_bytes}B, total={total_bytes}B, hi(20M)={:.1}Mbps, lo(6M)={:.1}Mbps, up(20M)={:.1}Mbps, keyframe={saw_keyframe}, sps={saw_sps}, plid={:02x?}",
                (bytes_hi as f64 * 8.0) / (0.25 * 1e6),
                (bytes_lo as f64 * 8.0) / (0.25 * 1e6),
                (bytes_up as f64 * 8.0) / (0.25 * 1e6),
                sps_plid
            );
            assert!(total_frames >= 1, "expected at least 1 encoded H.264 frame");
            assert!(saw_keyframe, "expected IDR keyframe");
            assert!(saw_sps, "expected SPS NAL in Annex-B stream");
            assert!(
                idr_bytes < 280_000,
                "125ms VBV must cap IDR < 280KB to avoid Wi-Fi burst overflow, got {idr_bytes}B"
            );
            assert!(
                bytes_lo < bytes_hi * 3 / 4,
                "live set_bitrate(20M->6M) must reduce encoded bytes: hi={bytes_hi} lo={bytes_lo}"
            );
            assert!(
                bytes_up > bytes_lo * 5 / 4,
                "live set_bitrate(6M->20M) must raise encoded bytes: lo={bytes_lo} up={bytes_up}"
            );

            // Feed real NVENC H.264 packets into Microsoft H.264 D3D11VA Decoder MFT
            use windows::Win32::Media::MediaFoundation::{IMFDXGIBuffer, MF_LOW_LATENCY};
            use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
            let clsid_dec = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);
            let dec: IMFTransform =
                CoCreateInstance(&clsid_dec, None, CLSCTX_INPROC_SERVER).expect("dec MFT");
            if let Ok(a) = dec.GetAttributes() {
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let mut token = 0u32;
            let mut mgr_opt = None;
            MFCreateDXGIDeviceManager(&mut token, &mut mgr_opt).unwrap();
            let mgr = mgr_opt.unwrap();
            mgr.ResetDevice(&dev, token).unwrap();
            dec.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize).unwrap();

            let in_mt = MFCreateMediaType().unwrap();
            in_mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            in_mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).unwrap();
            in_mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(1920, 1080)).unwrap();
            dec.SetInputType(0, &in_mt, 0).unwrap();
            for idx in 0..16u32 {
                if let Ok(mt) = dec.GetOutputAvailableType(0, idx) {
                    if mt.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                        dec.SetOutputType(0, &mt, 0).unwrap();
                        break;
                    }
                }
            }
            let _ = dec.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = dec.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

            let mut decoded_gpu_frames = 0usize;
            for (i, pkt) in encoded_stream.iter().enumerate() {
                let s = MFCreateSample().unwrap();
                let b = MFCreateMemoryBuffer(pkt.len() as u32).unwrap();
                let mut p = ptr::null_mut();
                b.Lock(&mut p, None, None).unwrap();
                ptr::copy_nonoverlapping(pkt.as_ptr(), p, pkt.len());
                let _ = b.Unlock();
                let _ = b.SetCurrentLength(pkt.len() as u32);
                s.AddBuffer(&b).unwrap();
                let _ = s.SetSampleTime(i as i64 * 166_666);
                dec.ProcessInput(0, &s, 0).expect("dec ProcessInput");

                for _ in 0..4 {
                    let mut ob = [MFT_OUTPUT_DATA_BUFFER {
                        dwStreamID: 0,
                        pSample: std::mem::ManuallyDrop::new(None),
                        dwStatus: 0,
                        pEvents: std::mem::ManuallyDrop::new(None),
                    }];
                    let mut st = 0u32;
                    let hr = dec.ProcessOutput(0, &mut ob, &mut st);
                    let taken = std::mem::ManuallyDrop::take(&mut ob[0].pSample);
                    let _ = std::mem::ManuallyDrop::take(&mut ob[0].pEvents);
                    match hr {
                        Ok(()) => {
                            if let Some(out_s) = taken {
                                let out_b = out_s.GetBufferByIndex(0).unwrap();
                                assert!(out_b.cast::<IMFDXGIBuffer>().is_ok(), "expected GPU IMFDXGIBuffer");
                                decoded_gpu_frames += 1;
                            }
                        }
                        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                            for idx in 0..16u32 {
                                if let Ok(mt) = dec.GetOutputAvailableType(0, idx) {
                                    if mt.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                                        dec.SetOutputType(0, &mt, 0).unwrap();
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                        Err(e) => panic!("unexpected decode error: {e}"),
                    }
                }
            }
            println!("Decoded {decoded_gpu_frames} zero-copy GPU D3D11VA frames from real NVENC stream!");
            assert!(decoded_gpu_frames >= 1, "expected >= 1 decoded GPU frame");
        }
    }
}
