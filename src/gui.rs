//! Lightweight cross-platform desktop GUI (`eframe` / `egui` over OpenGL `glow`).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use eframe::egui::{self, Color32, Margin, RichText, Stroke, Vec2};

use crate::capture::{self, CaptureSourceInfo, CaptureTarget, SourceKind};
use crate::compose::{CropRect, LayoutMode, SourceSpec};
use crate::encode::{CodecKind, EncodeConfig};
use crate::preset::{self, PresetConfig, PresetSource};
use crate::server;
use crate::session::{RunningSession, StreamConfig};

const GRAPHITE: Color32 = Color32::from_rgb(28, 29, 32);
const CREAM: Color32 = Color32::from_rgb(244, 242, 236);
const ORANGE: Color32 = Color32::from_rgb(255, 79, 0);
const OXIDE: Color32 = Color32::from_rgb(184, 58, 0);
const LINE: Color32 = Color32::from_rgb(206, 203, 194);
const SOFT: Color32 = Color32::from_rgb(198, 195, 188);
const MUTED: Color32 = Color32::from_rgb(92, 89, 83);
const TINT: Color32 = Color32::from_rgb(255, 231, 213);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuiCodec {
    Jpeg,
    #[cfg(any(target_os = "windows", feature = "h264"))]
    H264,
}

impl GuiCodec {
    fn label(self) -> &'static str {
        match self {
            Self::Jpeg => "JPEG",
            #[cfg(any(target_os = "windows", feature = "h264"))]
            Self::H264 => "H.264",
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
            Self::DiscordRightChat => "Right chat (28%)",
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
    #[cfg(target_os = "windows")]
    keep_visible: bool,
    detail: String,
    target: CaptureTarget,
    crop_preset: CropPreset,
    crop_text: String,
}

impl SelectedSource {
    #[cfg(target_os = "windows")]
    fn is_window(&self) -> bool {
        matches!(
            self.target,
            CaptureTarget::WindowHandle(_)
                | CaptureTarget::WindowIndex(_)
                | CaptureTarget::WindowTitle(_)
        )
    }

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
        let crop = self
            .active_crop_str()
            .map(str::parse::<CropRect>)
            .transpose()?;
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

pub fn run_gui(rt: Arc<tokio::runtime::Runtime>) -> Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/beamsen.png"))?;
    let logo = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    // Winit uses the small icon in the Windows title bar.
    #[cfg(target_os = "windows")]
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/beamsen-small.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Beamsen")
            .with_icon(icon)
            .with_inner_size([1020.0, 708.0])
            .with_min_inner_size([840.0, 560.0]),
        ..Default::default()
    };

