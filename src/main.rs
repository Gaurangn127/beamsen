//! beamsen — beam a screen, window, or multi-window composite live to another device over LAN.

mod capture;
mod compose;
mod encode;
#[cfg(target_os = "windows")]
mod encode_mf;
mod preset;
mod server;

use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, bail};
use axum::body::Bytes;
use clap::{Args, Parser, Subcommand, ValueEnum};
use tokio::sync::{Notify, RwLock, broadcast};

use crate::capture::{CaptureTarget, FrameHub, RawFrame, SourceKind};
use crate::compose::{Compositor, CropRect, LayoutMode, SourceSpec, parse_source_spec};
use crate::encode::{CodecKind, EncodeConfig, FrameEncoder, PACKET_JPEG};
use crate::preset::{PresetConfig, PresetSource};

#[derive(Parser)]
#[command(
    name = "beamsen",
    version,
    about = "Beam a screen, window, or multi-window layout live to other devices"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List capturable monitors and application windows.
    List,
    /// Start streaming one or more monitors/windows over HTTP/WebSocket.
    Share(ShareArgs),
    /// Manage saved TOML presets.
    Preset {
        #[command(subcommand)]
        action: PresetCommand,
    },
}

#[derive(Args)]
struct ShareArgs {
    /// Load a named preset from `beamsen.toml` or your user presets file.
    #[arg(long)]
    preset: Option<String>,

    /// Save the resolved capture sources & options under this preset name.
    #[arg(long)]
    save_preset: Option<String>,

    /// Path to a custom TOML presets file.
    #[arg(long)]
    config: Option<PathBuf>,

    /// Window title substring (case-insensitive). Repeatable for multi-window layouts.
    #[arg(long)]
    window: Vec<String>,

    /// 1-based window index from `beamsen list`. Repeatable.
    #[arg(long)]
    window_index: Vec<usize>,

    /// 1-based monitor index from `beamsen list`. Repeatable.
    #[arg(long)]
    monitor: Vec<usize>,

    /// Crop region `x,y,w,h` (pixels or `%`, e.g. `70%,0,30%,100%`). Repeatable; pairs in order with sources.
    #[arg(long)]
    crop: Vec<String>,

    /// Explicit source spec `<window|window-index|monitor>:<selector>[@x,y,w,h]`. Repeatable.
    #[arg(long)]
    source: Vec<String>,

    /// Use the native Linux desktop picker (Wayland/X11 portal) to select one or more windows/monitors.
    #[arg(long)]
    portal: bool,

    /// Layout when sharing multiple sources [default: stack].
    #[arg(long, value_enum)]
    layout: Option<LayoutMode>,

    /// Maximum capture/encode FPS [default: 30].
    #[arg(long)]
    fps: Option<u32>,

    /// Maximum output width in pixels (0 = native resolution for single uncropped source) [default: 960].
    #[arg(long)]
    max_width: Option<u32>,

    /// JPEG quality (1-100) when using jpeg codec [default: 65].
    #[arg(long)]
    quality: Option<u8>,

    /// Target bitrate in kbps when using h264 codec [default: 2000].
    #[arg(long)]
    bitrate_kbps: Option<u32>,

    /// Video codec to stream [default: jpeg].
    #[arg(long, value_enum)]
    codec: Option<CliCodec>,

    /// Enable auto self-signed HTTPS (--tls); auto-enabled when `--codec h264` is used.
    #[arg(long)]
    tls: bool,

    /// Local HTTP/HTTPS port [default: 8080].
    #[arg(long)]
    port: Option<u16>,
}

