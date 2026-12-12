//! Lightweight cross-platform desktop GUI (`eframe` / `egui` over OpenGL `glow`).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};

use crate::capture::{self, CaptureSourceInfo, CaptureTarget, SourceKind};
use crate::compose::{CropRect, LayoutMode, SourceSpec};
use crate::encode::{CodecKind, EncodeConfig};
use crate::preset::{self, PresetConfig, PresetSource};
use crate::server;
use crate::session::{RunningSession, StreamConfig};

const BG_WINDOW: Color32 = Color32::from_rgb(13, 17, 23);
const BG_PANEL: Color32 = Color32::from_rgb(17, 22, 29);
const BG_CARD: Color32 = Color32::from_rgb(23, 29, 39);
const BG_CARD_ACTIVE: Color32 = Color32::from_rgb(24, 38, 34);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(44, 52, 65);
const BORDER_ACTIVE: Color32 = Color32::from_rgb(52, 168, 102);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuiCodec {
    Jpeg,
    #[cfg(any(target_os = "windows", feature = "h264"))]
    H264,
}

impl GuiCodec {
    fn label(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG (HTTP)",
            #[cfg(any(target_os = "windows", feature = "h264"))]
            Self::H264 => "H.264 (HW + HTTPS)",
        }
    }

    fn as_name(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            #[cfg(any(target_os = "windows", feature = "h264"))]
            Self::H264 => "h264",
        }
    }
}

