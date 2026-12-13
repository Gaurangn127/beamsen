//! Windows Graphics Capture backend and cloaked/blank-frame guards.

use std::mem::size_of;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use super::{CaptureSourceInfo, CaptureTarget, RawFrame, SourceKind, SourceSink};
use crate::compose::CropRect;

pub struct WindowsCaptureHandle {
    pub window: Option<isize>,
    control: CaptureControl<CaptureHandler, anyhow::Error>,
}

impl WindowsCaptureHandle {
    pub fn stop(self) -> Result<()> {
        self.control
            .stop()
            .map_err(|e| anyhow!("Failed to stop Windows capture session: {e}"))
    }
}

struct HandlerFlags {
    sink: SourceSink,
    crop: Option<CropRect>,
    guard_interval: Duration,
}

struct CaptureHandler {
    sink: SourceSink,
    crop: Option<CropRect>,
    guard_interval: Duration,
    start: Instant,
    last_sent: Option<Instant>,
    sent_initial: bool,
    scratch: Vec<u8>,
}

impl GraphicsCaptureApiHandler for CaptureHandler {
    type Flags = HandlerFlags;
    type Error = anyhow::Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self> {
        Ok(Self {
            sink: ctx.flags.sink,
            crop: ctx.flags.crop,
            guard_interval: ctx.flags.guard_interval,
            start: Instant::now(),
            last_sent: None,
            sent_initial: false,
            scratch: Vec::new(),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _capture_control: InternalCaptureControl,
    ) -> Result<()> {
        // Avoid mapping GPU textures when no viewer is connected (after caching 1 initial frame).
        if self.sent_initial && !self.sink.has_viewers() {
            return Ok(());
        }

        // Software guard uses a 15% slack so slight WGC jitter never halves FPS.
        let now = Instant::now();
        if let Some(last) = self.last_sent
            && now.duration_since(last) < self.guard_interval
        {
            return Ok(());
        }

        let src_w = frame.width();
        let src_h = frame.height();
        if src_w < 2 || src_h < 2 {
            return Ok(());
        }

        // Apply crop on GPU (`CopySubresourceRegion`) whenever possible to cut GPU->CPU copy cost.
        let (buffer, out_w, out_h, already_cropped) = if let Some(crop_rect) = self.crop {
            let (l, t, w, h) = crop_rect.resolve(src_w, src_h);
            let sx = (l.floor() as u32).min(src_w.saturating_sub(2));
            let sy = (t.floor() as u32).min(src_h.saturating_sub(2));
            let cw = (w.round() as u32).clamp(2, src_w - sx);
            let ch = (h.round() as u32).clamp(2, src_h - sy);
            let buf = frame
                .buffer_crop(sx, sy, sx + cw, sy + ch)
                .context("Failed to map cropped GPU frame")?;
            (buf, cw, ch, true)
        } else {
            let buf = frame.buffer().context("Failed to map captured frame")?;
            (buf, src_w, src_h, false)
        };

        let bgra_slice = buffer.as_nopadding_buffer(&mut self.scratch);

        // Skip uninitialized/cleared DWM transition frames (all [0, 0, 0, 0]).
        if self.sent_initial && is_uninitialized_bgra(bgra_slice) {
            return Ok(());
        }

        let mut bgra = self.sink.take_buffer();
        bgra.clear();
        bgra.extend_from_slice(bgra_slice);

        self.sink.push(RawFrame {
            width: out_w,
            height: out_h,
            timestamp_us: self.start.elapsed().as_micros() as u64,
            bgra,
            already_cropped,
        });
        self.last_sent = Some(now);
        self.sent_initial = true;
        Ok(())
    }

    fn on_closed(&mut self) -> Result<()> {
        self.sink.close();
        Ok(())
    }
}

fn named_windows() -> Result<Vec<(Window, String, String)>> {
    let self_pid = std::process::id();
    let mut results = Vec::new();
    for window in Window::enumerate().context("Failed to enumerate windows")? {
        if window.process_id().ok() == Some(self_pid) {
            continue;
        }
        let title = window.title().unwrap_or_default();
        if title.trim().is_empty() {
            continue;
        }
        let process = window.process_name().unwrap_or_else(|_| "unknown".into());
        if is_beamsen_cli_console(&title, &process) {
            continue;
        }
        results.push((window, title, process));
    }
    // Sort deterministically by HWND instead of OS Z-order so Alt-Tab/focus changes never shift indices.
    results.sort_by_key(|(w, _, _)| w.as_raw_hwnd() as usize);
    Ok(results)
}

pub fn list_sources() -> Result<Vec<CaptureSourceInfo>> {
    let mut sources = Vec::new();

    for (i, monitor) in Monitor::enumerate()
        .context("Failed to enumerate monitors")?
        .into_iter()
        .enumerate()
    {
        let name = monitor
            .name()
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Display {}", i + 1));
        let dims = match (monitor.width(), monitor.height()) {
            (Ok(w), Ok(h)) => format!("{w}x{h}"),
            _ => "unknown size".into(),
        };
        sources.push(CaptureSourceInfo {
            index: i + 1,
            kind: SourceKind::Monitor,
            title: name,
            detail: dims,
            native_id: None,
        });
    }

    for (i, (window, title, process)) in named_windows()?.into_iter().enumerate() {
        let dims = match (window.width(), window.height()) {
            (Ok(w), Ok(h)) => format!("{process} ({w}x{h})"),
            _ => process,
        };
        sources.push(CaptureSourceInfo {
            index: i + 1,
            kind: SourceKind::Window,
            title,
            detail: dims,
            native_id: Some(window.as_raw_hwnd() as isize),
        });
    }

    Ok(sources)
}

pub fn start_capture(
    target: CaptureTarget,
    crop: Option<CropRect>,
    max_fps: u32,
    sink: SourceSink,
) -> Result<WindowsCaptureHandle> {
    let os_interval = Duration::from_secs_f64(1.0 / f64::from(max_fps.max(1)));
    let guard_interval = os_interval.mul_f64(0.85);
    let flags = HandlerFlags {
        sink,
        crop,
        guard_interval,
    };

    match target {
        CaptureTarget::MonitorIndex(idx) => {
            let monitor =
                Monitor::from_index(idx).with_context(|| format!("Monitor #{idx} not found"))?;
            let name = monitor.name().unwrap_or_else(|_| format!("Display #{idx}"));
            println!("Capturing monitor #{idx}: {name}");
            let settings = Settings::new(
                monitor,
                CursorCaptureSettings::Default,
                DrawBorderSettings::WithoutBorder,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Custom(os_interval),
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                flags,
            );
            let control = CaptureHandler::start_free_threaded(settings)
                .map_err(|e| anyhow!("Failed to start monitor capture: {e}"))?;
            Ok(WindowsCaptureHandle {
                control,
                window: None,
            })
        }
        CaptureTarget::WindowHandle(hwnd) => {
            let window = Window::enumerate()
                .context("Failed to enumerate windows")?
                .into_iter()
                .find(|w| w.as_raw_hwnd() as isize == hwnd && w.is_valid())
                .ok_or_else(|| {
                    anyhow!("Selected window is no longer open; click Refresh and select it again.")
                })?;
            let title = window
                .title()
                .unwrap_or_else(|_| format!("HWND 0x{:X}", hwnd as usize));
            warn_if_minimized(&window, &title);
            warn_if_cloaked(&window, &title);
            println!("Capturing window (HWND 0x{:X}): {title}", hwnd as usize);
            start_window_capture(window, os_interval, flags)
        }
        CaptureTarget::WindowIndex(idx) => {
            let windows = named_windows()?;
            let (window, title, _) = windows
                .into_iter()
                .nth(idx.saturating_sub(1))
                .ok_or_else(|| anyhow!("Window index #{idx} not found (run `beamsen list`)"))?;
            warn_if_minimized(&window, &title);
            warn_if_cloaked(&window, &title);
            println!("Capturing window #{idx}: {title}");
            start_window_capture(window, os_interval, flags)
        }
        CaptureTarget::WindowTitle(needle) => {
            let windows = named_windows()?;
            let (window, title, _) = find_matching_window(windows, &needle)
                .ok_or_else(|| anyhow!("No visible window title or process matches '{needle}'"))?;
            warn_if_minimized(&window, &title);
            warn_if_cloaked(&window, &title);
            println!("Capturing window: {title}");
            start_window_capture(window, os_interval, flags)
        }
        CaptureTarget::Portal => {
            anyhow::bail!(
                "`--portal` is only used on Linux. On Windows, pass `--window`, `--window-index`, `--monitor`, or `--source`."
            )
        }
    }
}

fn find_matching_window(
    windows: Vec<(Window, String, String)>,
    needle: &str,
) -> Option<(Window, String, String)> {
    let needle_lower = needle.to_lowercase();
    let self_pid = std::process::id();

    let candidates: Vec<_> = windows
        .into_iter()
        .filter(|(w, title, proc_name)| {
            w.process_id().ok() != Some(self_pid) && !is_beamsen_cli_console(title, proc_name)
        })
        .collect();

    if let Some(found) = candidates
        .iter()
        .position(|(_, title, _)| title.to_lowercase().contains(&needle_lower))
    {
        return Some(candidates.into_iter().nth(found).unwrap());
    }

    candidates
        .into_iter()
        .find(|(_, _, proc_name)| proc_name.to_lowercase().contains(&needle_lower))
}

fn is_beamsen_cli_console(title: &str, process: &str) -> bool {
    let proc_lower = process.to_lowercase();
    let is_terminal = matches!(
        proc_lower.as_str(),
        "cmd.exe"
            | "conhost.exe"
            | "windowsterminal.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "unknown"
    );
    if !is_terminal {
        return false;
    }
    let title_lower = title.to_lowercase();
    title_lower.contains("beamsen")
        && (title_lower.contains(" share ")
            || title_lower.contains("--window")
            || title_lower.contains("--source"))
}

fn warn_if_minimized(window: &Window, title: &str) {
    if let Ok(rect) = window.rect()
        && rect.left <= -32000
        && rect.top <= -32000
    {
        eprintln!(
            "Warning: '{title}' is minimized. Restore it (it can stay behind other windows) so Windows can capture frames."
        );
    }
}

fn warn_if_cloaked(window: &Window, title: &str) {
    let hwnd = HWND(window.as_raw_hwnd());
    let mut cloaked: u32 = 0;
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    if res.is_ok() && cloaked != 0 {
        eprintln!(
            "Warning: '{title}' is cloaked (likely on another Windows Virtual Desktop). \
             Pin it via Win+Tab -> 'Show this window on all desktops' or it will pause/go black."
        );
    }
}

fn start_window_capture(
    window: Window,
    os_interval: Duration,
    flags: HandlerFlags,
) -> Result<WindowsCaptureHandle> {
    let hwnd = window.as_raw_hwnd() as isize;
    let settings = Settings::new(
        window,
        CursorCaptureSettings::Default,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(os_interval),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        flags,
    );
    let control = CaptureHandler::start_free_threaded(settings)
        .map_err(|e| anyhow!("Failed to start window capture: {e}"))?;
    Ok(WindowsCaptureHandle {
        control,
        window: Some(hwnd),
    })
}

/// Detect an uninitialized/cleared DWM transition surface where sampled pixels are all [0, 0, 0, 0].
fn is_uninitialized_bgra(bgra: &[u8]) -> bool {
    let pixels = bgra.len() / 4;
    if pixels == 0 {
        return true;
    }
    let step = (pixels / 64).max(1);
    for idx in (0..pixels).step_by(step) {
        let p = &bgra[idx * 4..idx * 4 + 4];
        if p != [0, 0, 0, 0] {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_console_running_beamsen_command() {
        assert!(is_beamsen_cli_console(
            "Administrator: Command Prompt - .\\target\\release\\beamsen.exe share --window \"Chrome\" --window \"Discord\" --layout stack",
            "unknown"
        ));
        assert!(!is_beamsen_cli_console(
            "beamsen - Antigravity IDE - README.md",
            "Antigravity IDE.exe"
        ));
        assert!(!is_beamsen_cli_console(
            "#general-chat | Team TEJAS - Discord",
            "Discord.exe"
        ));
    }

    #[test]
    fn detects_uninitialized_transparent_frames_only() {
        let blank = vec![0u8; 400];
        assert!(is_uninitialized_bgra(&blank));

        let mut dark_video = vec![0u8; 400];
        for px in dark_video.chunks_exact_mut(4) {
            px[3] = 255;
        }
        assert!(!is_uninitialized_bgra(&dark_video));
    }
}
