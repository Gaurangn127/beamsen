//! Per-source cropping and lightweight 2D SIMD multi-window compositor.

use std::fmt;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use fast_image_resize::{
    FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    images::{Image, ImageRef},
};
use serde::{Deserialize, Serialize};

use crate::capture::{CaptureTarget, RawFrame};

const TILE_GAP: u32 = 4;
const BG_PIXEL_BGRA: [u8; 4] = [0x10, 0x0d, 0x0b, 0xff];

/// Arrangement for multiple captured sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    /// Stack sources vertically (ideal for portrait phone screens).
    Stack,
    /// Place sources side by side horizontally.
    Side,
    /// Arrange sources in a 2-column grid.
    Grid,
}

/// Either pixel count or percentage of source dimension.
#[derive(Debug, Clone, Copy)]
pub enum CropValue {
    Pixels(u32),
    Percent(f64),
}

impl CropValue {
    fn resolve(self, total: u32) -> f64 {
        match self {
            Self::Pixels(px) => f64::from(px),
            Self::Percent(pct) => (pct.clamp(0.0, 100.0) / 100.0) * f64::from(total),
        }
    }
}

impl FromStr for CropValue {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let trimmed = s.trim();
        if let Some(num) = trimmed.strip_suffix('%') {
            let pct: f64 = num
                .trim()
                .parse()
                .with_context(|| format!("Invalid crop percentage '{s}'"))?;
            if !(0.0..=100.0).contains(&pct) {
                bail!("Crop percentage '{s}' must be between 0% and 100%");
            }
            Ok(Self::Percent(pct))
        } else {
            let px: u32 = trimmed
                .parse()
                .with_context(|| format!("Invalid crop pixel value '{s}'"))?;
            Ok(Self::Pixels(px))
        }
    }
}

impl fmt::Display for CropValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pixels(px) => write!(f, "{px}"),
            Self::Percent(pct) => {
                if (pct.fract()).abs() < f64::EPSILON {
                    write!(f, "{}%", *pct as i64)
                } else {
                    write!(f, "{pct}%")
                }
            }
        }
    }
}

/// Rectangular crop region (`x,y,w,h` in pixels or `%`).
#[derive(Debug, Clone, Copy)]
pub struct CropRect {
    pub x: CropValue,
    pub y: CropValue,
    pub w: CropValue,
    pub h: CropValue,
}

impl fmt::Display for CropRect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{},{},{}", self.x, self.y, self.w, self.h)
    }
}

impl CropRect {
    /// Resolve and clamp `(left, top, width, height)` within `src_w x src_h`.
    pub fn resolve(self, src_w: u32, src_h: u32) -> (f64, f64, f64, f64) {
        let max_w = f64::from(src_w.max(2));
        let max_h = f64::from(src_h.max(2));

        let left = self.x.resolve(src_w).clamp(0.0, max_w - 2.0);
        let top = self.y.resolve(src_h).clamp(0.0, max_h - 2.0);
        let width = self.w.resolve(src_w).clamp(2.0, max_w - left);
        let height = self.h.resolve(src_h).clamp(2.0, max_h - top);
        (left, top, width, height)
    }
}

impl FromStr for CropRect {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let parts: Vec<&str> = s.split(',').collect();
        if parts.len() != 4 {
            bail!("Crop must have 4 comma-separated values `x,y,w,h` (e.g. `70%,0,30%,100%`), got '{s}'");
        }
        Ok(Self {
            x: parts[0].parse()?,
            y: parts[1].parse()?,
            w: parts[2].parse()?,
            h: parts[3].parse()?,
        })
    }
}

/// A capture target paired with an optional per-source crop rectangle.
#[derive(Debug, Clone)]
pub struct SourceSpec {
    pub target: CaptureTarget,
    pub crop: Option<CropRect>,
}

