//! Windows Media Foundation hardware-accelerated H.264 encoder (with automatic MF software fallback).

use std::ffi::c_void;
use std::mem::ManuallyDrop;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFShutdown, IMFTransform,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, METransformHaveOutput, METransformNeedInput,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_NOSOCKET,
    MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, eAVEncH264VProfile_Base, eAVEncH264VProfile_Main,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4,
};
use windows::core::{GUID, Interface};

struct ComMtaThreadGuard(bool);

impl Drop for ComMtaThreadGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

thread_local! {
    static COM_MTA_GUARD: ComMtaThreadGuard = {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComMtaThreadGuard(hr.is_ok())
    };
}

fn ensure_com_mta() {
    COM_MTA_GUARD.with(|_| {});
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn variant_u32(val: u32) -> VARIANT {
    variant_raw(VT_UI4, VARIANT_0_0_0 { ulVal: val })
}

fn variant_bool(val: bool) -> VARIANT {
    variant_raw(
        VT_BOOL,
        VARIANT_0_0_0 {
            boolVal: if val { VARIANT_TRUE } else { VARIANT_FALSE },
        },
    )
}

fn variant_raw(vt: VARENUM, payload: VARIANT_0_0_0) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: payload,
            }),
        },
    }
}

struct MfStartupGuard(bool);

impl Drop for MfStartupGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                let _ = MFShutdown();
            }
        }
    }
}

/// Windows Media Foundation H.264 encoder (hardware MFT preferred, software MFT fallback).
pub struct MfH264Encoder {
    _mf_guard: MfStartupGuard,
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    event_gen: Option<IMFMediaEventGenerator>,
    pending_need_input: u32,
    provides_samples: bool,
    out_buf_size: u32,
    width: u32,
    height: u32,
    frame_index: u64,
    frame_duration_100ns: i64,
    nv12_buf: Vec<u8>,
    headers: ParameterSets,
    backend_name: &'static str,
}

// SAFETY: Access to MfH264Encoder is exclusively `&mut self`, and COM MTA is joined on each worker thread.
unsafe impl Send for MfH264Encoder {}

impl Drop for MfH264Encoder {
    fn drop(&mut self) {
        ensure_com_mta();
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

impl MfH264Encoder {
    /// Create a new low-latency H.264 encoder for even dimensions (`width x height`).
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self> {
        ensure_com_mta();
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .context("MFStartup failed for Windows Media Foundation")?;
        }
        let mf_guard = MfStartupGuard(true);

        let width = (width & !1).max(2);
        let height = (height & !1).max(2);
        let fps = fps.max(1);
        let bitrate_bps = bitrate_bps.max(200_000);

        // Prefer dedicated GPU hardware MFTs (Intel QSV / AMD AMF / NVIDIA NVENC), then fall back to MF software/async MFTs.
        let attempts = [
            (
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                "Media Foundation hardware H.264",
            ),
            (
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                "Media Foundation software H.264",
            ),
        ];

        let mut last_err: Option<anyhow::Error> = None;
        for (flags, label) in attempts {
            match try_open_mft(flags, width, height, fps, bitrate_bps) {
                Ok(mut enc) => {
                    enc._mf_guard = mf_guard;
                    enc.backend_name = label;
                    return Ok(enc);
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| anyhow!("No Windows Media Foundation H.264 encoder found")))
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend_name
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Encode one BGRA frame, returning Annex-B H.264 bytes and whether the packet contains an IDR/SPS keyframe.
    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        force_keyframe: bool,
    ) -> Result<Option<(Vec<u8>, bool)>> {
        ensure_com_mta();
        bgra_to_nv12(bgra, self.width, self.height, &mut self.nv12_buf)?;

        let mut out_bytes = Vec::new();
        if let Some(event_gen) = &self.event_gen.clone() {
            while self.pending_need_input == 0 {
                let ev = unsafe { event_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) }
                    .context("MF async encoder GetEvent failed before input")?;
                let ev_type = unsafe { ev.GetType()? };
                if ev_type == METransformNeedInput.0 as u32 {
                    self.pending_need_input += 1;
                } else if ev_type == METransformHaveOutput.0 as u32 {
                    self.collect_one_output(&mut out_bytes)?;
                }
            }
        }

        if force_keyframe {
            if let Some(api) = &self.codec_api {
                let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant_u32(1)) };
            }
        }