impl From<GuiCodec> for CodecKind {
    fn from(value: GuiCodec) -> Self {
        match value {
            GuiCodec::Jpeg => Self::Jpeg,
            #[cfg(any(target_os = "windows", feature = "h264"))]
            GuiCodec::H264 => Self::H264,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceTab {
    All,
    Windows,
    Monitors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CropPreset {
    Full,
    DiscordRightChat,
    LeftThird,
    TopHalf,
    BottomHalf,
    Custom,
}

impl CropPreset {
    fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::DiscordRightChat => "Right Chat (72%)",
            Self::LeftThird => "Left Strip (30%)",
            Self::TopHalf => "Top Half (50%)",
            Self::BottomHalf => "Bottom Half (50%)",
            Self::Custom => "Custom",
        }
    }

    fn spec_str(self) -> Option<&'static str> {
        match self {
            Self::Full => None,
            Self::DiscordRightChat => Some("72%,0,28%,100%"),
            Self::LeftThird => Some("0,0,30%,100%"),
            Self::TopHalf => Some("0,0,100%,50%"),
            Self::BottomHalf => Some("0,50%,100%,50%"),
            Self::Custom => None,
        }
    }

    fn from_crop_str(s: Option<&str>) -> (Self, String) {
        match s {
            None => (Self::Full, String::new()),
            Some("72%,0,28%,100%") => (Self::DiscordRightChat, "72%,0,28%,100%".into()),
            Some("0,0,30%,100%") => (Self::LeftThird, "0,0,30%,100%".into()),
            Some("0,0,100%,50%") => (Self::TopHalf, "0,0,100%,50%".into()),
            Some("0,50%,100%,50%") => (Self::BottomHalf, "0,50%,100%,50%".into()),
            Some(custom) => (Self::Custom, custom.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
struct SelectedSource {
    label: String,
    kind_badge: String,
    detail: String,
    target: CaptureTarget,
    crop_preset: CropPreset,
    crop_text: String,
}

impl SelectedSource {
    fn active_crop_str(&self) -> Option<&str> {
        match self.crop_preset {
            CropPreset::Full => None,
            CropPreset::Custom => {
                let trimmed = self.crop_text.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            }
            preset => preset.spec_str(),
        }
    }

    fn to_source_spec(&self) -> Result<SourceSpec> {
        let crop = self.active_crop_str().map(str::parse::<CropRect>).transpose()?;
        Ok(SourceSpec {
            target: self.target.clone(),
            crop,
        })
    }

    fn to_preset_source(&self) -> Result<PresetSource> {
        let mut spec = self.to_source_spec()?;
        if matches!(spec.target, CaptureTarget::WindowHandle(_)) {
            spec.target = CaptureTarget::WindowTitle(self.label.clone());
        }
        Ok(PresetSource::from_source_spec(&spec))
    }
}

#[derive(Clone, Copy)]
struct TagColors {
    bg: Color32,
    border: Color32,
    fg: Color32,
}

fn tag_pill(ui: &mut egui::Ui, text: &str, colors: TagColors) {
    egui::Frame::new()
        .fill(colors.bg)
        .stroke(Stroke::new(1.0, colors.border))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .size(10.5)
                    .strong()
                    .color(colors.fg),
            );
        });
}

fn monitor_tag_colors() -> TagColors {
    TagColors {
        bg: Color32::from_rgb(16, 38, 66),
        border: Color32::from_rgb(56, 139, 253),
        fg: Color32::from_rgb(147, 197, 253),
    }
}

fn window_tag_colors(hint: &str) -> TagColors {
    let lower = hint.to_lowercase();
    if lower.contains("discord") {
        TagColors {
            bg: Color32::from_rgb(33, 36, 78),
            border: Color32::from_rgb(106, 117, 245),
            fg: Color32::from_rgb(180, 187, 255),
        }
    } else if lower.contains("chrome")
        || lower.contains("edge")
        || lower.contains("brave")
        || lower.contains("firefox")
    {
        TagColors {
            bg: Color32::from_rgb(15, 45, 50),
            border: Color32::from_rgb(45, 212, 191),
            fg: Color32::from_rgb(153, 246, 228),
        }
    } else if lower.contains("meet") || lower.contains("zoom") || lower.contains("teams") {
        TagColors {
            bg: Color32::from_rgb(18, 49, 36),
            border: Color32::from_rgb(52, 211, 153),
            fg: Color32::from_rgb(167, 243, 208),
        }
    } else {
        TagColors {
            bg: Color32::from_rgb(38, 30, 58),
            border: Color32::from_rgb(168, 127, 243),
            fg: Color32::from_rgb(216, 195, 255),
        }
    }
}

fn live_tag_colors() -> TagColors {
    TagColors {
        bg: Color32::from_rgb(16, 52, 34),
        border: Color32::from_rgb(52, 211, 153),
        fg: Color32::from_rgb(110, 231, 183),
    }
}

fn crop_tag_colors() -> TagColors {
    TagColors {
        bg: Color32::from_rgb(54, 35, 14),
        border: Color32::from_rgb(245, 158, 11),
        fg: Color32::from_rgb(252, 211, 77),
    }
}

fn neutral_tag_colors() -> TagColors {
    TagColors {
        bg: Color32::from_rgb(30, 36, 46),
        border: Color32::from_rgb(66, 76, 92),
        fg: Color32::from_rgb(184, 194, 210),
    }
}

fn tls_tag_colors() -> TagColors {
    TagColors {
        bg: Color32::from_rgb(48, 40, 16),
        border: Color32::from_rgb(234, 179, 8),
        fg: Color32::from_rgb(253, 224, 71),
    }
}

fn card_frame(active: bool) -> egui::Frame {
    egui::Frame::new()
        .fill(if active { BG_CARD_ACTIVE } else { BG_CARD })
        .stroke(Stroke::new(
            1.0,
            if active { BORDER_ACTIVE } else { BORDER_SUBTLE },
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
}

fn split_process_and_dims(detail: &str) -> (&str, Option<&str>) {
    if let Some((head, tail)) = detail.rsplit_once(" (")
        && let Some(dims) = tail.strip_suffix(')')
    {
        return (head, Some(dims));
    }
    (detail, None)
}

fn short_app_badge(src: &CaptureSourceInfo) -> String {
    match src.kind {
        SourceKind::Monitor => format!("M{}", src.index),
        SourceKind::Window => {
            let (proc_name, _) = split_process_and_dims(&src.detail);
            let stem = proc_name.strip_suffix(".exe").unwrap_or(proc_name).trim();
            if stem.is_empty() || stem.eq_ignore_ascii_case("unknown") {
                format!("W{}", src.index)
            } else {
                stem.chars().take(12).collect()
            }
        }
    }
}

pub fn run_gui(rt: Arc<tokio::runtime::Runtime>) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("beamsen — Live LAN Streamer")
            .with_inner_size([960.0, 660.0])
            .with_min_inner_size([780.0, 540.0]),
        ..Default::default()
    };

    eframe::run_native(
        "beamsen",
        options,
        Box::new(move |cc| {
            configure_style(&cc.egui_ctx);
            Ok(Box::new(BeamsenApp::new(rt)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}

fn configure_style(ctx: &egui::Context) {
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_WINDOW;
    visuals.panel_fill = BG_PANEL;
    visuals.faint_bg_color = BG_CARD;
    visuals.extreme_bg_color = Color32::from_rgb(10, 13, 18);
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(28, 35, 46);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(38, 47, 62);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    visuals.widgets.active.bg_fill = Color32::from_rgb(46, 58, 76);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);
    visuals.selection.bg_fill = Color32::from_rgb(37, 99, 235);
    style.visuals = visuals;

    ctx.set_global_style(style);
}

struct BeamsenApp {
    rt: Arc<tokio::runtime::Runtime>,
    available_sources: Vec<CaptureSourceInfo>,
    source_tab: SourceTab,
    filter_text: String,
    selected: Vec<SelectedSource>,

    layout: LayoutMode,
    codec: GuiCodec,
    fps: u32,
    max_width: u32,
    quality: u8,
    bitrate_kbps: u32,
    port: u16,
    tls: bool,

    preset_names: Vec<String>,
    selected_preset: String,
    save_preset_name: String,

    session: Option<RunningSession>,
    qr_texture: Option<egui::TextureHandle>,
    show_ca_qr: bool,
    status_note: Option<String>,
    error_msg: Option<String>,
    #[cfg(target_os = "windows")]
    occlusion_status: crate::occlusion::OcclusionStatus,
}

impl Drop for BeamsenApp {
    fn drop(&mut self) {
        self.stop_stream();
    }
}

impl BeamsenApp {
    fn new(rt: Arc<tokio::runtime::Runtime>) -> Self {
        let mut app = Self {
            rt,
            available_sources: Vec::new(),
            source_tab: SourceTab::All,
            filter_text: String::new(),
            selected: Vec::new(),
            layout: LayoutMode::Stack,
            codec: GuiCodec::Jpeg,
            fps: 30,
            max_width: 960,
            quality: 65,
            bitrate_kbps: 2000,
            port: 8080,
            tls: false,
            preset_names: Vec::new(),
            selected_preset: String::new(),
            save_preset_name: String::new(),
            session: None,
            qr_texture: None,
            show_ca_qr: false,
            status_note: None,
            error_msg: None,
            #[cfg(target_os = "windows")]
            occlusion_status: crate::occlusion::OcclusionStatus::default(),
        };
        app.refresh_sources();
        app.refresh_presets();
        app
    }

    fn refresh_sources(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.occlusion_status = crate::occlusion::inspect_status();
        }
        match capture::list_sources() {
            Ok(sources) => {
                self.available_sources = sources;
                self.error_msg = None;
            }
            Err(err) => {
                self.error_msg = Some(format!("Failed to list sources: {err}"));
            }
        }
    }

    fn refresh_presets(&mut self) {
        if let Ok(path) = preset::resolve_read_path(None)
            && let Ok(file) = preset::load_file(&path)
        {
            self.preset_names = file.presets.keys().cloned().collect();
            if self.selected_preset.is_empty()
                && let Some(first) = self.preset_names.first()
            {
                self.selected_preset = first.clone();
            }
        }
    }

    fn add_available_source(&mut self, src: &CaptureSourceInfo) {
        let target = match src.kind {
            SourceKind::Monitor => CaptureTarget::MonitorIndex(src.index),
            SourceKind::Window => src
                .native_id
                .map(CaptureTarget::WindowHandle)
                .unwrap_or(CaptureTarget::WindowIndex(src.index)),
        };
        self.selected.push(SelectedSource {
            label: src.title.clone(),
            kind_badge: short_app_badge(src),
            detail: src.detail.clone(),
            target,
            crop_preset: CropPreset::Full,
            crop_text: String::new(),
        });
    }

    fn is_source_selected(&self, src: &CaptureSourceInfo) -> bool {
        self.selected.iter().any(|sel| match (&sel.target, src.kind) {
            (CaptureTarget::MonitorIndex(idx), SourceKind::Monitor) => *idx == src.index,
            (CaptureTarget::WindowHandle(hwnd), SourceKind::Window) => {
                src.native_id == Some(*hwnd)
            }
            (CaptureTarget::WindowIndex(idx), SourceKind::Window) => *idx == src.index,
            _ => false,
        })
    }

    fn remove_matching_source(&mut self, src: &CaptureSourceInfo) {
        self.selected.retain(|sel| !match (&sel.target, src.kind) {
            (CaptureTarget::MonitorIndex(idx), SourceKind::Monitor) => *idx == src.index,
            (CaptureTarget::WindowHandle(hwnd), SourceKind::Window) => {
                src.native_id == Some(*hwnd)
            }
            (CaptureTarget::WindowIndex(idx), SourceKind::Window) => *idx == src.index,
            _ => false,
        });
    }

    fn start_stream(&mut self, ctx: &egui::Context) {
        self.error_msg = None;
        self.status_note = None;

        let specs = if self.selected.is_empty() {
            if cfg!(target_os = "linux") {
                vec![SourceSpec {
                    target: CaptureTarget::Portal,
                    crop: None,
                }]
            } else {
                self.error_msg = Some("Select at least one Monitor or Window first.".into());
                return;
            }
        } else {
            match self
                .selected
                .iter()
                .map(SelectedSource::to_source_spec)
                .collect::<Result<Vec<_>>>()
            {
                Ok(specs) => specs,
                Err(err) => {
                    self.error_msg = Some(format!("Invalid crop setting: {err}"));
                    return;
                }
            }
        };

        let config = StreamConfig {
            specs,
            layout: self.layout,
            encode: EncodeConfig {
                codec: self.codec.into(),
                max_width: self.max_width,
                jpeg_quality: self.quality.clamp(1, 100),
                fps: self.fps.max(1),
                bitrate_bps: self.bitrate_kbps * 1000,
            },
            port: self.port,
            tls: self.tls,
            print_banner: false,
        };

        let start_res = self.rt.block_on(RunningSession::start(config));
        match start_res {
            Ok(session) => {
                self.show_ca_qr = false;
                self.load_qr_for_url(ctx, &session.lan_url);
                self.session = Some(session);
            }
            Err(err) => {
                self.error_msg = Some(format!("Failed to start stream: {err:#}"));
            }
        }
    }

    fn load_qr_for_url(&mut self, ctx: &egui::Context, url: &str) {
        match server::build_qr_rgba(url) {
            Ok((size, rgba)) => {
                let image = egui::ColorImage::from_rgba_unmultiplied([size, size], &rgba);
                self.qr_texture = Some(ctx.load_texture(
                    "beamsen_qr",
                    image,
                    egui::TextureOptions::NEAREST,
                ));
            }
            Err(err) => {
                self.status_note = Some(format!("QR generation error: {err}"));
            }
        }
    }

    fn stop_stream(&mut self) {
        if let Some(mut session) = self.session.take()
            && let Err(err) = self.rt.block_on(session.stop())
        {
            self.error_msg = Some(format!("Stream ended with error: {err:#}"));
        }
        self.qr_texture = None;
        self.show_ca_qr = false;
    }

    fn load_selected_preset(&mut self) {
        if self.selected_preset.is_empty() {
            return;
        }
        let res = (|| -> Result<()> {
            let path = preset::resolve_read_path(None)?;
            let cfg = preset::load_preset(&path, &self.selected_preset)?;
            if let Some(layout) = cfg.layout {
                self.layout = layout;
            }
            if let Some(fps) = cfg.fps {
                self.fps = fps.clamp(1, 120);
            }
            if let Some(w) = cfg.max_width {
                self.max_width = w;
            }
            if let Some(q) = cfg.quality {
                self.quality = q.clamp(1, 100);
            }
            if let Some(b) = cfg.bitrate_kbps {
                self.bitrate_kbps = b;
            }
            if let Some(p) = cfg.port {
                self.port = p;
            }
            if let Some(c) = cfg.codec.as_deref() {
                match c.trim().to_ascii_lowercase().as_str() {
                    "jpeg" | "jpg" => self.codec = GuiCodec::Jpeg,
                    #[cfg(any(target_os = "windows", feature = "h264"))]
                    "h264" => self.codec = GuiCodec::H264,
                    other => anyhow::bail!("Unsupported codec '{other}' in preset"),
                }
            }
            self.tls = cfg.tls.unwrap_or_else(|| self.codec != GuiCodec::Jpeg);

            let mut loaded_sources = Vec::new();
            for ps in &cfg.sources {
                let spec = ps.to_source_spec()?;
                let (crop_preset, crop_text) = CropPreset::from_crop_str(ps.crop.as_deref());
                let (kind_badge, label, detail) = match &spec.target {
                    CaptureTarget::MonitorIndex(i) => {
                        (format!("M{i}"), format!("Monitor #{i}"), "Display".into())
                    }
                    CaptureTarget::WindowHandle(h) => (
                        "Win".into(),
                        format!("HWND 0x{:X}", *h as usize),
                        "Window handle".into(),
                    ),
                    CaptureTarget::WindowIndex(i) => {
                        (format!("W{i}"), format!("Window #{i}"), "Preset target".into())
                    }
                    CaptureTarget::WindowTitle(t) => {
                        ("Win".into(), t.clone(), "Title match".into())
                    }
                    CaptureTarget::Portal => {
                        ("Portal".into(), "Desktop Portal".into(), "Linux".into())
                    }
                };
                loaded_sources.push(SelectedSource {
                    label,
                    kind_badge,
                    detail,
                    target: spec.target,
                    crop_preset,
                    crop_text,
                });
            }
            self.selected = loaded_sources;
            self.status_note = Some(format!("Loaded preset '{}'", self.selected_preset));
            self.error_msg = None;
            Ok(())
        })();

        if let Err(err) = res {
            self.error_msg = Some(format!("Failed to load preset: {err}"));
        }
    }

    fn save_current_preset(&mut self) {
        let name = self.save_preset_name.trim().to_string();
        if name.is_empty() {
            self.error_msg = Some("Enter a preset name before saving.".into());
            return;
        }
        let res = (|| -> Result<()> {
            let preset_sources = self
                .selected
                .iter()
                .map(SelectedSource::to_preset_source)
                .collect::<Result<Vec<_>>>()?;
            if preset_sources.is_empty() {
                anyhow::bail!("Select at least one source to save a preset.");
            }
            let path = preset::resolve_write_path(None)?;
            let cfg = PresetConfig {
                layout: Some(self.layout),
                fps: Some(self.fps),
                max_width: Some(self.max_width),
                quality: Some(self.quality),
                bitrate_kbps: Some(self.bitrate_kbps),
                codec: Some(self.codec.as_name().to_string()),
                port: Some(self.port),
                tls: Some(self.tls),
                sources: preset_sources,
            };
            preset::save_preset(&path, &name, cfg)?;
            self.selected_preset = name.clone();
            self.save_preset_name.clear();
            self.refresh_presets();
            self.status_note = Some(format!("Saved preset '{name}'"));
            self.error_msg = None;
            Ok(())
        })();

        if let Err(err) = res {
            self.error_msg = Some(format!("Failed to save preset: {err}"));
        }
    }

    fn draw_available_source_row(&mut self, ui: &mut egui::Ui, src: &CaptureSourceInfo) {
        let active = self.is_source_selected(src);
        let badge = short_app_badge(src);
        let badge_colors = match src.kind {
            SourceKind::Monitor => monitor_tag_colors(),
            SourceKind::Window => window_tag_colors(&format!("{} {}", src.title, src.detail)),
        };

        let (_, dims_opt) = split_process_and_dims(&src.detail);

        card_frame(active).show(ui, |ui| {
            ui.horizontal(|ui| {
                tag_pill(ui, &badge, badge_colors);

                // Action button pinned to the right edge so long titles never push it off-screen.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn = if active {
                        egui::Button::new(
                            RichText::new("Selected")
                                .size(11.5)
                                .strong()
                                .color(Color32::from_rgb(167, 243, 208)),
                        )
                        .fill(Color32::from_rgb(20, 74, 48))
                    } else {
                        egui::Button::new(RichText::new("+ Add").size(11.5))
                    };

                    if ui.add(btn).clicked() {
                        if active {
                            self.remove_matching_source(src);
                        } else {
                            self.add_available_source(src);
                        }
                    }

                    if let Some(dims) = dims_opt {
                        ui.label(
                            RichText::new(dims)
                                .size(11.0)
                                .color(Color32::from_rgb(139, 148, 158)),
                        );
                    } else if src.kind == SourceKind::Monitor {
                        ui.label(
                            RichText::new(&src.detail)
                                .size(11.0)
                                .color(Color32::from_rgb(139, 148, 158)),
                        );
                    }

                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let title_resp = ui.add(
                            egui::Label::new(
                                RichText::new(&src.title)
                                    .size(13.0)
                                    .color(Color32::from_rgb(230, 237, 243)),
                            )
                            .truncate(),
                        );
                        title_resp.on_hover_text(format!("{}\n{}", src.title, src.detail));
                    });
                });
            });
        });
    }