/// Parse `--source` syntax: `<kind>:<selector>[@x,y,w,h]`.
///
/// Examples:
/// - `window:Discord@70%,0,30%,100%`
/// - `window:Google Meet`
/// - `window-index:3@0,0,800,600`
/// - `monitor:1`
pub fn parse_source_spec(raw: &str) -> Result<SourceSpec> {
    let (target_part, crop) = match raw.rsplit_once('@') {
        Some((head, tail)) if tail.split(',').count() == 4 => {
            (head, Some(tail.parse::<CropRect>()?))
        }
        _ => (raw, None),
    };

    let (kind, selector) = target_part
        .split_once(':')
        .with_context(|| format!("Source '{raw}' must start with `window:`, `window-index:`, or `monitor:`"))?;

    let selector = selector.trim();
    if selector.is_empty() {
        bail!("Empty selector in source '{raw}'");
    }

    let target = match kind.trim().to_ascii_lowercase().as_str() {
        "window" | "w" => CaptureTarget::WindowTitle(selector.to_string()),
        "window-index" | "wi" => {
            let idx: usize = selector
                .parse()
                .with_context(|| format!("Invalid window index '{selector}'"))?;
            CaptureTarget::WindowIndex(idx)
        }
        "monitor" | "m" => {
            let idx: usize = selector
                .parse()
                .with_context(|| format!("Invalid monitor index '{selector}'"))?;
            CaptureTarget::MonitorIndex(idx)
        }
        other => bail!("Unknown source type '{other}'; expected `window`, `window-index`, or `monitor`"),
    };

    Ok(SourceSpec { target, crop })
}

struct PlannedTile {
    source_idx: usize,
    crop: Option<(f64, f64, f64, f64)>,
    dst_x: u32,
    dst_y: u32,
    tile_w: u32,
    tile_h: u32,
}

/// Reusable 2D SIMD compositor that crops and arranges 1..N captured sources.
pub struct Compositor {
    layout: LayoutMode,
    resizer: Resizer,
    tile_buf: Vec<u8>,
    canvas: RawFrame,
    last_canvas_layout: (u32, u32, usize),
}

impl Compositor {
    pub fn new(layout: LayoutMode) -> Self {
        Self {
            layout,
            resizer: Resizer::new(),
            tile_buf: Vec::new(),
            canvas: RawFrame {
                width: 0,
                height: 0,
                timestamp_us: 0,
                bgra: Vec::new(),
                already_cropped: false,
            },
            last_canvas_layout: (0, 0, 0),
        }
    }