        let sample = create_input_sample(
            &self.nv12_buf,
            (self.frame_index as i64) * self.frame_duration_100ns,
            self.frame_duration_100ns,
        )?;
        self.frame_index += 1;

        let input_res = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        if let Err(err) = input_res {
            if err.code() == MF_E_NOTACCEPTING && self.event_gen.is_none() {
                self.drain_sync_outputs(&mut out_bytes)?;
                unsafe { self.transform.ProcessInput(0, &sample, 0) }
                    .context("MF ProcessInput retry failed")?;
            } else {
                return Err(err).context("MF ProcessInput failed");
            }
        }

        if let Some(event_gen) = &self.event_gen.clone() {
            self.pending_need_input = self.pending_need_input.saturating_sub(1);
            loop {
                let ev = unsafe { event_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) }
                    .context("MF async encoder GetEvent failed after input")?;
                let ev_type = unsafe { ev.GetType()? };
                if ev_type == METransformHaveOutput.0 as u32 {
                    self.collect_one_output(&mut out_bytes)?;
                    if !out_bytes.is_empty() {
                        break;
                    }
                } else if ev_type == METransformNeedInput.0 as u32 {
                    self.pending_need_input += 1;
                    // Encoder needs another input frame before emitting output (warmup buffering).
                    if out_bytes.is_empty() {
                        return Ok(None);
                    }
                    break;
                }
            }
        } else {
            self.drain_sync_outputs(&mut out_bytes)?;
        }

        if out_bytes.is_empty() {
            return Ok(None);
        }

        let is_key = self.headers.prepare(&mut out_bytes);
        Ok(Some((out_bytes, is_key)))
    }

    fn drain_sync_outputs(&mut self, out_bytes: &mut Vec<u8>) -> Result<()> {
        loop {
            match self.collect_one_output(out_bytes) {
                Ok(true) => continue,
                Ok(false) => break,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    fn collect_one_output(&mut self, out_bytes: &mut Vec<u8>) -> Result<bool> {
        let mut status = 0u32;
        let sample = if self.provides_samples {
            None
        } else {
            let s = unsafe { MFCreateSample() }?;
            let min_size = self.out_buf_size.max(self.width * self.height).max(262_144);
            let buf = unsafe { MFCreateMemoryBuffer(min_size) }?;
            unsafe { s.AddBuffer(&buf)? };
            Some(s)
        };

        let mut output_bufs = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];

        let res = unsafe {
            self.transform
                .ProcessOutput(0, &mut output_bufs, &mut status)
        };

        // Always reclaim COM pointers from ManuallyDrop to avoid refcount leaks.
        let returned_sample = unsafe { ManuallyDrop::take(&mut output_bufs[0].pSample) };
        let _returned_events = unsafe { ManuallyDrop::take(&mut output_bufs[0].pEvents) };

        match res {
            Ok(()) => {
                if let Some(s) = returned_sample {
                    append_sample_bytes(&s, out_bytes)?;
                }
                Ok(true)
            }
            Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
            Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                self.refresh_output_type()?;
                Ok(true)
            }
            Err(err) => Err(err).context("MF ProcessOutput failed"),
        }
    }

    fn refresh_output_type(&mut self) -> Result<()> {
        let mut idx = 0u32;
        while let Ok(mt) = unsafe { self.transform.GetOutputAvailableType(0, idx) } {
            if let Ok(subtype) = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) } {
                if subtype == MFVideoFormat_H264 {
                    unsafe { self.transform.SetOutputType(0, &mt, 0)? };
                    let info = unsafe { self.transform.GetOutputStreamInfo(0)? };
                    self.provides_samples =
                        (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                    self.out_buf_size = info.cbSize;
                    return Ok(());
                }
            }
            idx += 1;
        }
        bail!("MF encoder stream changed without a compatible H.264 output type")
    }
}