    eframe::run_native(
        "beamsen",
        options,
        Box::new(move |cc| {
            configure_style(&cc.egui_ctx);
            let texture =
                cc.egui_ctx
                    .load_texture("beamsen-logo", logo, egui::TextureOptions::LINEAR);
            Ok(Box::new(BeamsenApp::new(rt, texture)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}

fn heading(text: &str, size: f32) -> RichText {
    RichText::new(text)
        .family(egui::FontFamily::Name("heading".into()))
        .size(size)
}

fn configure_style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let family = fonts.families[&egui::FontFamily::Proportional].clone();
    #[cfg(target_os = "windows")]
    let mut family = family;
    #[cfg(target_os = "windows")]
    if let Some(path) = std::env::var_os("WINDIR") {
        let dir = std::path::PathBuf::from(path).join("Fonts");
        if let Ok(bytes) = std::fs::read(dir.join("segoeui.ttf")) {
            fonts
                .font_data
                .insert("segoe".into(), egui::FontData::from_owned(bytes).into());
            family.insert(0, "segoe".into());
            fonts
                .families
                .insert(egui::FontFamily::Proportional, family.clone());
        }
        if let Ok(bytes) = std::fs::read(dir.join("seguisb.ttf")) {
            fonts
                .font_data
                .insert("semibold".into(), egui::FontData::from_owned(bytes).into());
            family.insert(0, "semibold".into());
        }
    }
    fonts
        .families
        .insert(egui::FontFamily::Name("heading".into()), family);
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::Theme::Light);
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 7.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.slider_width = 150.0;
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
    let mut v = egui::Visuals::light();
    v.panel_fill = CREAM;
    v.window_fill = CREAM;
    v.override_text_color = Some(GRAPHITE);
    v.extreme_bg_color = Color32::from_rgb(228, 225, 217);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1., LINE);
    v.widgets.inactive.bg_fill = Color32::from_rgb(215, 212, 204);
    v.widgets.inactive.weak_bg_fill = Color32::WHITE;
    v.widgets.inactive.bg_stroke = Stroke::new(1., LINE);
    v.widgets.hovered.weak_bg_fill = TINT;
    v.widgets.hovered.bg_stroke = Stroke::new(1., ORANGE);
    v.widgets.active.bg_fill = TINT;
    v.selection.bg_fill = Color32::from_rgb(255, 199, 166);
    v.selection.stroke = Stroke::new(1., OXIDE);
    v.hyperlink_color = OXIDE;
    style.visuals = v;
    ctx.set_global_style(style);
}

fn choice<T: Copy + PartialEq>(ui: &mut egui::Ui, current: &mut T, value: T, title: &str) -> bool {
    let selected = *current == value;
    let label = RichText::new(title).color(if selected { Color32::WHITE } else { GRAPHITE });
    let button = egui::Button::new(label)
        .fill(if selected { GRAPHITE } else { Color32::WHITE })
        .stroke(Stroke::new(1., if selected { GRAPHITE } else { LINE }))
        .corner_radius(6);
    if ui.add(button).clicked() && !selected {
        *current = value;
        true
    } else {
        false
    }
}

fn source_icon(ui: &mut egui::Ui, display: bool, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(24., 24.), egui::Sense::hover());
    let p = ui.painter();
    let at = |x, y| rect.min + egui::vec2(x, y);
    let stroke = Stroke::new(1.5, color);
    p.rect_stroke(
        egui::Rect::from_min_max(at(1., 3.), at(23., 18.)),
        3,
        stroke,
        egui::StrokeKind::Inside,
    );
    if display {
        p.line_segment([at(12., 18.), at(12., 21.)], stroke);
        p.line_segment([at(7., 21.), at(17., 21.)], stroke);
    } else {
        p.line_segment([at(2., 8.), at(22., 8.)], stroke);
        p.circle_filled(at(5., 5.5), 1., color);
    }
}

// A small diagram of the desktop-to-phone workflow, drawn at the native scale.
fn empty_stage(ui: &mut egui::Ui) {
    let (r, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 150.), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 10, Color32::from_rgb(233, 230, 221));
    let at = |x, y| r.center() + egui::vec2(x, y);
    for x in -15..=15 {
        for y in -4..=4 {
            let dot = at(x as f32 * 16., y as f32 * 16.);
            if r.shrink(5.).contains(dot) {
                p.circle_filled(dot, 0.95, Color32::from_rgb(202, 198, 186));
            }
        }
    }
    let outline = Stroke::new(2., GRAPHITE);
    let screen = egui::Rect::from_min_max(at(-101., -46.), at(-17., 6.));
    p.rect_filled(screen, 5, Color32::WHITE);
    p.rect_stroke(screen, 5, outline, egui::StrokeKind::Inside);
    p.line_segment([at(-59., 6.), at(-59., 14.)], outline);
    p.line_segment([at(-76., 14.), at(-42., 14.)], outline);
    let phone = egui::Rect::from_min_max(at(57., -50.), at(93., 16.));
    p.rect_filled(phone, 8, Color32::WHITE);
    p.rect_stroke(phone, 8, outline, egui::StrokeKind::Inside);
    p.line_segment([at(69., 10.), at(81., 10.)], outline);
    for (x, y, w, h) in [(-59., -20., 66., 35.), (75., -19., 25., 43.)] {
        let tile = egui::Rect::from_center_size(at(x, y), egui::vec2(w, h));
        p.rect_filled(tile, 3, ORANGE);
        let tri = vec![at(x - 3., y - 6.), at(x + 6., y), at(x - 3., y + 6.)];
        p.add(egui::Shape::convex_polygon(
            tri,
            Color32::WHITE,
            Stroke::NONE,
        ));
    }
    for i in 0..6 {
        p.circle_filled(at(-5. + i as f32 * 9., -19.), 1.7, ORANGE);
    }
    p.line_segment([at(36., -25.), at(43., -19.)], Stroke::new(2., ORANGE));
    p.line_segment([at(36., -13.), at(43., -19.)], Stroke::new(2., ORANGE));
    p.text(
        at(0., 44.),
        egui::Align2::CENTER_CENTER,
        "Choose a window or display to begin",
        egui::FontId::proportional(15.),
        GRAPHITE,
    );
}