    /// Produce either a zero-copy borrow (for 1 uncropped or pre-cropped source) or a composed frame.
    pub fn compose<'a>(
        &'a mut self,
        frames: &'a [Option<RawFrame>],
        specs: &[SourceSpec],
        max_width: u32,
    ) -> Result<Option<&'a RawFrame>> {
        if specs.is_empty() {
            return Ok(None);
        }

        // Zero-copy fast path: single window/monitor uncropped, or already cropped on GPU.
        if specs.len() == 1 {
            let Some(frame) = frames[0].as_ref() else {
                return Ok(None);
            };
            if specs[0].crop.is_none() || frame.already_cropped {
                return Ok(Some(frame));
            }
            let crop = specs[0].crop.unwrap().resolve(frame.width, frame.height);
            let crop_w = (crop.2.round() as u32).max(2);
            let out_w = even_clamped(if max_width > 0 { crop_w.min(max_width) } else { crop_w });
            let out_h = even_clamped(
                ((f64::from(out_w) * crop.3) / crop.2).round() as u32,
            );

            self.canvas.width = out_w;
            self.canvas.height = out_h;
            self.canvas.timestamp_us = frame.timestamp_us;
            self.canvas.bgra.resize((out_w * out_h * 4) as usize, 0);

            let src = ImageRef::new(frame.width, frame.height, &frame.bgra, PixelType::U8x4)
                .context("Invalid source frame dimensions")?;
            let mut dst = Image::from_slice_u8(out_w, out_h, &mut self.canvas.bgra, PixelType::U8x4)
                .context("Invalid cropped destination dimensions")?;

            let opts = ResizeOptions::new()
                .resize_alg(ResizeAlg::Convolution(FilterType::Box))
                .use_alpha(false)
                .crop(crop.0, crop.1, crop.2, crop.3);
            self.resizer
                .resize(&src, &mut dst, Some(&opts))
                .context("Failed to crop and resize frame")?;

            return Ok(Some(&self.canvas));
        }

        // Multi-source composition: gather whichever sources have delivered at least one frame.
        let active: Vec<(usize, &RawFrame)> = frames
            .iter()
            .enumerate()
            .filter_map(|(i, f)| f.as_ref().map(|frame| (i, frame)))
            .collect();
        if active.is_empty() {
            return Ok(None);
        }

        let canvas_w = even_clamped(if max_width > 0 { max_width } else { 960 }).max(64);
        let (canvas_h, tiles) = self.plan_layout(&active, specs, canvas_w);
        let latest_ts = active.iter().map(|(_, f)| f.timestamp_us).max().unwrap_or(0);

        self.canvas.width = canvas_w;
        self.canvas.height = canvas_h;
        self.canvas.timestamp_us = latest_ts;
        let needed = (canvas_w * canvas_h * 4) as usize;
        let layout_key = (canvas_w, canvas_h, tiles.len());
        if layout_key != self.last_canvas_layout || self.canvas.bgra.len() != needed {
            self.canvas.bgra.resize(needed, 0);
            for px in self.canvas.bgra.chunks_exact_mut(4) {
                px.copy_from_slice(&BG_PIXEL_BGRA);
            }
            self.last_canvas_layout = layout_key;
        }

        for tile in tiles {
            let frame = frames[tile.source_idx].as_ref().expect("active frame present");
            let tile_bytes = (tile.tile_w * tile.tile_h * 4) as usize;
            self.tile_buf.resize(tile_bytes, 0);

            let src = ImageRef::new(frame.width, frame.height, &frame.bgra, PixelType::U8x4)
                .context("Invalid source frame dimensions")?;
            let mut dst =
                Image::from_slice_u8(tile.tile_w, tile.tile_h, &mut self.tile_buf, PixelType::U8x4)
                    .context("Invalid tile destination dimensions")?;

            let mut opts = ResizeOptions::new()
                .resize_alg(ResizeAlg::Convolution(FilterType::Box))
                .use_alpha(false);
            if let Some((l, t, w, h)) = tile.crop {
                opts = opts.crop(l, t, w, h);
            }

            self.resizer
                .resize(&src, &mut dst, Some(&opts))
                .context("Failed to resize composite tile")?;

            blit_tile(
                &self.tile_buf,
                tile.tile_w,
                tile.tile_h,
                &mut self.canvas.bgra,
                canvas_w,
                tile.dst_x,
                tile.dst_y,
            );
        }

        Ok(Some(&self.canvas))
    }

    fn plan_layout(
        &self,
        active: &[(usize, &RawFrame)],
        specs: &[SourceSpec],
        canvas_w: u32,
    ) -> (u32, Vec<PlannedTile>) {
        let mut tiles = Vec::with_capacity(active.len());

        match self.layout {
            LayoutMode::Stack => {
                let mut y = 0u32;
                for (pos, &(idx, frame)) in active.iter().enumerate() {
                    let (crop, src_w, src_h) = resolve_crop(specs[idx].crop, frame);
                    let tile_w = canvas_w;
                    let tile_h = even_clamped(((f64::from(tile_w) * src_h) / src_w).round() as u32);
                    if pos > 0 {
                        y += TILE_GAP;
                    }
                    tiles.push(PlannedTile {
                        source_idx: idx,
                        crop,
                        dst_x: 0,
                        dst_y: y,
                        tile_w,
                        tile_h,
                    });
                    y += tile_h;
                }
                (even_clamped(y), tiles)
            }
            LayoutMode::Side => {
                let n = active.len() as u32;
                let total_gap = TILE_GAP * n.saturating_sub(1);
                let col_w = even_clamped(canvas_w.saturating_sub(total_gap) / n.max(1));

                let mut raw_tiles = Vec::with_capacity(active.len());
                let mut max_h = 2u32;
                for &(idx, frame) in active {
                    let (crop, src_w, src_h) = resolve_crop(specs[idx].crop, frame);
                    let tile_h = even_clamped(((f64::from(col_w) * src_h) / src_w).round() as u32);
                    max_h = max_h.max(tile_h);
                    raw_tiles.push((idx, crop, tile_h));
                }

                let canvas_h = even_clamped(max_h);
                for (pos, (idx, crop, tile_h)) in raw_tiles.into_iter().enumerate() {
                    let dst_x = pos as u32 * (col_w + TILE_GAP);
                    let dst_y = (canvas_h.saturating_sub(tile_h)) / 2;
                    tiles.push(PlannedTile {
                        source_idx: idx,
                        crop,
                        dst_x,
                        dst_y,
                        tile_w: col_w,
                        tile_h,
                    });
                }
                (canvas_h, tiles)
            }
            LayoutMode::Grid => {
                let cols = if active.len() == 1 { 1 } else { 2 };
                let col_w = even_clamped(
                    canvas_w.saturating_sub(if cols == 2 { TILE_GAP } else { 0 }) / cols,
                );

                let mut y = 0u32;
                for (row_idx, chunk) in active.chunks(cols as usize).enumerate() {
                    if row_idx > 0 {
                        y += TILE_GAP;
                    }
                    let mut row_h = 2u32;
                    let mut row_items = Vec::with_capacity(chunk.len());
                    for &(idx, frame) in chunk {
                        let (crop, src_w, src_h) = resolve_crop(specs[idx].crop, frame);
                        let tile_h =
                            even_clamped(((f64::from(col_w) * src_h) / src_w).round() as u32);
                        row_h = row_h.max(tile_h);
                        row_items.push((idx, crop, tile_h));
                    }
                    for (col_idx, (idx, crop, tile_h)) in row_items.into_iter().enumerate() {
                        let dst_x = col_idx as u32 * (col_w + TILE_GAP);
                        let dst_y = y + (row_h.saturating_sub(tile_h)) / 2;
                        tiles.push(PlannedTile {
                            source_idx: idx,
                            crop,
                            dst_x,
                            dst_y,
                            tile_w: col_w,
                            tile_h,
                        });
                    }
                    y += row_h;
                }
                (even_clamped(y), tiles)
            }
        }
    }
}