#[derive(Subcommand)]
enum PresetCommand {
    /// List saved presets.
    List {
        /// Path to a custom TOML presets file.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print the active/default preset file path.
    Path {
        /// Path to a custom TOML presets file.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Create a starter presets TOML file with examples.
    Init {
        /// Path to a custom TOML presets file.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Delete a saved preset by name.
    Delete {
        /// Name of the preset to delete.
        name: String,
        /// Path to a custom TOML presets file.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CliCodec {
    Jpeg,
    #[cfg(any(target_os = "windows", feature = "h264"))]
    H264,
}

impl CliCodec {
    fn parse_name(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Ok(Self::Jpeg),
            #[cfg(any(target_os = "windows", feature = "h264"))]
            "h264" => Ok(Self::H264),
            #[cfg(not(any(target_os = "windows", feature = "h264")))]
            "h264" => bail!("Preset requests codec 'h264', but on non-Windows hosts this binary was built without `--features h264`"),
            other => bail!("Unknown codec '{other}' in preset (expected `jpeg` or `h264`)"),
        }
    }

    fn as_name(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            #[cfg(any(target_os = "windows", feature = "h264"))]
            Self::H264 => "h264",
        }
    }

    fn is_h264(self) -> bool {
        match self {
            Self::Jpeg => false,
            #[cfg(any(target_os = "windows", feature = "h264"))]
            Self::H264 => true,
        }
    }
}

impl From<CliCodec> for CodecKind {
    fn from(value: CliCodec) -> Self {
        match value {
            CliCodec::Jpeg => CodecKind::Jpeg,
            #[cfg(any(target_os = "windows", feature = "h264"))]
            CliCodec::H264 => CodecKind::H264,
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::List => {
            let sources = capture::list_sources()?;
            println!("Monitors:");
            for s in sources.iter().filter(|s| s.kind == SourceKind::Monitor) {
                println!("  [m:{}] {} ({})", s.index, s.title, s.detail);
            }
            println!("\nWindows:");
            for s in sources.iter().filter(|s| s.kind == SourceKind::Window) {
                println!("  [w:{}] {} — {}", s.index, s.title, s.detail);
            }
            println!("\nExamples:");
            println!("  beamsen share --window \"Discord\"");
            println!("  beamsen share --window \"Discord\" --crop 70%,0,30%,100%");
            println!("  beamsen share --window \"Meet\" --window \"Discord\" --layout stack");
            println!("  beamsen share --preset meet-companion");
        }
        Command::Preset { action } => handle_preset_command(action)?,
        Command::Share(args) => run_share(args).await?,
    }

    Ok(())
}

fn handle_preset_command(action: PresetCommand) -> Result<()> {
    match action {
        PresetCommand::Path { config } => {
            let path = preset::resolve_read_path(config.as_deref())?;
            println!("{}", path.display());
        }
        PresetCommand::Init { config } => {
            let path = preset::resolve_write_path(config.as_deref())?;
            preset::write_starter_file(&path)?;
            println!("Created starter presets file: {}", path.display());
        }
        PresetCommand::List { config } => {
            let path = preset::resolve_read_path(config.as_deref())?;
            let file = preset::load_file(&path)?;
            println!("Preset file: {}", path.display());
            if file.presets.is_empty() {
                println!("  (no presets saved — run `beamsen preset init` or `beamsen share ... --save-preset <name>`)");
                return Ok(());
            }
            for (name, cfg) in &file.presets {
                let layout = cfg
                    .layout
                    .map(|l| format!("{l:?}").to_lowercase())
                    .unwrap_or_else(|| "stack".into());
                let srcs: Vec<String> = cfg.sources.iter().map(PresetSource::summary).collect();
                println!("  {name} [layout={layout}] -> {}", srcs.join(" + "));
            }
        }
        PresetCommand::Delete { name, config } => {
            let path = preset::resolve_write_path(config.as_deref())?;
            if preset::delete_preset(&path, &name)? {
                println!("Deleted preset '{name}' from {}", path.display());
            } else {
                bail!("Preset '{name}' not found in {}", path.display());
            }
        }
    }
    Ok(())
}

async fn run_share(args: ShareArgs) -> Result<()> {
    let loaded_preset = if let Some(name) = &args.preset {
        let path = preset::resolve_read_path(args.config.as_deref())?;
        let p = preset::load_preset(&path, name)?;
        println!("Loaded preset '{name}' from {}", path.display());
        Some(p)
    } else {
        None
    };

    let layout = args
        .layout
        .or_else(|| loaded_preset.as_ref().and_then(|p| p.layout))
        .unwrap_or(LayoutMode::Stack);
    let fps = args
        .fps
        .or_else(|| loaded_preset.as_ref().and_then(|p| p.fps))
        .unwrap_or(30);
    let max_width = args
        .max_width
        .or_else(|| loaded_preset.as_ref().and_then(|p| p.max_width))
        .unwrap_or(960);
    let quality = args
        .quality
        .or_else(|| loaded_preset.as_ref().and_then(|p| p.quality))
        .unwrap_or(65);
    let bitrate_kbps = args
        .bitrate_kbps
        .or_else(|| loaded_preset.as_ref().and_then(|p| p.bitrate_kbps))
        .unwrap_or(2000);
    let port = args
        .port
        .or_else(|| loaded_preset.as_ref().and_then(|p| p.port))
        .unwrap_or(8080);

    let codec = match args.codec {
        Some(c) => c,
        None => match loaded_preset.as_ref().and_then(|p| p.codec.as_deref()) {
            Some(name) => CliCodec::parse_name(name)?,
            None => CliCodec::Jpeg,
        },
    };
    let tls = if args.tls {
        true
    } else if let Some(preset_tls) = loaded_preset.as_ref().and_then(|p| p.tls) {
        preset_tls
    } else if codec.is_h264() {
        eprintln!(
            "[beamsen] Auto-enabling HTTPS (--tls) so phone browsers allow H.264 WebCodecs."
        );
        true
    } else {
        false
    };

    let has_cli_sources = args.portal
        || !args.window.is_empty()
        || !args.window_index.is_empty()
        || !args.monitor.is_empty()
        || !args.source.is_empty();

    let specs = if has_cli_sources {
        build_source_specs(
            args.window,
            args.window_index,
            args.monitor,
            args.crop,
            args.source,
            args.portal,
        )?
    } else if let Some(preset_cfg) = &loaded_preset {
        if preset_cfg.sources.is_empty() {
            bail!("Preset has no `sources` defined.");
        }
        if !args.crop.is_empty() {
            bail!("`--crop` cannot override preset sources without `--window`/`--monitor`/`--source`.");
        }
        preset_cfg
            .sources
            .iter()
            .map(PresetSource::to_source_spec)
            .collect::<Result<Vec<_>>>()?
    } else {
        build_source_specs(
            args.window,
            args.window_index,
            args.monitor,
            args.crop,
            args.source,
            args.portal,
        )?
    };

    if let Some(save_name) = &args.save_preset {
        let save_path = preset::resolve_write_path(args.config.as_deref())?;
        let preset_cfg = PresetConfig {
            layout: Some(layout),
            fps: Some(fps),
            max_width: Some(max_width),
            quality: Some(quality),
            bitrate_kbps: Some(bitrate_kbps),
            codec: Some(codec.as_name().to_string()),
            port: Some(port),
            tls: Some(tls),
            sources: specs.iter().map(PresetSource::from_source_spec).collect(),
        };
        preset::save_preset(&save_path, save_name, preset_cfg)?;
        println!("Saved preset '{save_name}' to {}", save_path.display());
    }

    let (hub, capture_handle, specs) = capture::start_session(specs, fps).await?;

    let (tx, _rx) = broadcast::channel::<Bytes>(8);
    let last_key_packet = Arc::new(RwLock::new(None));
    let force_keyframe = Arc::new(AtomicBool::new(false));
    let wake_pipeline = Arc::new(Notify::new());

    let enc_config = EncodeConfig {
        codec: codec.into(),
        max_width,
        jpeg_quality: quality.clamp(1, 100),
        fps: fps.max(1),
        bitrate_bps: bitrate_kbps * 1000,
    };

    let enc_tx = tx.clone();
    let enc_hub = hub.clone();
    let enc_last = last_key_packet.clone();
    let enc_force_kf = force_keyframe.clone();
    let enc_wake = wake_pipeline.clone();
    let encode_task = tokio::spawn(async move {
        run_pipeline(
            specs,
            layout,
            enc_config,
            enc_hub,
            enc_tx,
            enc_last,
            enc_force_kf,
            enc_wake,
        )
        .await
    });

    let shutdown_hub = hub.clone();
    let shutdown = async move {
        let _ = tokio::signal::ctrl_c().await;
        shutdown_hub.close_all();
    };

    let server_res = server::run_server(
        port,
        tls,
        tx,
        hub.clone(),
        last_key_packet,
        force_keyframe,
        wake_pipeline,
        shutdown,
    )
    .await;
    hub.close_all();
    let _ = capture_handle.stop();
    let _ = encode_task.await;
    server_res
}

fn build_source_specs(
    windows: Vec<String>,
    window_indices: Vec<usize>,
    monitors: Vec<usize>,
    crops: Vec<String>,
    explicit_sources: Vec<String>,
    portal: bool,
) -> Result<Vec<SourceSpec>> {
    let mut specs = Vec::new();
    let parsed_crops: Vec<CropRect> = crops
        .iter()
        .map(|s| s.parse::<CropRect>())
        .collect::<Result<Vec<_>>>()?;
    let mut crop_iter = parsed_crops.into_iter();

    if portal
        || (cfg!(target_os = "linux")
            && windows.is_empty()
            && window_indices.is_empty()
            && monitors.is_empty()
            && explicit_sources.is_empty())
    {
        if crop_iter.len() == 0 {
            specs.push(SourceSpec {
                target: CaptureTarget::Portal,
                crop: None,
            });
        } else {
            for c in crop_iter.by_ref() {
                specs.push(SourceSpec {
                    target: CaptureTarget::Portal,
                    crop: Some(c),
                });
            }
        }
        return Ok(specs);
    }

    for title in windows {
        specs.push(SourceSpec {
            target: CaptureTarget::WindowTitle(title),
            crop: crop_iter.next(),
        });
    }
    for idx in window_indices {
        specs.push(SourceSpec {
            target: CaptureTarget::WindowIndex(idx),
            crop: crop_iter.next(),
        });
    }
    for idx in monitors {
        specs.push(SourceSpec {
            target: CaptureTarget::MonitorIndex(idx),
            crop: crop_iter.next(),
        });
    }
    for raw in explicit_sources {
        specs.push(parse_source_spec(&raw)?);
    }

    if crop_iter.next().is_some() {
        bail!(
            "More `--crop` arguments were provided than sources; pass one `--crop` per source (or use `--source ...@x,y,w,h`)."
        );
    }

    if specs.is_empty() {
        bail!(
            "Specify at least one source (--window, --window-index, --monitor, --source, or --preset). Run `beamsen list` first."
        );
    }

    Ok(specs)
}

#[allow(clippy::too_many_arguments)]
async fn run_pipeline(
    specs: Vec<SourceSpec>,
    layout: LayoutMode,
    config: EncodeConfig,
    hub: Arc<FrameHub>,
    tx: broadcast::Sender<Bytes>,
    last_key_packet: Arc<RwLock<Option<Bytes>>>,
    force_keyframe: Arc<AtomicBool>,
    wake_pipeline: Arc<Notify>,
) -> Result<()> {
    let mut cached_frames: Vec<Option<RawFrame>> = vec![None; specs.len()];
    let mut compositor = Compositor::new(layout);
    let mut encoder = FrameEncoder::new(config)?;

    loop {
        let should_continue = tokio::select! {
            ok = hub.recv_updates(&mut cached_frames) => ok,
            () = wake_pipeline.notified() => !hub.is_closed(),
        };
        if !should_continue {
            break;
        }

        // Still drain/cache incoming frames, but skip compositing & encoding when nobody is watching.
        if tx.receiver_count() == 0 {
            continue;
        }

        let force = force_keyframe.swap(false, Ordering::SeqCst);
        if force {
            encoder.request_keyframe();
        }

        let packet_opt = tokio::task::block_in_place(|| -> Result<Option<Bytes>> {
            let Some(composed) =
                compositor.compose(&cached_frames, &specs, config.max_width)?
            else {
                return Ok(None);
            };
            encoder.encode_if_changed(composed, force)
        })?;

        if let Some(packet) = packet_opt {
            let kind = packet.first().copied().unwrap_or(0);
            if kind == PACKET_JPEG || kind == 0x01 {
                *last_key_packet.write().await = Some(packet.clone());
            }
            let _ = tx.send(packet);
        }
    }

    Ok(())
}