struct BeamsenApp {
    logo: egui::TextureHandle,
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
    #[cfg(target_os = "linux")]
    firewall: crate::firewall::Firewall,
    status_note: Option<String>,
    error_msg: Option<String>,
    show_presets: bool,
    #[cfg(target_os = "windows")]
    legacy: Vec<(&'static str, &'static str)>,
}

impl Drop for BeamsenApp {
    fn drop(&mut self) {
        self.stop_stream();
    }
}

impl BeamsenApp {
    fn new(rt: Arc<tokio::runtime::Runtime>, logo: egui::TextureHandle) -> Self {
        let mut app = Self {
            logo,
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
            #[cfg(target_os = "linux")]
            firewall: Default::default(),
            status_note: None,
            error_msg: None,
            show_presets: false,
            #[cfg(target_os = "windows")]
            legacy: Vec::new(),
        };
        app.refresh_sources();
        app.refresh_presets();
        app
    }

    fn refresh_sources(&mut self) {
        #[cfg(target_os = "windows")]
        {
            self.legacy = crate::occlusion::legacy_policies();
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
        self.status_note = None;
        self.selected.push(SelectedSource {
            label: src.title.clone(),
            #[cfg(target_os = "windows")]
            keep_visible: false,
            detail: src.detail.clone(),
            target,
            crop_preset: CropPreset::Full,
            crop_text: String::new(),
        });
    }

    fn is_source_selected(&self, src: &CaptureSourceInfo) -> bool {
        self.selected
            .iter()
            .any(|sel| match (&sel.target, src.kind) {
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
            (CaptureTarget::WindowHandle(hwnd), SourceKind::Window) => src.native_id == Some(*hwnd),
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

        self.show_presets = false;
        let start_res = self.rt.block_on(RunningSession::start(config));
        match start_res {
            Ok(session) => {
                self.show_ca_qr = false;
                self.load_qr_for_url(ctx, &session.lan_url);
                self.session = Some(session);
                #[cfg(target_os = "windows")]
                for (idx, source) in self.selected.iter_mut().enumerate() {
                    if source.keep_visible
                        && let Err(err) = self.session.as_mut().unwrap().keep_visible(idx, true)
                    {
                        source.keep_visible = false;
                        self.error_msg = Some(format!("{}: {err:#}", source.label));
                    }
                }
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
                self.qr_texture =
                    Some(ctx.load_texture("beamsen_qr", image, egui::TextureOptions::NEAREST));
            }
            Err(err) => {
                self.status_note = Some(format!("QR generation error: {err}"));
            }
        }
    }

    fn stop_stream(&mut self) {
        #[cfg(target_os = "linux")]
        self.firewall.close();
        self.error_msg = None;
        if let Some(mut session) = self.session.take()
            && let Err(err) = self.rt.block_on(session.stop())
        {
            self.error_msg = Some(format!("Stream ended with error: {err:#}"));
        }
        self.status_note = None;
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
            self.tls = self.codec != GuiCodec::Jpeg || cfg.tls.unwrap_or(false);

            let mut loaded_sources = Vec::new();
            for ps in &cfg.sources {
                let spec = ps.to_source_spec()?;
                let (crop_preset, crop_text) = CropPreset::from_crop_str(ps.crop.as_deref());
                let (label, detail) = match &spec.target {
                    CaptureTarget::MonitorIndex(i) => (format!("Monitor #{i}"), "Display"),
                    CaptureTarget::WindowHandle(h) => {
                        (format!("HWND 0x{:X}", *h as usize), "Window handle")
                    }
                    CaptureTarget::WindowIndex(i) => (format!("Window #{i}"), "Preset target"),
                    CaptureTarget::WindowTitle(t) => (t.clone(), "Title match"),
                    CaptureTarget::Portal => ("Desktop Portal".into(), "Linux"),
                };
                loaded_sources.push(SelectedSource {
                    label,
                    #[cfg(target_os = "windows")]
                    keep_visible: false,
                    detail: detail.into(),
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

    fn library(&mut self, ui: &mut egui::Ui) {
        let live = self.session.is_some();
        *ui.visuals_mut() = egui::Visuals::dark();
        ui.visuals_mut().override_text_color = Some(CREAM);
        ui.visuals_mut().selection.stroke = Stroke::new(1., ORANGE);
        ui.visuals_mut().extreme_bg_color = Color32::from_rgb(43, 45, 50);
        ui.visuals_mut().selection.bg_fill = Color32::from_rgb(111, 48, 20);
        ui.horizontal(|ui| {
            ui.image((self.logo.id(), egui::vec2(38., 38.)));
            ui.label(heading("beamsen", 26.));
        });
        ui.add_space(19.);
        ui.horizontal(|ui| {
            ui.label(heading(if live { "On air" } else { "Sources" }, 17.));
            if !live {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        self.refresh_sources();
                    }
                });
            }
        });
        if live {
            ui.add_space(4.);
            egui::ScrollArea::vertical().show(ui, |ui| {
                for (idx, source) in self.selected.iter_mut().enumerate() {
                    ui.push_id(idx, |ui| {
                        ui.add(egui::Label::new(RichText::new(&source.label).strong()).truncate())
                            .on_hover_text(&source.label);
                        if let Some(crop) = source.active_crop_str() {
                            ui.label(RichText::new(crop).color(SOFT));
                        }
                        #[cfg(target_os = "windows")]
                        if source.is_window() && keep_control(ui, &mut source.keep_visible) {
                            if let Err(err) = self
                                .session
                                .as_mut()
                                .unwrap()
                                .keep_visible(idx, source.keep_visible)
                            {
                                source.keep_visible = !source.keep_visible;
                                self.error_msg = Some(format!("{err:#}"));
                            }
                        }
                        ui.separator();
                    });
                }
            });
            return;
        }
        #[cfg(target_os = "linux")]
        if ui.button("Add desktop picker").clicked() {
            self.selected.push(SelectedSource {
                label: "Desktop picker".into(),
                detail: "Wayland / X11".into(),
                target: CaptureTarget::Portal,
                crop_preset: CropPreset::Full,
                crop_text: String::new(),
            });
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.filter_text)
                .hint_text("Find a window or app")
                .desired_width(f32::INFINITY)
                .margin(Margin::symmetric(10, 8)),
        );
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding.x = 8.;
            ui.selectable_value(&mut self.source_tab, SourceTab::All, "All");
            ui.selectable_value(&mut self.source_tab, SourceTab::Windows, "Windows");
            ui.selectable_value(&mut self.source_tab, SourceTab::Monitors, "Displays");
        });
        ui.add_space(3.);
        let query = self.filter_text.trim().to_lowercase();
        let mut toggle = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut count = 0;
                for src in &self.available_sources {
                    let display = src.kind == SourceKind::Monitor;
                    if (display && self.source_tab == SourceTab::Windows)
                        || (!display && self.source_tab == SourceTab::Monitors)
                        || !(src.title.to_lowercase().contains(&query)
                            || src.detail.to_lowercase().contains(&query))
                    {
                        continue;
                    }
                    count += 1;
                    let selected = self.is_source_selected(src);
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 56.),
                        egui::Sense::click(),
                    );
                    let response = response
                        .on_hover_text(format!("{}\n{}", src.title, src.detail))
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if selected || response.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            7,
                            if selected {
                                Color32::from_rgb(69, 42, 31)
                            } else {
                                Color32::from_rgb(51, 52, 56)
                            },
                        );
                    }
                    let color = if selected { ORANGE } else { SOFT };
                    let inner = rect.shrink2(egui::vec2(8., 0.));
                    let mut row = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(inner)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    source_icon(&mut row, display, color);
                    row.allocate_ui_with_layout(
                        egui::vec2((inner.width() - 65.).max(40.), 38.),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 3.;
                            ui.add(
                                egui::Label::new(RichText::new(&src.title).size(14.).color(CREAM))
                                    .truncate()
                                    .selectable(false),
                            );
                            ui.add(
                                egui::Label::new(RichText::new(&src.detail).size(12.).color(SOFT))
                                    .truncate()
                                    .selectable(false),
                            );
                        },
                    );
                    let center = inner.right_center() - egui::vec2(9., 0.);
                    let stroke = Stroke::new(1.6, color);
                    let p = row.painter();
                    if selected {
                        p.line_segment(
                            [center + egui::vec2(-6., 0.), center + egui::vec2(-2., 4.)],
                            stroke,
                        );
                        p.line_segment(
                            [center + egui::vec2(-2., 4.), center + egui::vec2(6., -5.)],
                            stroke,
                        );
                    } else {
                        for d in [egui::vec2(6., 0.), egui::vec2(0., 6.)] {
                            p.line_segment([center - d, center + d], stroke);
                        }
                    }
                    if response.clicked() {
                        toggle = Some((src.clone(), selected));
                    }
                }
                if count == 0 {
                    let text = if cfg!(target_os = "linux") {
                        "Choose the actual sources when streaming starts."
                    } else {
                        "No matching sources"
                    };
                    ui.label(RichText::new(text).color(SOFT));
                }
            });
        if let Some((source, selected)) = toggle {
            if selected {
                self.remove_matching_source(&source);
            } else {
                self.add_available_source(&source);
            }
        }
    }

    fn selected_rows(&mut self, ui: &mut egui::Ui) {
        if self.selected.is_empty() {
            empty_stage(ui);
            return;
        }
        let mut remove = None;
        let mut swap = None;
        let n = self.selected.len();
        for (idx, src) in self.selected.iter_mut().enumerate() {
            ui.push_id(idx, |ui| {
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .stroke(Stroke::new(1., LINE))
                    .corner_radius(8)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            source_icon(
                                ui,
                                matches!(src.target, CaptureTarget::MonitorIndex(_)),
                                ORANGE,
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().button_padding.x = 8.;
                                    if ui.button("Remove").clicked() {
                                        remove = Some(idx);
                                    }
                                    if idx + 1 < n && ui.button("Down").clicked() {
                                        swap = Some((idx, idx + 1));
                                    }
                                    if idx > 0 && ui.button("Up").clicked() {
                                        swap = Some((idx, idx - 1));
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&src.label).strong(),
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(format!(
                                                "{}\n{}",
                                                src.label, src.detail
                                            ));
                                        },
                                    );
                                },
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Crop");
                            egui::ComboBox::from_id_salt("crop")
                                .selected_text(src.crop_preset.label())
                                .width(142.)
                                .show_ui(ui, |ui| {
                                    for option in [
                                        CropPreset::Full,
                                        CropPreset::DiscordRightChat,
                                        CropPreset::LeftThird,
                                        CropPreset::TopHalf,
                                        CropPreset::BottomHalf,
                                        CropPreset::Custom,
                                    ] {
                                        if ui
                                            .selectable_value(
                                                &mut src.crop_preset,
                                                option,
                                                option.label(),
                                            )
                                            .changed()
                                            && let Some(crop) = option.spec_str()
                                        {
                                            src.crop_text = crop.to_string();
                                        }
                                    }
                                });
                            if src.crop_preset == CropPreset::Custom {
                                ui.add(
                                    egui::TextEdit::singleline(&mut src.crop_text)
                                        .desired_width(142.)
                                        .hint_text("x,y,width,height"),
                                );
                            }
                            #[cfg(target_os = "windows")]
                            if src.is_window() {
                                keep_control(ui, &mut src.keep_visible);
                            }
                        });
                    });
            });
        }
        if let Some(idx) = remove {
            self.selected.remove(idx);
        }
        if let Some((a, b)) = swap {
            self.selected.swap(a, b);
        }
        if n > 1 {
            ui.horizontal_wrapped(|ui| {
                ui.label("Layout");
                choice(ui, &mut self.layout, LayoutMode::Stack, "Stack");
                choice(ui, &mut self.layout, LayoutMode::Side, "Side by side");
                choice(ui, &mut self.layout, LayoutMode::Grid, "Grid");
                if ui.button("Clear all").clicked() {
                    self.selected.clear();
                }
            });
        }
    }

    fn video(&mut self, ui: &mut egui::Ui) {
        #[cfg(target_os = "windows")]
        if self.selected.iter().any(|src| src.keep_visible) {
            ui.label(RichText::new("Keep the shared window open and unminimized. Other Chromium windows may also keep rendering.").color(MUTED).size(13.));
        }
        ui.add_space(12.);
        ui.label(heading("Video", 19.));
        ui.separator();
        egui::Grid::new("video")
            .num_columns(2)
            .min_col_width(100.)
            .spacing([18., 11.])
            .show(ui, |ui| {
                ui.label("Format");
                ui.horizontal(|ui| {
                    if choice(ui, &mut self.codec, GuiCodec::Jpeg, "JPEG") {
                        self.tls = false;
                    }
                    #[cfg(any(target_os = "windows", feature = "h264"))]
                    if choice(ui, &mut self.codec, GuiCodec::H264, "H.264") {
                        self.tls = true;
                    }
                    ui.label(
                        RichText::new(if self.codec == GuiCodec::Jpeg {
                            "Easy setup"
                        } else {
                            "Requires HTTPS"
                        })
                        .size(12.)
                        .color(MUTED),
                    );
                });
                ui.end_row();
                ui.label("Max width");
                ui.horizontal(|ui| {
                    ui.spacing_mut().button_padding.x = 10.;
                    for (width, name) in [(720, "720"), (960, "960"), (1280, "1280"), (0, "Native")]
                    {
                        choice(ui, &mut self.max_width, width, name);
                    }
                    if ![720, 960, 1280, 0].contains(&self.max_width) {
                        ui.label(format!("{} px", self.max_width));
                    }
                });
                ui.end_row();
                ui.label("Frame rate");
                ui.horizontal(|ui| {
                    for fps in [15, 30, 60] {
                        choice(ui, &mut self.fps, fps, &fps.to_string());
                    }
                    ui.add(
                        egui::DragValue::new(&mut self.fps)
                            .range(1..=120)
                            .suffix(" fps"),
                    );
                });
                ui.end_row();
                if self.codec == GuiCodec::Jpeg {
                    ui.label("Quality");
                    ui.add(
                        egui::Slider::new(&mut self.quality, 1..=100)
                            .trailing_fill(true)
                            .suffix("%"),
                    );
                } else {
                    ui.label("Bitrate");
                    ui.add(
                        egui::Slider::new(&mut self.bitrate_kbps, 200..=16000)
                            .trailing_fill(true)
                            .suffix(" kbps"),
                    );
                }
                ui.end_row();
            });
        ui.add_space(5.);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Port");
            ui.add(egui::DragValue::new(&mut self.port).range(1024..=65535));
            ui.add_enabled(
                self.codec == GuiCodec::Jpeg,
                egui::Checkbox::new(&mut self.tls, "HTTPS"),
            );
            ui.label(
                RichText::new(if self.tls {
                    "Local certificate"
                } else {
                    "Unencrypted • use trusted Wi-Fi"
                })
                .size(12.)
                .color(MUTED),
            );
        });
    }
    fn connection(&mut self, ui: &mut egui::Ui) {
        let Some(session) = &self.session else {
            return;
        };
        let viewers = session.viewer_count();
        let base = session.lan_url.split("/#").next().unwrap();
        let mut next_qr = None;
        let setup = self.show_ca_qr;
        let url = if setup {
            format!("{base}/trust")
        } else {
            session.lan_url.clone()
        };
        ui.label(heading(
            if setup {
                "Set up HTTPS"
            } else {
                "Connect a device"
            },
            28.,
        ));
        ui.label(
            RichText::new(if setup {
                "Scan to install the local certificate, then switch back to the stream QR."
            } else {
                "Scan on the same Wi-Fi. Anyone with this link can watch until you stop."
            })
            .color(MUTED),
        );
        ui.add_space(10.);
        ui.vertical_centered(|ui| {
            if let Some(tex) = &self.qr_texture {
                let modules = tex.resolution()[0] as f32;
                let side = modules * (242. / modules).floor();
                ui.add(egui::Image::new(tex).fit_to_exact_size(Vec2::splat(side)));
            }
            ui.monospace(base);
            ui.add_space(4.);
            let copy = if setup {
                "Copy setup link"
            } else {
                "Copy stream link"
            };
            if ui.button(copy).clicked() {
                ui.ctx().copy_text(url);
                self.status_note = Some("Link copied".into());
            }
            if ui.link("Open viewer on this PC").clicked() {
                ui.ctx()
                    .open_url(egui::OpenUrl::new_tab(&session.local_url));
            }
            if session.tls
                && ui
                    .link(if setup {
                        "Show stream QR"
                    } else {
                        "Set up phone certificate"
                    })
                    .clicked()
            {
                self.show_ca_qr = !setup;
                let new_url = if setup {
                    session.lan_url.clone()
                } else {
                    format!("{base}/trust")
                };
                next_qr = Some(new_url);
            }
        });
        #[cfg(target_os = "linux")]
        self.firewall.ui(ui, base);
        if let Some(url) = next_qr {
            self.load_qr_for_url(ui.ctx(), &url);
        }
        ui.add_space(8.);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("{} connected", viewers)).strong());
            ui.label(
                RichText::new(format!(
                    "{}   /   {} fps target   /   {}",
                    self.codec.label(),
                    self.fps,
                    if self.tls { "HTTPS" } else { "HTTP" }
                ))
                .color(MUTED),
            );
        });
    }

    #[cfg(target_os = "windows")]
    fn previous_settings(&mut self, ui: &mut egui::Ui) {
        if self.legacy.is_empty() {
            return;
        }
        ui.collapsing("Earlier browser settings", |ui| {
            ui.label("Only remove these policies if you enabled them in an earlier beamsen version. Previous values were never saved.");
            for (browser, key) in self.legacy.clone() {
                if ui.button(format!("Remove {browser} background-pause policies")).clicked() {
                    match crate::occlusion::remove_legacy_pair(key) {
                        Ok(()) => self.status_note = Some(format!("Restart {browser} to apply")),
                        Err(error) => self.error_msg = Some(format!("{error:#}")),
                    }
                    self.legacy = crate::occlusion::legacy_policies();
                }
            }
        });
    }

    fn presets(&mut self, ctx: &egui::Context) {
        let mut show = self.show_presets;
        let mut close = false;
        egui::Window::new("Presets")
            .open(&mut show)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(310.);
                if !self.preset_names.is_empty() {
                    ui.label("Load a saved setup");
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("preset")
                            .width(222.)
                            .selected_text(&self.selected_preset)
                            .show_ui(ui, |ui| {
                                for name in &self.preset_names {
                                    ui.selectable_value(
                                        &mut self.selected_preset,
                                        name.clone(),
                                        name,
                                    );
                                }
                            });
                        if ui.button("Load").clicked() {
                            self.load_selected_preset();
                            close = true;
                        }
                    });
                    ui.separator();
                }
                ui.label("Save current setup");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.save_preset_name)
                            .desired_width(212.)
                            .hint_text("Preset name"),
                    );
                    if ui.button("Save").clicked() {
                        self.save_current_preset();
                        close = true;
                    }
                });
            });
        self.show_presets = show && !close;
    }
}