fn resolve_crop(crop: Option<CropRect>, frame: &RawFrame) -> (Option<(f64, f64, f64, f64)>, f64, f64) {
    if frame.already_cropped {
        return (
            None,
            f64::from(frame.width.max(2)),
            f64::from(frame.height.max(2)),
        );
    }
    match crop {
        Some(rect) => {
            let r = rect.resolve(frame.width, frame.height);
            (Some(r), r.2, r.3)
        }
        None => (None, f64::from(frame.width.max(2)), f64::from(frame.height.max(2))),
    }
}

fn even_clamped(v: u32) -> u32 {
    (v & !1).max(2)
}

fn blit_tile(
    tile: &[u8],
    tile_w: u32,
    tile_h: u32,
    canvas: &mut [u8],
    canvas_w: u32,
    dst_x: u32,
    dst_y: u32,
) {
    let tile_stride = (tile_w * 4) as usize;
    let canvas_stride = (canvas_w * 4) as usize;
    let x_offset = (dst_x * 4) as usize;

    for row in 0..tile_h as usize {
        let src_start = row * tile_stride;
        let dst_start = (dst_y as usize + row) * canvas_stride + x_offset;
        canvas[dst_start..dst_start + tile_stride]
            .copy_from_slice(&tile[src_start..src_start + tile_stride]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_frame(width: u32, height: u32, bgra: [u8; 4]) -> RawFrame {
        let mut buf = vec![0u8; (width * height * 4) as usize];
        for px in buf.chunks_exact_mut(4) {
            px.copy_from_slice(&bgra);
        }
        RawFrame {
            width,
            height,
            timestamp_us: 100,
            bgra: buf,
            already_cropped: false,
        }
    }

    #[test]
    fn parses_percent_and_pixel_crops() {
        let rect: CropRect = "70%,0,30%,100%".parse().unwrap();
        let (l, t, w, h) = rect.resolve(1000, 500);
        assert!((l - 700.0).abs() < 0.01);
        assert!((t - 0.0).abs() < 0.01);
        assert!((w - 300.0).abs() < 0.01);
        assert!((h - 500.0).abs() < 0.01);

        let px_rect: CropRect = "100,50,400,200".parse().unwrap();
        assert_eq!(px_rect.resolve(1000, 500), (100.0, 50.0, 400.0, 200.0));
    }

    #[test]
    fn parses_source_spec_with_at_in_title() {
        let spec = parse_source_spec("window:user@domain - Discord@50%,0,50%,100%").unwrap();
        match spec.target {
            CaptureTarget::WindowTitle(t) => assert_eq!(t, "user@domain - Discord"),
            _ => panic!("expected WindowTitle"),
        }
        assert!(spec.crop.is_some());
    }

    #[test]
    fn composes_stacked_and_cropped_frames() {
        let f1 = solid_frame(200, 100, [0, 0, 255, 255]);
        let f2 = solid_frame(200, 100, [255, 0, 0, 255]);
        let frames = vec![Some(f1), Some(f2)];
        let specs = vec![
            SourceSpec {
                target: CaptureTarget::WindowIndex(1),
                crop: None,
            },
            SourceSpec {
                target: CaptureTarget::WindowIndex(2),
                crop: Some("50%,0,50%,100%".parse().unwrap()),
            },
        ];

        let mut compositor = Compositor::new(LayoutMode::Stack);
        let out = compositor.compose(&frames, &specs, 100).unwrap().unwrap();
        assert_eq!(out.width, 100);
        // f1 (200x100 -> 100x50) + gap(4) + f2 crop (100x100 -> 100x100) = 154
        assert_eq!(out.height, 154);
        assert_eq!(out.bgra.len(), (out.width * out.height * 4) as usize);
    }
}
