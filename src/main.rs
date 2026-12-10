//! beamsen — beam a screen, window, or multi-window composite live to another device over LAN.

mod capture;
mod compose;
mod encode;
mod server;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use tokio::sync::{Notify, RwLock, broadcast};

use crate::capture::{CaptureTarget, FrameHub, RawFrame, SourceKind};
use crate::compose::{Compositor, CropRect, LayoutMode, SourceSpec, parse_source_spec};
use crate::encode::{CodecKind, EncodeConfig, FrameEncoder, PACKET_JPEG};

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
    Share {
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

        /// Layout when sharing multiple sources.
        #[arg(long, value_enum, default_value_t = LayoutMode::Stack)]
        layout: LayoutMode,

        /// Maximum capture/encode FPS (lower saves CPU/battery for chat/docs).
        #[arg(long, default_value_t = 15)]
        fps: u32,

        /// Maximum output width in pixels (0 = native resolution for single uncropped source).
        #[arg(long, default_value_t = 1280)]
        max_width: u32,

        /// JPEG quality (1-100) when using jpeg codec.
        #[arg(long, default_value_t = 75)]
        quality: u8,

        /// Target bitrate in kbps when using h264 codec.
        #[arg(long, default_value_t = 2000)]
        bitrate_kbps: u32,

        /// Video codec to stream.
        #[arg(long, value_enum, default_value_t = CliCodec::Jpeg)]
        codec: CliCodec,

        /// Local HTTP/WebSocket port.
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum CliCodec {
    Jpeg,
    #[cfg(feature = "h264")]
    H264,
}

impl From<CliCodec> for CodecKind {
    fn from(value: CliCodec) -> Self {
        match value {
            CliCodec::Jpeg => CodecKind::Jpeg,
            #[cfg(feature = "h264")]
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
            println!("  beamsen share --source \"window:Meet@0,0,100%,60%\" --source \"window:Discord@72%,0,28%,100%\"");
        }
        Command::Share {
            window,
            window_index,
            monitor,
            crop,
            source,
            portal,
            layout,
            fps,
            max_width,
            quality,
            bitrate_kbps,
            codec,
            port,
        } => {
            let specs = build_source_specs(window, window_index, monitor, crop, source, portal)?;

            let (hub, capture_handle, specs) = capture::start_session(specs, fps).await?;

            let (tx, _rx) = broadcast::channel::<Arc<Vec<u8>>>(8);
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
                tx,
                last_key_packet,
                force_keyframe,
                wake_pipeline,
                shutdown,
            )
            .await;
            hub.close_all();
            let _ = capture_handle.stop();
            let _ = encode_task.await;
            server_res?;
        }
    }

    Ok(())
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

    if portal || (cfg!(target_os = "linux")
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
        bail!("More `--crop` arguments were provided than sources; pass one `--crop` per source (or use `--source ...@x,y,w,h`).");
    }

    if specs.is_empty() {
        bail!(
            "Specify at least one source (--window, --window-index, --monitor, or --source). Run `beamsen list` first."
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
    tx: broadcast::Sender<Arc<Vec<u8>>>,
    last_key_packet: Arc<RwLock<Option<Arc<Vec<u8>>>>>,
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

        let packet_opt = tokio::task::block_in_place(|| -> Result<Option<Vec<u8>>> {
            let Some(composed) =
                compositor.compose(&cached_frames, &specs, config.max_width)?
            else {
                return Ok(None);
            };
            encoder.encode_if_changed(composed, force)
        })?;

        if let Some(packet) = packet_opt {
            let kind = packet.first().copied().unwrap_or(0);
            let shared = Arc::new(packet);
            if kind == PACKET_JPEG || kind == 0x01 {
                *last_key_packet.write().await = Some(Arc::clone(&shared));
            }
            let _ = tx.send(shared);
        }
    }

    Ok(())
}