fn try_open_mft(
    flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> Result<MfH264Encoder> {
    let input_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };

    let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input_info),
            Some(&output_info),
            &mut activates_ptr,
            &mut count,
        )
        .context("MFTEnumEx failed for H.264 encoder")?;
    }

    if activates_ptr.is_null() || count == 0 {
        if !activates_ptr.is_null() {
            unsafe { CoTaskMemFree(Some(activates_ptr as *const c_void)) };
        }
        bail!("No MF H.264 encoders matched flags {:?}", flags);
    }

    let activates: Vec<Option<IMFActivate>> = unsafe {
        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        let vec = slice.iter_mut().map(Option::take).collect();
        CoTaskMemFree(Some(activates_ptr as *const c_void));
        vec
    };

    let mut last_err: Option<anyhow::Error> = None;
    for activate_opt in activates {
        let Some(activate) = activate_opt else {
            continue;
        };
        match init_activate(&activate, width, height, fps, bitrate_bps) {
            Ok(enc) => return Ok(enc),
            Err(err) => {
                unsafe {
                    let _ = activate.ShutdownObject();
                }
                last_err = Some(err);
            }
        }
    }

    Err(last_err
        .unwrap_or_else(|| anyhow!("All enumerated MF H.264 encoders failed to initialize")))
}

fn init_activate(
    activate: &IMFActivate,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> Result<MfH264Encoder> {
    let transform: IMFTransform = unsafe { activate.ActivateObject()? };

    let mut is_async = false;
    if let Ok(attrs) = unsafe { transform.GetAttributes() } {
        if unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) } == Ok(1) {
            unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)? };
            is_async = true;
        }
    }

    let event_gen = if is_async {
        Some(
            transform
                .cast::<IMFMediaEventGenerator>()
                .context("Async MFT missing IMFMediaEventGenerator")?,
        )
    } else {
        None
    };

    let codec_api = transform.cast::<ICodecAPI>().ok();
    if let Some(api) = &codec_api {
        unsafe {
            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &variant_bool(true));
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &variant_u32(0));
            let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &variant_u32(bitrate_bps));
        }
    }

    // Output media type MUST be set before input media type on H.264 MFTs.
    set_h264_output_type(&transform, width, height, fps, bitrate_bps)?;
    set_nv12_input_type(&transform, width, height, fps)?;

    let out_info = unsafe { transform.GetOutputStreamInfo(0)? };
    let provides_samples = (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;

    unsafe {
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }

    Ok(MfH264Encoder {
        _mf_guard: MfStartupGuard(false),
        transform,
        codec_api,
        event_gen,
        pending_need_input: 0,
        provides_samples,
        out_buf_size: out_info.cbSize,
        width,
        height,
        frame_index: 0,
        frame_duration_100ns: (10_000_000i64 / (fps as i64)).max(1),
        headers: ParameterSets::default(),
        nv12_buf: Vec::with_capacity((width * height * 3 / 2) as usize),
        backend_name: "Media Foundation H.264",
    })
}

fn set_h264_output_type(
    transform: &IMFTransform,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_bps: u32,
) -> Result<()> {
    let profiles = [
        Some(eAVEncH264VProfile_Base.0 as u32),
        Some(eAVEncH264VProfile_Main.0 as u32),
        None,
    ];
    let mut last_err = None;
    for profile in profiles {
        let mt: IMFMediaType = unsafe { MFCreateMediaType()? };
        unsafe {
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            mt.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
            mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
            mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))?;
            if let Some(p) = profile {
                mt.SetUINT32(&MF_MT_MPEG2_PROFILE, p)?;
            }
            match transform.SetOutputType(0, &mt, 0) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = Some(e),
            }
        }
    }
    Err(anyhow!(
        "Failed to set H.264 output type ({}x{}): {:?}",
        width,
        height,
        last_err
    ))
}

