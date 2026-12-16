//! Frame downscaling, idle-frame skipping, and video encoding (JPEG baseline + H.264).

use anyhow::{Context, Result};
use axum::body::Bytes;
use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use jpeg_encoder::{ColorType, Encoder as JpegEncoder};

use crate::capture::RawFrame;

/// Packet type flags at byte 0 of each WebSocket frame.
pub const PACKET_H264_KEY: u8 = 0x01;
#[cfg(any(target_os = "windows", feature = "h264"))]
pub const PACKET_H264_DELTA: u8 = 0x02;
pub const PACKET_JPEG: u8 = 0x10;

/// Selected wire codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecKind {
    /// Pure-Rust JPEG frames (works on plain `http://` LAN URLs in all mobile browsers).
    Jpeg,
    /// H.264 Annex-B frames (Media Foundation hardware/software on Windows, or `--features h264` OpenH264; requires a Secure Context such as `localhost` or `--tls`).
    #[cfg(any(target_os = "windows", feature = "h264"))]
    H264,
}

/// Configuration for the video encoder pipeline.
#[derive(Debug, Clone, Copy)]
pub struct EncodeConfig {
    pub codec: CodecKind,
    pub max_width: u32,
    pub jpeg_quality: u8,
    #[allow(dead_code)]
    pub fps: u32,
    #[allow(dead_code)]
    pub bitrate_bps: u32,
}

/// Reusable encoder state to minimize per-frame allocations.
pub struct FrameEncoder {
    config: EncodeConfig,
    resizer: Resizer,
    resize_opts: ResizeOptions,
    scaled_buf: Vec<u8>,
    payload_buf: Vec<u8>,
    last_signature: Option<u64>,
    #[cfg(target_os = "windows")]
    mf_h264: Option<crate::encode_mf::MfH264Encoder>,
    #[cfg(all(not(target_os = "windows"), feature = "h264"))]
    openh264: Option<openh264::encoder::Encoder>,
    #[cfg(any(target_os = "windows", feature = "h264"))]
    pending_keyframe: bool,
}

impl FrameEncoder {
    pub fn new(config: EncodeConfig) -> Result<Self> {
        Ok(Self {
            config,
            resizer: Resizer::new(),
            resize_opts: ResizeOptions::new()
                .resize_alg(ResizeAlg::Convolution(FilterType::Box))
                .use_alpha(false),
            scaled_buf: Vec::new(),
            payload_buf: Vec::with_capacity(128 * 1024),
            last_signature: None,
            #[cfg(target_os = "windows")]
            mf_h264: None,
            #[cfg(all(not(target_os = "windows"), feature = "h264"))]
            openh264: None,
            #[cfg(any(target_os = "windows", feature = "h264"))]
            pending_keyframe: true,
        })
    }

    /// Scale and encode if the frame content changed (or `force` is true).
    /// Returns `Ok(None)` when the frame is identical to the previously encoded frame.
    pub fn encode_if_changed(&mut self, frame: &RawFrame, force: bool) -> Result<Option<Bytes>> {
        let (out_w, out_h, bgra_slice) = prepare_bgra(
            frame,
            self.config.max_width,
            &mut self.resizer,
            &self.resize_opts,
            &mut self.scaled_buf,
        )?;

        let sig = frame_signature(out_w, out_h, bgra_slice);
        if !force && self.last_signature == Some(sig) {
            return Ok(None);
        }

        self.payload_buf.clear();
        self.payload_buf.resize(17, 0);

        let kind = match self.config.codec {
            CodecKind::Jpeg => {
                let encoder = JpegEncoder::new(&mut self.payload_buf, self.config.jpeg_quality);
                encoder
                    .encode(bgra_slice, out_w as u16, out_h as u16, ColorType::Bgra)
                    .context("JPEG encode failed")?;
                PACKET_JPEG
            }
            #[cfg(any(target_os = "windows", feature = "h264"))]
            CodecKind::H264 => {
                let force_kf = force || self.pending_keyframe;
                self.pending_keyframe = false;
                let res = {
                    #[cfg(target_os = "windows")]
                    {
                        encode_h264_mf(
                            &mut self.mf_h264,
                            self.config,
                            out_w,
                            out_h,
                            bgra_slice,
                            force_kf,
                            &mut self.payload_buf,
                        )?
                    }
                    #[cfg(all(not(target_os = "windows"), feature = "h264"))]
                    {
                        encode_h264_openh264(
                            &mut self.openh264,
                            self.config,
                            out_w,
                            out_h,
                            bgra_slice,
                            frame.timestamp_us,
                            force_kf,
                            &mut self.payload_buf,
                        )?
                    }
                };
                let Some(kind) = res else {
                    // Warmup frame buffered inside encoder; keep signature cleared if forced.
                    if force_kf {
                        self.pending_keyframe = true;
                    }
                    return Ok(None);
                };
                kind
            }
        };

        self.last_signature = Some(sig);
        self.payload_buf[0] = kind;
        self.payload_buf[1..5].copy_from_slice(&out_w.to_le_bytes());
        self.payload_buf[5..9].copy_from_slice(&out_h.to_le_bytes());
        self.payload_buf[9..17].copy_from_slice(&frame.timestamp_us.to_le_bytes());

        Ok(Some(Bytes::copy_from_slice(&self.payload_buf)))
    }
}