    #[cfg(target_os = "windows")]
    fn draw_occlusion_settings_card(&mut self, ui: &mut egui::Ui) {
        let st = self.occlusion_status.clone();
        let ready = st.is_fully_configured();
        let browsers_ok = st.chrome_policy_active && st.edge_policy_active;

        card_frame(ready).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Prevent Browser / Discord Background Pause")
                        .size(14.0)
                        .strong(),
                );
                if browsers_ok {
                    tag_pill(ui, "CHROME/EDGE OK", live_tag_colors());
                } else {
                    tag_pill(ui, "BROWSER NEEDS SETUP", crop_tag_colors());
                }
                if st.discord_exe.is_some() {
                    let badge = format!(
                        "DISCORD {}/{}",
                        st.discord_shortcuts_patched, st.discord_shortcuts_total
                    );
                    let colors = if st.discord_shortcuts_total > 0
                        && st.discord_shortcuts_patched == st.discord_shortcuts_total
                    {
                        live_tag_colors()
                    } else {
                        crop_tag_colors()
                    };
                    tag_pill(ui, &badge, colors);
                }
            });

            ui.add_space(3.0);
            ui.label(
                RichText::new(
                    "Sets HKCU Chrome/Edge policy (no admin) and adds anti-occlusion flags to Discord shortcuts so streams don't pause behind fullscreen windows.",
                )
                .weak()
                .size(11.5),
            );
            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Prevent Browser/Discord Background Pause")
                    .clicked()
                {
                    match crate::occlusion::prevent_background_pause(false) {
                        Ok(msg) => {
                            self.occlusion_status = crate::occlusion::inspect_status();
                            self.error_msg = None;
                            self.status_note = Some(format!(
                                "{msg} Restart open Chrome/Edge/Discord windows if already running."
                            ));
                        }
                        Err(err) => {
                            self.error_msg = Some(format!("Setup failed: {err:#}"));
                        }
                    }
                }

                if st.discord_exe.is_some()
                    && ui
                        .button("Apply & Relaunch Discord")
                        .on_hover_text("Closes Discord (drops any active call) and restarts it with anti-pause flags")
                        .clicked()
                {
                    match crate::occlusion::prevent_background_pause(true) {
                        Ok(msg) => {
                            self.occlusion_status = crate::occlusion::inspect_status();
                            self.error_msg = None;
                            self.status_note = Some(msg);
                        }
                        Err(err) => {
                            self.error_msg = Some(format!("Relaunch failed: {err:#}"));
                        }
                    }
                }

                if (st.chrome_policy_active || st.edge_policy_active)
                    && ui.small_button("Revert Browser Policy").clicked()
                {
                    match crate::occlusion::revert_browser_policies() {
                        Ok(()) => {
                            self.occlusion_status = crate::occlusion::inspect_status();
                            self.error_msg = None;
                            self.status_note = Some(
                                "Removed Chrome/Edge HKCU background occlusion policy.".into(),
                            );
                        }
                        Err(err) => {
                            self.error_msg = Some(format!("Failed to revert policy: {err:#}"));
                        }
                    }
                }
            });
        });
    }
}

