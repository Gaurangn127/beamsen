//! Windows Graphics Capture backend powered by `windows-capture`.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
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

pub struct WindowsCaptureHandle {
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
    min_interval: Duration,
}

struct CaptureHandler {
    sink: SourceSink,
    min_interval: Duration,
    start: Instant,
    last_sent: Option<Instant>,
    scratch: Vec<u8>,
}

impl GraphicsCaptureApiHandler for CaptureHandler {
    type Flags = HandlerFlags;
    type Error = anyhow::Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self> {
        Ok(Self {
            sink: ctx.flags.sink,
            min_interval: ctx.flags.min_interval,
            start: Instant::now(),
            last_sent: None,
            scratch: Vec::new(),
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _capture_control: InternalCaptureControl,
    ) -> Result<()> {
        let now = Instant::now();
        if let Some(last) = self.last_sent
            && now.duration_since(last) < self.min_interval
        {
            return Ok(());
        }

        let width = frame.width();
        let height = frame.height();
        if width == 0 || height == 0 {
            return Ok(());
        }

        let buffer = frame.buffer().context("Failed to map captured frame")?;
        let bgra_slice = buffer.as_nopadding_buffer(&mut self.scratch);

        self.sink.push(RawFrame {
            width,
            height,
            timestamp_us: self.start.elapsed().as_micros() as u64,
            bgra: bgra_slice.to_vec(),
        });
        self.last_sent = Some(now);
        Ok(())
    }

    fn on_closed(&mut self) -> Result<()> {
        self.sink.close();
        Ok(())
    }
}

fn named_windows() -> Result<Vec<(Window, String, String)>> {
    let mut results = Vec::new();
    for window in Window::enumerate().context("Failed to enumerate windows")? {
        let title = window.title().unwrap_or_default();
        if title.trim().is_empty() {
            continue;
        }
        let process = window.process_name().unwrap_or_else(|_| "unknown".into());
        results.push((window, title, process));
    }
    Ok(results)
}

pub fn list_sources() -> Result<Vec<CaptureSourceInfo>> {
    let mut sources = Vec::new();

    for (i, monitor) in Monitor::enumerate()
        .context("Failed to enumerate monitors")?
        .into_iter()
        .enumerate()
    {
        let name = monitor.name().unwrap_or_else(|_| format!("Display {}", i + 1));
        let dims = match (monitor.width(), monitor.height()) {
            (Ok(w), Ok(h)) => format!("{w}x{h}"),
            _ => "unknown size".into(),
        };
        sources.push(CaptureSourceInfo {
            index: i + 1,
            kind: SourceKind::Monitor,
            title: name,
            detail: dims,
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
        });
    }

    Ok(sources)
}

pub fn start_capture(
    target: CaptureTarget,
    max_fps: u32,
    sink: SourceSink,
) -> Result<WindowsCaptureHandle> {
    let min_interval = Duration::from_secs_f64(1.0 / f64::from(max_fps.max(1)));
    let flags = HandlerFlags { sink, min_interval };

    match target {
        CaptureTarget::MonitorIndex(idx) => {
            let monitor = Monitor::from_index(idx)
                .with_context(|| format!("Monitor #{idx} not found"))?;
            let name = monitor.name().unwrap_or_else(|_| format!("Display #{idx}"));
            println!("Capturing monitor #{idx}: {name}");
            let settings = Settings::new(
                monitor,
                CursorCaptureSettings::Default,
                DrawBorderSettings::WithoutBorder,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Custom(min_interval),
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                flags,
            );
            let control = CaptureHandler::start_free_threaded(settings)
                .map_err(|e| anyhow!("Failed to start monitor capture: {e}"))?;
            Ok(WindowsCaptureHandle { control })
        }
        CaptureTarget::WindowIndex(idx) => {
            let windows = named_windows()?;
            let (window, title, _) = windows
                .into_iter()
                .nth(idx.saturating_sub(1))
                .ok_or_else(|| anyhow!("Window index #{idx} not found (run `beamsen list`)"))?;
            warn_if_minimized(&window, &title);
            println!("Capturing window #{idx}: {title}");
            start_window_capture(window, min_interval, flags)
        }
        CaptureTarget::WindowTitle(needle) => {
            let windows = named_windows()?;
            let (window, title, _) = find_matching_window(windows, &needle)
                .ok_or_else(|| anyhow!("No visible window title or process matches '{needle}'"))?;
            warn_if_minimized(&window, &title);
            println!("Capturing window: {title}");
            start_window_capture(window, min_interval, flags)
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
        "cmd.exe" | "conhost.exe" | "windowsterminal.exe" | "powershell.exe" | "pwsh.exe" | "unknown"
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

fn start_window_capture(
    window: Window,
    min_interval: Duration,
    flags: HandlerFlags,
) -> Result<WindowsCaptureHandle> {
    let settings = Settings::new(
        window,
        CursorCaptureSettings::Default,
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(min_interval),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        flags,
    );
    let control = CaptureHandler::start_free_threaded(settings)
        .map_err(|e| anyhow!("Failed to start window capture: {e}"))?;
    Ok(WindowsCaptureHandle { control })
}

#[cfg(test)]
mod tests {
    use super::is_beamsen_cli_console;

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
}
