//! Frame downscaling, idle-frame skipping, and video encoding (JPEG baseline + optional OpenH264).

use anyhow::{Context, Result};
use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use jpeg_encoder::{ColorType, Encoder as JpegEncoder};

use crate::capture::RawFrame;

/// Packet type flags at byte 0 of each WebSocket frame.
#[cfg(feature = "h264")]
pub const PACKET_H264_KEY: u8 = 0x01;
#[cfg(feature = "h264")]
pub const PACKET_H264_DELTA: u8 = 0x02;
pub const PACKET_JPEG: u8 = 0x10;

/// Selected wire codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecKind {
    /// Pure-Rust JPEG frames (works on plain `http://` LAN URLs in all mobile browsers).
    Jpeg,
    /// OpenH264 Annex-B frames (requires `--features h264` and a Secure Context such as `localhost` or HTTPS).
    #[cfg(feature = "h264")]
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
    #[cfg(feature = "h264")]
    h264: Option<openh264::encoder::Encoder>,
}

impl FrameEncoder {
    pub fn new(config: EncodeConfig) -> Result<Self> {
        #[cfg(feature = "h264")]
        let h264 = if config.codec == CodecKind::H264 {
            use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, UsageType, VuiConfig};
            let enc_cfg = EncoderConfig::new()
                .usage_type(UsageType::ScreenContentRealTime)
                .bitrate(BitRate::from_bps(config.bitrate_bps))
                .max_frame_rate(FrameRate::from_hz(config.fps as f32))
                .skip_frames(false)
                .vui(VuiConfig::srgb());
            let api = openh264::OpenH264API::from_source();
            Some(
                Encoder::with_api_config(api, enc_cfg)
                    .map_err(|e| anyhow::anyhow!("Failed to initialize OpenH264 encoder: {e}"))?,
            )
        } else {
            None
        };

        Ok(Self {
            config,
            resizer: Resizer::new(),
            resize_opts: ResizeOptions::new()
                .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
                .use_alpha(false),
            scaled_buf: Vec::new(),
            payload_buf: Vec::with_capacity(128 * 1024),
            last_signature: None,
            #[cfg(feature = "h264")]
            h264,
        })
    }

    /// Force an IDR keyframe on the next H.264 encode (e.g. when a new viewer joins).
    pub fn request_keyframe(&mut self) {
        #[cfg(feature = "h264")]
        if let Some(enc) = self.h264.as_mut() {
            enc.force_intra_frame();
        }
    }

    /// Scale and encode if the frame content changed (or `force` is true).
    /// Returns `Ok(None)` when the frame is identical to the previously encoded frame.
    pub fn encode_if_changed(&mut self, frame: &RawFrame, force: bool) -> Result<Option<Vec<u8>>> {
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
        self.last_signature = Some(sig);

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
            #[cfg(feature = "h264")]
            CodecKind::H264 => {
                use openh264::Timestamp;
                use openh264::encoder::FrameType;
                use openh264::formats::{BgraSliceU8, YUVBuffer};

                let enc = self
                    .h264
                    .as_mut()
                    .expect("H.264 encoder missing for H264 codec");
                let bgra = BgraSliceU8::new(bgra_slice, (out_w as usize, out_h as usize));
                let yuv = YUVBuffer::from_rgb_source(bgra);
                let ts = Timestamp::from_millis(frame.timestamp_us / 1000);
                let bitstream = enc
                    .encode_at(&yuv, ts)
                    .map_err(|e| anyhow::anyhow!("OpenH264 encode failed: {e}"))?;
                bitstream.write_vec(&mut self.payload_buf);
                match bitstream.frame_type() {
                    FrameType::IDR | FrameType::I => PACKET_H264_KEY,
                    _ => PACKET_H264_DELTA,
                }
            }
        };

        self.payload_buf[0] = kind;
        self.payload_buf[1..5].copy_from_slice(&out_w.to_le_bytes());
        self.payload_buf[5..9].copy_from_slice(&out_h.to_le_bytes());
        self.payload_buf[9..17].copy_from_slice(&frame.timestamp_us.to_le_bytes());

        Ok(Some(self.payload_buf.clone()))
    }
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

/// Fast 64-bit hash over dimensions and pixel words to skip encoding identical frames.
fn frame_signature(width: u32, height: u32, bgra: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325 ^ (u64::from(width) << 32) ^ u64::from(height);
    let chunks = bgra.chunks_exact(8);
    let rem = chunks.remainder();
    for chunk in chunks {
        let word = u64::from_ne_bytes(chunk.try_into().unwrap());
        hash ^= word;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    for &b in rem {
        hash ^= u64::from(b);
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