#[cfg(target_os = "windows")]
fn keep_control(ui: &mut egui::Ui, enabled: &mut bool) -> bool {
    ui.checkbox(enabled, "Keep video active")
        .on_hover_text("Keep covered video playing in place. This can also keep other Chromium windows rendering until the last checkbox is cleared.")
        .changed()
}

impl eframe::App for BeamsenApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        #[cfg(target_os = "linux")]
        self.firewall.poll(ui.ctx(), &mut self.error_msg);
        if self
            .session
            .as_ref()
            .is_some_and(RunningSession::is_finished)
        {
            self.stop_stream();
        }
        let live = self.session.is_some();
        if live {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
        let left = (ui.available_width() * 0.34).clamp(284., 408.);
        egui::Panel::left("sources")
            .exact_size(left)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(GRAPHITE)
                    .inner_margin(Margin::symmetric(20, 24)),
            )
            .show(ui, |ui| self.library(ui));

        egui::Panel::bottom("action")
            .frame(
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .stroke(Stroke::new(1., LINE))
                    .inner_margin(Margin::symmetric(26, 16)),
            )
            .show(ui, |ui| {
                if let Some(error) = &self.error_msg {
                    ui.colored_label(OXIDE, error);
                }
                ui.horizontal(|ui| {
                    let count = self.selected.len();
                    let caption = if let Some(note) = &self.status_note {
                        note.clone()
                    } else if live {
                        "Streaming".into()
                    } else if count == 0 {
                        if cfg!(target_os = "linux") {
                            "Desktop picker".into()
                        } else {
                            "No sources selected".into()
                        }
                    } else {
                        format!("{count} source{}", if count == 1 { "" } else { "s" })
                    };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if live {
                            "Stop streaming"
                        } else {
                            "Start streaming"
                        };
                        let button = egui::Button::new(heading(label, 16.).color(if live {
                            CREAM
                        } else {
                            GRAPHITE
                        }))
                        .fill(if live { OXIDE } else { ORANGE })
                        .min_size(egui::vec2(172., 44.))
                        .corner_radius(8);
                        if ui
                            .add_enabled(live || count > 0 || cfg!(target_os = "linux"), button)
                            .clicked()
                        {
                            self.status_note = None;
                            if live {
                                self.stop_stream();
                            } else {
                                self.start_stream(ui.ctx());
                            }
                            ui.ctx().request_repaint();
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let (r, _) =
                                ui.allocate_exact_size(Vec2::splat(10.), egui::Sense::hover());
                            ui.painter().circle_filled(
                                r.center(),
                                4.,
                                if live { ORANGE } else { MUTED },
                            );
                            ui.add(
                                egui::Label::new(RichText::new(caption).color(MUTED)).truncate(),
                            );
                        });
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(CREAM)
                    .inner_margin(Margin::symmetric(28, 24)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if self.session.is_some() {
                            self.connection(ui);
                            return;
                        }
                        ui.horizontal(|ui| {
                            ui.label(heading("Stream setup", 28.));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("Presets").clicked() {
                                        self.refresh_presets();
                                        self.show_presets = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(10.);
                        self.selected_rows(ui);
                        self.video(ui);
                        #[cfg(target_os = "windows")]
                        self.previous_settings(ui);
                    });
            });
        if self.show_presets && self.session.is_none() {
            self.presets(ui.ctx());
        }
    }
}
