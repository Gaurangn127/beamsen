//! beamsen — beam a screen or window live to another device over LAN.

mod capture;
mod encode;
mod server;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use tokio::sync::broadcast;

use crate::capture::{CaptureTarget, LatestFrameSlot, SourceKind};
use crate::encode::{CodecKind, EncodeConfig, FrameEncoder};

#[derive(Parser)]
#[command(name = "beamsen", version, about = "Beam a screen or window live to other devices")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List capturable monitors and application windows.
    List,
    /// Start streaming a monitor or window over HTTP/WebSocket.
    Share {
        /// Window title substring (case-insensitive) to capture.
        #[arg(long, conflicts_with_all = ["window_index", "monitor"])]
        window: Option<String>,

        /// 1-based window index from `beamsen list`.
        #[arg(long, conflicts_with_all = ["window", "monitor"])]
        window_index: Option<usize>,

        /// 1-based monitor index from `beamsen list`.
        #[arg(long, conflicts_with_all = ["window", "window_index"])]
        monitor: Option<usize>,

        /// Maximum capture/encode FPS (lower saves CPU/battery for chat/docs).
        #[arg(long, default_value_t = 15)]
        fps: u32,

        /// Maximum output width in pixels (0 = native resolution).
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
            println!("\nExample: beamsen share --window \"Discord\"");
        }
        Command::Share {
            window,
            window_index,
            monitor,
            fps,
            max_width,
            quality,
            bitrate_kbps,
            codec,
            port,
        } => {
            let target = if let Some(title) = window {
                CaptureTarget::WindowTitle(title)
            } else if let Some(idx) = window_index {
                CaptureTarget::WindowIndex(idx)
            } else if let Some(idx) = monitor {
                CaptureTarget::MonitorIndex(idx)
            } else {
                bail!("Specify --window <TITLE>, --window-index <N>, or --monitor <N> (run `beamsen list` first).");
            };

            let slot = LatestFrameSlot::new();
            let capture_handle = capture::start_capture(target, fps, slot.clone())?;

            let (tx, _rx) = broadcast::channel::<Arc<Vec<u8>>>(8);
            let force_keyframe = Arc::new(AtomicBool::new(false));

            let enc_config = EncodeConfig {
                codec: codec.into(),
                max_width,
                jpeg_quality: quality.clamp(1, 100),
                fps: fps.max(1),
                bitrate_bps: bitrate_kbps * 1000,
            };

            let enc_tx = tx.clone();
            let enc_slot = slot.clone();
            let enc_force_kf = force_keyframe.clone();
            let encode_task = tokio::spawn(async move {
                run_encoder_loop(enc_config, enc_slot, enc_tx, enc_force_kf).await
            });

            let shutdown_slot = slot.clone();
            let shutdown = async move {
                let _ = tokio::signal::ctrl_c().await;
                shutdown_slot.close();
            };

            let server_res = server::run_server(port, tx, force_keyframe, shutdown).await;
            slot.close();
            let _ = capture_handle.stop();
            let _ = encode_task.await;
            server_res?;
        }
    }

    Ok(())
}

async fn run_encoder_loop(
    config: EncodeConfig,
    slot: Arc<LatestFrameSlot>,
    tx: broadcast::Sender<Arc<Vec<u8>>>,
    force_keyframe: Arc<AtomicBool>,
) -> Result<()> {
    let mut encoder = FrameEncoder::new(config)?;

    while let Some(frame) = slot.recv().await {
        // Skip encoding entirely when no viewer is connected to keep CPU at ~0%.
        if tx.receiver_count() == 0 {
            continue;
        }
        if force_keyframe.swap(false, Ordering::SeqCst) {
            encoder.request_keyframe();
        }
        let packet = tokio::task::block_in_place(|| encoder.encode_packet(&frame))?;
        let _ = tx.send(Arc::new(packet));
    }

    Ok(())
}