#[cfg(target_os = "windows")]
fn encode_h264_mf(
    mf_h264: &mut Option<crate::encode_mf::MfH264Encoder>,
    config: EncodeConfig,
    out_w: u32,
    out_h: u32,
    bgra_slice: &[u8],
    force_kf: bool,
    payload_buf: &mut Vec<u8>,
) -> Result<Option<u8>> {
    let needs_init = match mf_h264 {
        Some(enc) => enc.dimensions() != (out_w, out_h),
        None => true,
    };
    if needs_init {
        let enc =
            crate::encode_mf::MfH264Encoder::new(out_w, out_h, config.fps, config.bitrate_bps)?;
        println!(
            "[beamsen] H.264 encoder ready: {} ({}x{} @ {} fps)",
            enc.backend_name(),
            out_w,
            out_h,
            config.fps
        );
        *mf_h264 = Some(enc);
    }

    // Some transforms buffer the first sample or ignore force-keyframe requests.
    // Re-submit a static picture during warmup, then restart once if necessary.
    let need_key = force_kf || needs_init;
    for attempt in 0..8 {
        if attempt == 4 {
            *mf_h264 = None;
            *mf_h264 = Some(crate::encode_mf::MfH264Encoder::new(
                out_w,
                out_h,
                config.fps,
                config.bitrate_bps,
            )?);
        }
        let enc = mf_h264.as_mut().expect("MF H.264 encoder initialized");
        if let Some((bytes, is_key)) = enc.encode_bgra(bgra_slice, need_key)? {
            if need_key && !is_key {
                continue;
            }
            payload_buf.extend_from_slice(&bytes);
            return Ok(Some(if is_key {
                PACKET_H264_KEY
            } else {
                PACKET_H264_DELTA
            }));
        }
        if !need_key {
            return Ok(None);
        }
    }
    anyhow::bail!("H.264 encoder did not produce a keyframe. Try JPEG or another output size.")
}

#[cfg(all(not(target_os = "windows"), feature = "h264"))]
#[allow(clippy::too_many_arguments)]
fn encode_h264_openh264(
    openh264_enc: &mut Option<openh264::encoder::Encoder>,
    config: EncodeConfig,
    out_w: u32,
    out_h: u32,
    bgra_slice: &[u8],
    timestamp_us: u64,
    force_kf: bool,
    payload_buf: &mut Vec<u8>,
) -> Result<Option<u8>> {
    use openh264::Timestamp;
    use openh264::encoder::{
        BitRate, Encoder, EncoderConfig, FrameRate, FrameType, UsageType, VuiConfig,
    };
    use openh264::formats::{BgraSliceU8, YUVBuffer};

    let first_frame = openh264_enc.is_none();
    if first_frame {
        let enc_cfg = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .adaptive_quantization(false)
            .background_detection(false)
            .bitrate(BitRate::from_bps(config.bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(config.fps as f32))
            // A static desktop may never produce a replacement frame.
            .skip_frames(false)
            .vui(VuiConfig::srgb());
        let api = openh264::OpenH264API::from_source();
        let enc = Encoder::with_api_config(api, enc_cfg)
            .map_err(|e| anyhow::anyhow!("Failed to initialize OpenH264 encoder: {e}"))?;
        *openh264_enc = Some(enc);
    }

    let enc = openh264_enc.as_mut().expect("OpenH264 encoder initialized");
    // The first encode initializes OpenH264 and produces an IDR automatically.
    if force_kf && !first_frame {
        enc.force_intra_frame();
    }
    let bgra = BgraSliceU8::new(bgra_slice, (out_w as usize, out_h as usize));
    let yuv = YUVBuffer::from_rgb_source(bgra);
    let ts = Timestamp::from_millis(timestamp_us / 1000);
    let bitstream = enc
        .encode_at(&yuv, ts)
        .map_err(|e| anyhow::anyhow!("OpenH264 encode failed: {e}"))?;
    bitstream.write_vec(payload_buf);
    Ok(Some(match bitstream.frame_type() {
        FrameType::IDR | FrameType::I => PACKET_H264_KEY,
        _ => PACKET_H264_DELTA,
    }))
}

fn prepare_bgra<'a>(
    frame: &'a RawFrame,
    max_width: u32,
    resizer: &mut Resizer,
    resize_opts: &ResizeOptions,
    scaled_buf: &'a mut Vec<u8>,
) -> Result<(u32, u32, &'a [u8])> {
    let (target_w, target_h) = scaled_dimensions(frame.width, frame.height, max_width);

    if target_w == frame.width && target_h == frame.height {
        return Ok((frame.width, frame.height, &frame.bgra));
    }

    let needed = (target_w * target_h * 4) as usize;
    scaled_buf.resize(needed, 0);

    let src = ImageRef::new(frame.width, frame.height, &frame.bgra, PixelType::U8x4)
        .context("Invalid source frame dimensions")?;
    let mut dst = Image::from_slice_u8(target_w, target_h, scaled_buf, PixelType::U8x4)
        .context("Invalid destination buffer dimensions")?;

    resizer
        .resize(&src, &mut dst, Some(resize_opts))
        .context("SIMD frame resize failed")?;

    Ok((target_w, target_h, scaled_buf))
}

/// Fast strided 64-bit hash (every 64 bytes) to detect static frames in microseconds.
fn frame_signature(width: u32, height: u32, bgra: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325 ^ (u64::from(width) << 32) ^ u64::from(height);
    for chunk in bgra.chunks_exact(8).step_by(8) {
        let word = u64::from_ne_bytes(chunk.try_into().unwrap());
        hash ^= word;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Compute target dimensions clamped to `max_width` and aligned to even numbers (for YUV420).
fn scaled_dimensions(src_w: u32, src_h: u32, max_width: u32) -> (u32, u32) {
    let (w, h) = if max_width > 0 && src_w > max_width {
        let ratio = f64::from(max_width) / f64::from(src_w);
        let scaled_h = (f64::from(src_h) * ratio).round() as u32;
        (max_width, scaled_h.max(2))
    } else {
        (src_w, src_h)
    };
    ((w & !1).max(2), (h & !1).max(2))
}