fn set_nv12_input_type(transform: &IMFTransform, width: u32, height: u32, fps: u32) -> Result<()> {
    let mt: IMFMediaType = unsafe { MFCreateMediaType()? };
    unsafe {
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))?;
        if transform.SetInputType(0, &mt, 0).is_ok() {
            return Ok(());
        }
    }

    // Some hardware MFTs prefer an enumerated input media type template with size/rate updated.
    let mut idx = 0u32;
    while let Ok(avail) = unsafe { transform.GetInputAvailableType(0, idx) } {
        if unsafe { avail.GetGUID(&MF_MT_SUBTYPE) }.ok() == Some(MFVideoFormat_NV12) {
            unsafe {
                avail.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(width, height))?;
                avail.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(fps, 1))?;
                if transform.SetInputType(0, &avail, 0).is_ok() {
                    return Ok(());
                }
            }
        }
        idx += 1;
    }

    bail!("Failed to set NV12 input type ({width}x{height}) on H.264 MFT")
}

fn create_input_sample(
    nv12: &[u8],
    timestamp_100ns: i64,
    duration_100ns: i64,
) -> Result<IMFSample> {
    unsafe {
        let len: u32 = nv12.len().try_into().context("NV12 buffer overflow")?;
        let buffer = MFCreateMemoryBuffer(len)?;
        let mut dst_ptr: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut dst_ptr, None, None)?;
        std::ptr::copy_nonoverlapping(nv12.as_ptr(), dst_ptr, nv12.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(len)?;

        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(timestamp_100ns)?;
        sample.SetSampleDuration(duration_100ns)?;
        Ok(sample)
    }
}

fn append_sample_bytes(sample: &IMFSample, out: &mut Vec<u8>) -> Result<()> {
    unsafe {
        let buf = sample.ConvertToContiguousBuffer()?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut cur_len = 0u32;
        buf.Lock(&mut ptr, None, Some(&mut cur_len))?;
        if !ptr.is_null() && cur_len > 0 {
            let slice = std::slice::from_raw_parts(ptr, cur_len as usize);
            out.extend_from_slice(slice);
        }
        buf.Unlock()?;
    }
    Ok(())
}