impl eframe::App for BeamsenApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(session) = &self.session {
            if session.is_finished() {
                self.stop_stream();
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            }
        }

        let is_live = self.session.is_some();

        egui::Panel::top("beamsen_header").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("beamsen")
                        .size(19.0)
                        .strong()
                        .color(Color32::from_rgb(240, 246, 252)),
                );
                if is_live {
                    tag_pill(ui, "STREAMING", live_tag_colors());
                } else {
                    tag_pill(ui, "LAN READY", neutral_tag_colors());
                }
                tag_pill(
                    ui,
                    if self.codec == GuiCodec::Jpeg {
                        "JPEG"
                    } else {
                        "H.264"
                    },
                    window_tag_colors("chrome"),
                );
                if self.tls {
                    tag_pill(ui, "HTTPS", tls_tag_colors());
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(!is_live, |ui| {
                        if ui.button("Save").clicked() {
                            self.save_current_preset();
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut self.save_preset_name)
                                .hint_text("Save preset as...")
                                .desired_width(120.0),
                        );

                        if !self.preset_names.is_empty() {
                            if ui.button("Load").clicked() {
                                self.load_selected_preset();
                            }
                            egui::ComboBox::from_id_salt("preset_select")
                                .width(135.0)
                                .selected_text(if self.selected_preset.is_empty() {
                                    "Presets"
                                } else {
                                    &self.selected_preset
                                })
                                .show_ui(ui, |ui| {
                                    for name in &self.preset_names {
                                        ui.selectable_value(
                                            &mut self.selected_preset,
                                            name.clone(),
                                            name,
                                        );
                                    }
                                });
                        }
                    });
                });
            });
            ui.add_space(6.0);
        });

        egui::Panel::left("beamsen_sources")
            .default_size(440.0)
            .min_size(340.0)
            .show(ui, |ui| {
                ui.add_space(6.0);
                let monitor_count = self
                    .available_sources
                    .iter()
                    .filter(|s| s.kind == SourceKind::Monitor)
                    .count();
                let window_count = self
                    .available_sources
                    .iter()
                    .filter(|s| s.kind == SourceKind::Window)
                    .count();

                ui.horizontal(|ui| {
                    ui.label(RichText::new("Sources").size(15.0).strong());
                    ui.selectable_value(
                        &mut self.source_tab,
                        SourceTab::All,
                        format!("All ({})", monitor_count + window_count),
                    );
                    ui.selectable_value(
                        &mut self.source_tab,
                        SourceTab::Windows,
                        format!("Windows ({window_count})"),
                    );
                    ui.selectable_value(
                        &mut self.source_tab,
                        SourceTab::Monitors,
                        format!("Displays ({monitor_count})"),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(!is_live, egui::Button::new("Refresh"))
                            .clicked()
                        {
                            self.refresh_sources();
                        }
                    });
                });

                ui.horizontal(|ui| {
                    let search_w = if self.filter_text.is_empty() {
                        ui.available_width()
                    } else {
                        (ui.available_width() - 34.0).max(80.0)
                    };
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter_text)
                            .hint_text("Search window title or app (e.g. Discord, Chrome)...")
                            .desired_width(search_w),
                    );
                    if !self.filter_text.is_empty() && ui.small_button("x").clicked() {
                        self.filter_text.clear();
                    }
                });
                ui.add_space(4.0);

                let needle = self.filter_text.trim().to_lowercase();
                let available = self.available_sources.clone();
                let matches_filter = |src: &CaptureSourceInfo| {
                    needle.is_empty()
                        || src.title.to_lowercase().contains(&needle)
                        || src.detail.to_lowercase().contains(&needle)
                };

                ui.add_enabled_ui(!is_live, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("available_sources_scroll")
                        .max_height(280.0)
                        .show(ui, |ui| {
                            if cfg!(target_os = "linux")
                                && ui.button("+ Use Native Desktop Portal Picker").clicked()
                            {
                                self.selected.push(SelectedSource {
                                    label: "Desktop Portal Picker".into(),
                                    kind_badge: "Portal".into(),
                                    detail: "Wayland / X11".into(),
                                    target: CaptureTarget::Portal,
                                    crop_preset: CropPreset::Full,
                                    crop_text: String::new(),
                                });
                            }

                            let show_monitors = self.source_tab != SourceTab::Windows;
                            let show_windows = self.source_tab != SourceTab::Monitors;

                            if show_monitors {
                                let monitors: Vec<_> = available
                                    .iter()
                                    .filter(|s| s.kind == SourceKind::Monitor && matches_filter(s))
                                    .collect();
                                if !monitors.is_empty() {
                                    if self.source_tab == SourceTab::All {
                                        ui.label(
                                            RichText::new("DISPLAYS")
                                                .size(10.5)
                                                .strong()
                                                .color(Color32::from_rgb(125, 133, 144)),
                                        );
                                    }
                                    for src in monitors {
                                        self.draw_available_source_row(ui, src);
                                    }
                                }
                            }

                            if show_windows {
                                let windows: Vec<_> = available
                                    .iter()
                                    .filter(|s| s.kind == SourceKind::Window && matches_filter(s))
                                    .collect();
                                if !windows.is_empty() {
                                    if self.source_tab == SourceTab::All {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new("APPLICATION WINDOWS")
                                                .size(10.5)
                                                .strong()
                                                .color(Color32::from_rgb(125, 133, 144)),
                                        );
                                    }
                                    for src in windows {
                                        self.draw_available_source_row(ui, src);
                                    }
                                }
                            }
                        });
                });

                ui.add_space(6.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Selected Stream Pipeline").size(14.0).strong());
                    tag_pill(
                        ui,
                        &format!("{}", self.selected.len()),
                        if self.selected.is_empty() {
                            neutral_tag_colors()
                        } else {
                            live_tag_colors()
                        },
                    );
                    if !self.selected.is_empty() && !is_live {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Clear all").clicked() {
                                self.selected.clear();
                            }
                        });
                    }
                });
                ui.add_space(4.0);

                ui.add_enabled_ui(!is_live, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("selected_sources_scroll")
                        .show(ui, |ui| {
                            if self.selected.is_empty() {
                                card_frame(false).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(
                                            "Click '+ Add' on any window or display above to add it here.",
                                        )
                                        .weak(),
                                    );
                                });
                                return;
                            }

                            let mut remove_idx: Option<usize> = None;
                            let mut swap_idx: Option<(usize, usize)> = None;
                            let total = self.selected.len();

                            for (idx, item) in self.selected.iter_mut().enumerate() {
                                let is_monitor =
                                    matches!(item.target, CaptureTarget::MonitorIndex(_));
                                let badge_colors = if is_monitor {
                                    monitor_tag_colors()
                                } else {
                                    window_tag_colors(&format!("{} {}", item.label, item.detail))
                                };
                                let crop_badge = item.active_crop_str().map(str::to_string);

                                card_frame(true).show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        tag_pill(ui, &format!("#{}", idx + 1), neutral_tag_colors());
                                        tag_pill(ui, &item.kind_badge, badge_colors);
                                        if let Some(crop_text) = &crop_badge {
                                            tag_pill(ui, crop_text, crop_tag_colors());
                                        }

                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.small_button("x").clicked() {
                                                    remove_idx = Some(idx);
                                                }
                                                if idx + 1 < total
                                                    && ui.small_button("v").clicked()
                                                {
                                                    swap_idx = Some((idx, idx + 1));
                                                }
                                                if idx > 0 && ui.small_button("^").clicked() {
                                                    swap_idx = Some((idx - 1, idx));
                                                }
                                                ui.with_layout(
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&item.label).strong(),
                                                            )
                                                            .truncate(),
                                                        );
                                                    },
                                                );
                                            },
                                        );
                                    });

                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("Crop").size(12.0).weak());
                                        egui::ComboBox::from_id_salt(("crop_preset", idx))
                                            .selected_text(item.crop_preset.label())
                                            .show_ui(ui, |ui| {
                                                for p in [
                                                    CropPreset::Full,
                                                    CropPreset::DiscordRightChat,
                                                    CropPreset::LeftThird,
                                                    CropPreset::TopHalf,
                                                    CropPreset::BottomHalf,
                                                    CropPreset::Custom,
                                                ] {
                                                    if ui
                                                        .selectable_value(
                                                            &mut item.crop_preset,
                                                            p,
                                                            p.label(),
                                                        )
                                                        .changed()
                                                        && let Some(s) = p.spec_str()
                                                    {
                                                        item.crop_text = s.to_string();
                                                    }
                                                }
                                            });
                                        if item.crop_preset == CropPreset::Custom {
                                            ui.add(
                                                egui::TextEdit::singleline(&mut item.crop_text)
                                                    .hint_text("x,y,w,h")
                                                    .desired_width(130.0),
                                            );
                                        }
                                    });
                                });
                            }

                            if let Some((a, b)) = swap_idx {
                                self.selected.swap(a, b);
                            }
                            if let Some(idx) = remove_idx {
                                self.selected.remove(idx);
                            }
                        });
                });
            });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("central_settings_scroll")
                .show(ui, |ui| {
                    ui.add_space(6.0);

                    card_frame(false).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Video & Layout").size(14.5).strong());
                ui.add_space(6.0);

                ui.add_enabled_ui(!is_live, |ui| {
                    egui::Grid::new("stream_settings_grid")
                        .num_columns(2)
                        .spacing([14.0, 9.0])
                        .show(ui, |ui| {
                            ui.label("Multi-source layout");
                            ui.horizontal(|ui| {
                                ui.selectable_value(&mut self.layout, LayoutMode::Stack, "Stack");
                                ui.selectable_value(&mut self.layout, LayoutMode::Side, "Side");
                                ui.selectable_value(&mut self.layout, LayoutMode::Grid, "Grid");
                            });
                            ui.end_row();

                            ui.label("Codec");
                            ui.horizontal(|ui| {
                                if ui
                                    .selectable_value(
                                        &mut self.codec,
                                        GuiCodec::Jpeg,
                                        GuiCodec::Jpeg.label(),
                                    )
                                    .changed()
                                {
                                    self.tls = false;
                                }
                                #[cfg(any(target_os = "windows", feature = "h264"))]
                                if ui
                                    .selectable_value(
                                        &mut self.codec,
                                        GuiCodec::H264,
                                        GuiCodec::H264.label(),
                                    )
                                    .changed()
                                {
                                    self.tls = true;
                                }
                            });
                            ui.end_row();

                            ui.label("Frame rate (FPS)");
                            ui.horizontal(|ui| {
                                for preset_fps in [15u32, 30, 60] {
                                    ui.selectable_value(
                                        &mut self.fps,
                                        preset_fps,
                                        format!("{preset_fps}"),
                                    );
                                }
                                ui.add(egui::Slider::new(&mut self.fps, 5..=60).show_value(true));
                            });
                            ui.end_row();

                            ui.label("Max width");
                            ui.horizontal(|ui| {
                                for (w, lbl) in [
                                    (720u32, "720p"),
                                    (960, "960"),
                                    (1280, "1280"),
                                    (0, "Native"),
                                ] {
                                    ui.selectable_value(&mut self.max_width, w, lbl);
                                }
                            });
                            ui.end_row();

                            if self.codec == GuiCodec::Jpeg {
                                ui.label("JPEG quality");
                                ui.add(egui::Slider::new(&mut self.quality, 20..=95));
                                ui.end_row();
                            } else {
                                ui.label("H.264 bitrate (kbps)");
                                ui.add(egui::Slider::new(&mut self.bitrate_kbps, 500..=8000));
                                ui.end_row();
                            }

                            ui.label("Port & security");
                            ui.horizontal(|ui| {
                                ui.add(egui::DragValue::new(&mut self.port).range(1024..=65535));
                                ui.checkbox(&mut self.tls, "Auto-HTTPS (--tls)");
                            });
                            ui.end_row();
                        });
                });
            });

            #[cfg(target_os = "windows")]
            if !is_live {
                ui.add_space(8.0);
                self.draw_occlusion_settings_card(ui);
            }

            ui.add_space(10.0);
            if is_live {
                if ui
                    .add_sized(
                        [ui.available_width(), 40.0],
                        egui::Button::new(
                            RichText::new("Stop Streaming")
                                .strong()
                                .size(15.0)
                                .color(Color32::WHITE),
                        )
                        .fill(Color32::from_rgb(172, 46, 54)),
                    )
                    .clicked()
                {
                    self.stop_stream();
                }
            } else if ui
                .add_sized(
                    [ui.available_width(), 40.0],
                    egui::Button::new(
                        RichText::new("Start Streaming")
                            .strong()
                            .size(15.0)
                            .color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(35, 134, 80)),
                )
                .clicked()
            {
                self.start_stream(ui.ctx());
            }

            if let Some(err) = &self.error_msg {
                ui.add_space(8.0);
                card_frame(false).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.colored_label(Color32::from_rgb(248, 113, 113), err);
                });
            }
            if let Some(note) = &self.status_note {
                ui.add_space(6.0);
                ui.colored_label(Color32::from_rgb(147, 197, 253), note);
            }

            let live_info = self
                .session
                .as_ref()
                .map(|s| (s.viewer_count(), s.lan_url.clone(), s.local_url.clone(), s.tls));

            if let Some((viewers, lan_url, local_url, tls)) = live_info {
                let active_qr_url = if tls && self.show_ca_qr {
                    format!("{lan_url}/trust")
                } else {
                    lan_url.clone()
                };

                ui.add_space(10.0);
                card_frame(true).show(ui, |ui| {
                    ui.set_width(ui.available_width());

                    ui.horizontal(|ui| {
                        tag_pill(ui, "LIVE", live_tag_colors());
                        tag_pill(
                            ui,
                            &format!(
                                "{} VIEWER{}",
                                viewers,
                                if viewers == 1 { "" } else { "S" }
                            ),
                            neutral_tag_colors(),
                        );
                        tag_pill(ui, &format!("{} FPS", self.fps), neutral_tag_colors());
                        if tls {
                            tag_pill(ui, "LOCAL CA HTTPS", tls_tag_colors());
                        }
                    });
                    ui.add_space(10.0);

                    ui.horizontal(|ui| {
                        if let Some(tex) = &self.qr_texture {
                            egui::Frame::new()
                                .fill(Color32::WHITE)
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(6))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Image::new(tex)
                                            .fit_to_exact_size(Vec2::new(178.0, 178.0)),
                                    );
                                });
                        }
                        ui.add_space(12.0);
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(if tls && self.show_ca_qr {
                                    "Scan to install Root CA on phone (/trust)"
                                } else {
                                    "Scan on your phone (same Wi-Fi)"
                                })
                                .strong(),
                            );
                            ui.add_space(4.0);
                            ui.monospace(&active_qr_url);
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if ui.button("Copy URL").clicked() {
                                    ui.ctx().copy_text(active_qr_url.clone());
                                    self.status_note = Some("Copied URL to clipboard.".into());
                                }
                                if ui.button("Open Local").clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(&local_url));
                                }
                                if tls {
                                    let ca_btn_label = if self.show_ca_qr {
                                        "Stream QR"
                                    } else {
                                        "Phone CA Setup QR"
                                    };
                                    if ui.button(ca_btn_label).clicked() {
                                        self.show_ca_qr = !self.show_ca_qr;
                                        let next_url = if self.show_ca_qr {
                                            format!("{lan_url}/trust")
                                        } else {
                                            lan_url.clone()
                                        };
                                        self.load_qr_for_url(ui.ctx(), &next_url);
                                    }
                                }
                            });
                            if tls {
                                ui.add_space(8.0);
                                let hint = if self.show_ca_qr {
                                    "Download beamsen-ca.crt -> trust it once in Phone Settings -> then switch back to Stream QR."
                                } else {
                                    "First time on this phone? Tap 'Phone CA Setup QR' to install & trust the Local CA once (removes HTTPS warnings)."
                                };
                                ui.label(RichText::new(hint).weak().size(11.5));
                            }
                        });
                    });
                });
            }
                });
        });
    }
}