/// Convert packed BGRA8 (`4 * width * height`) into semi-planar NV12 (BT.601 studio range).
pub fn bgra_to_nv12(bgra: &[u8], width: u32, height: u32, dst: &mut Vec<u8>) -> Result<()> {
    let w = width as usize;
    let h = height as usize;
    if !w.is_multiple_of(2) || !h.is_multiple_of(2) || w == 0 || h == 0 {
        bail!("NV12 conversion requires non-zero even dimensions, got {width}x{height}");
    }
    let expected_bgra = w * h * 4;
    if bgra.len() < expected_bgra {
        bail!(
            "BGRA buffer too small for {width}x{height}: got {}, need {expected_bgra}",
            bgra.len()
        );
    }

    let y_len = w * h;
    let uv_len = y_len / 2;
    dst.resize(y_len + uv_len, 0);
    let (y_plane, uv_plane) = dst.split_at_mut(y_len);
    let row_bytes = w * 4;

    for y in 0..h {
        let src_row = &bgra[y * row_bytes..(y + 1) * row_bytes];
        let y_row = &mut y_plane[y * w..(y + 1) * w];
        for (x, px) in src_row.chunks_exact(4).enumerate() {
            let b = px[0] as i32;
            let g = px[1] as i32;
            let r = px[2] as i32;
            y_row[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8;
        }
    }

    for y_pair in 0..(h / 2) {
        let r0 = &bgra[(y_pair * 2) * row_bytes..(y_pair * 2 + 1) * row_bytes];
        let r1 = &bgra[(y_pair * 2 + 1) * row_bytes..(y_pair * 2 + 2) * row_bytes];
        let uv_row = &mut uv_plane[y_pair * w..(y_pair + 1) * w];

        for x_pair in 0..(w / 2) {
            let o0 = x_pair * 8;
            let b =
                (r0[o0] as i32 + r0[o0 + 4] as i32 + r1[o0] as i32 + r1[o0 + 4] as i32 + 2) >> 2;
            let g =
                (r0[o0 + 1] as i32 + r0[o0 + 5] as i32 + r1[o0 + 1] as i32 + r1[o0 + 5] as i32 + 2)
                    >> 2;
            let r =
                (r0[o0 + 2] as i32 + r0[o0 + 6] as i32 + r1[o0 + 2] as i32 + r1[o0 + 6] as i32 + 2)
                    >> 2;
            let u = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            let v = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            uv_row[x_pair * 2] = u;
            uv_row[x_pair * 2 + 1] = v;
        }
    }

    Ok(())
}

/// WebCodecs needs an IDR and its parameter sets in the same Annex-B chunk.
/// Some transforms send the parameter sets only at stream startup.
#[derive(Default)]
struct ParameterSets {
    sps: Vec<u8>,
    pps: Vec<u8>,
}

impl ParameterSets {
    fn prepare(&mut self, bytes: &mut Vec<u8>) -> bool {
        let mut idr = false;
        let mut has_sps = false;
        let mut has_pps = false;
        let mut starts = bytes
            .windows(3)
            .enumerate()
            .filter_map(|(i, p)| (p == [0, 0, 1]).then_some(i + 3))
            .peekable();
        while let Some(start) = starts.next() {
            let Some(header) = bytes.get(start) else {
                break;
            };
            let target = match header & 31 {
                5 => {
                    idr = true;
                    break;
                }
                7 => {
                    has_sps = true;
                    &mut self.sps
                }
                8 => {
                    has_pps = true;
                    &mut self.pps
                }
                _ => continue,
            };
            let end = starts.peek().map_or(bytes.len(), |next| next - 3);
            target.clear();
            target.extend_from_slice(&[0, 0, 0, 1]);
            target.extend_from_slice(&bytes[start..end]);
        }
        if !idr || self.sps.is_empty() || self.pps.is_empty() {
            return false;
        }
        if !has_sps || !has_pps {
            *bytes = [self.sps.as_slice(), &self.pps, bytes].concat();
        }
        true
    }
}

// Keep unused GUID import cleanly scoped if future attributes need explicit typing.
const _: fn() -> GUID = || MFMediaType_Video;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_to_nv12_converts_even_frame_with_expected_planes() {
        // 2x2 white BGRA pixels -> Y ~= 235, U = 128, V = 128.
        let bgra = [255u8; 2 * 2 * 4];
        let mut nv12 = Vec::new();
        bgra_to_nv12(&bgra, 2, 2, &mut nv12).unwrap();
        assert_eq!(nv12.len(), 6);
        assert_eq!(&nv12[..4], &[235, 235, 235, 235]);
        assert_eq!(&nv12[4..], &[128, 128]);
    }

    #[test]
    fn late_idr_includes_parameter_sets() {
        let mut sets = ParameterSets::default();
        let mut headers = vec![0, 0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0x01];
        assert!(!sets.prepare(&mut headers));
        let mut idr = vec![0, 0, 1, 0x65, 0x88];
        assert!(sets.prepare(&mut idr));
        assert!(ParameterSets::default().prepare(&mut idr));
        assert!(!sets.prepare(&mut vec![0, 0, 1, 0x41, 0x9a]));
    }

    #[test]
    fn mf_h264_encoder_encodes_synthetic_frames() {
        let mut enc = MfH264Encoder::new(320, 240, 30, 1_000_000)
            .expect("Windows Media Foundation H.264 encoder should initialize");
        let mut bgra = vec![0u8; 320 * 240 * 4];
        let mut outputs = Vec::new();
        for frame_idx in 0..4u8 {
            for (i, chunk) in bgra.chunks_exact_mut(4).enumerate() {
                chunk[0] = ((i + frame_idx as usize * 17) & 0xFF) as u8;
                chunk[1] = 128;
                chunk[2] = ((i / 320) & 0xFF) as u8;
                chunk[3] = 255;
            }
            if let Some(pkt) = enc
                .encode_bgra(&bgra, frame_idx == 0)
                .expect("MF H.264 encode should succeed")
            {
                outputs.push(pkt);
            }
        }
        assert!(
            !outputs.is_empty(),
            "MF encoder {} should emit at least one H.264 packet over 4 frames",
            enc.backend_name()
        );
        assert!(
            outputs.iter().any(|(_, is_key)| *is_key),
            "First emitted sequence should include an SPS/IDR keyframe"
        );
    }
}
