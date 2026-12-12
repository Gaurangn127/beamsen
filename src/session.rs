//! Shared live-streaming session orchestrator used by both CLI and desktop GUI.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Result;
use axum::body::Bytes;
use tokio::sync::{Notify, RwLock, broadcast, oneshot};

use crate::capture::{self, CaptureHandle, FrameHub, RawFrame};
use crate::compose::{Compositor, LayoutMode, SourceSpec};
use crate::encode::{EncodeConfig, FrameEncoder, PACKET_JPEG};
use crate::server;

/// Complete configuration required to run a streaming session.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub specs: Vec<SourceSpec>,
    pub layout: LayoutMode,
    pub encode: EncodeConfig,
    pub port: u16,
    pub tls: bool,
    pub print_banner: bool,
}

/// Active capture + compose/encode + HTTP/HTTPS WebSocket server handle.
pub struct RunningSession {
    pub local_url: String,
    pub lan_url: String,
    pub tls: bool,
    pub hub: Arc<FrameHub>,
    stop_tx: Option<oneshot::Sender<()>>,
    capture_handle: Option<CaptureHandle>,
    encode_task: Option<tokio::task::JoinHandle<Result<()>>>,
    server_task: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl Drop for RunningSession {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        self.hub.close_all();
        if let Some(handle) = self.capture_handle.take() {
            let _ = handle.stop();
        }
    }
}

impl RunningSession {
    /// Start capturing, encoding, and serving immediately.
    pub async fn start(config: StreamConfig) -> Result<Self> {
        let (hub, capture_handle, specs) = capture::start_session(config.specs, config.encode.fps).await?;

        let (tx, _rx) = broadcast::channel::<Bytes>(8);
        let last_key_packet = Arc::new(RwLock::new(None));
        let force_keyframe = Arc::new(AtomicBool::new(false));
        let wake_pipeline = Arc::new(Notify::new());

        let enc_tx = tx.clone();
        let enc_hub = hub.clone();
        let enc_last = last_key_packet.clone();
        let enc_force_kf = force_keyframe.clone();
        let enc_wake = wake_pipeline.clone();
        let layout = config.layout;
        let enc_config = config.encode;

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

        let (_lan_ip, local_url, lan_url) = server::stream_urls(config.port, config.tls);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let srv_hub = hub.clone();
        let srv_port = config.port;
        let srv_tls = config.tls;
        let srv_banner = config.print_banner;
        let server_task = tokio::spawn(async move {
            let shutdown_hub = srv_hub.clone();
            let shutdown = async move {
                let _ = stop_rx.await;
                shutdown_hub.close_all();
            };
            server::run_server(
                srv_port,
                srv_tls,
                srv_banner,
                tx,
                srv_hub,
                last_key_packet,
                force_keyframe,
                wake_pipeline,
                shutdown,
            )
            .await
        });

        Ok(Self {
            local_url,
            lan_url,
            tls: config.tls,
            hub,
            stop_tx: Some(stop_tx),
            capture_handle: Some(capture_handle),
            encode_task: Some(encode_task),
            server_task: Some(server_task),
        })
    }

    pub fn viewer_count(&self) -> usize {
        self.hub.viewer_count()
    }

    pub fn is_finished(&self) -> bool {
        self.server_task.as_ref().is_some_and(|t| t.is_finished())
            || self.encode_task.as_ref().is_some_and(|t| t.is_finished())
    }

    /// Trigger graceful shutdown and wait until capture, pipeline, and server stop.
    pub async fn stop(&mut self) -> Result<()> {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        self.hub.close_all();

        if let Some(handle) = self.capture_handle.take() {
            let _ = handle.stop();
        }
        let srv_res = match self.server_task.take() {
            Some(task) => task.await.unwrap_or_else(|e| Err(anyhow::anyhow!("Server panicked: {e}"))),
            None => Ok(()),
        };
        let enc_res = match self.encode_task.take() {
            Some(task) => task.await.unwrap_or_else(|e| Err(anyhow::anyhow!("Encoder panicked: {e}"))),
            None => Ok(()),
        };

        srv_res?;
        enc_res
    }

    /// Wait for the session to terminate on its own (or on `ctrl_c` signal) and clean up.
    pub async fn wait_with_ctrl_c(mut self) -> Result<()> {
        let mut srv_task = self.server_task.take();
        let enc_task = self.encode_task.take();

        let srv_res = tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                if let Some(tx) = self.stop_tx.take() {
                    let _ = tx.send(());
                }
                self.hub.close_all();
                if let Some(handle) = self.capture_handle.take() {
                    let _ = handle.stop();
                }
                match srv_task.take() {
                    Some(task) => task
                        .await
                        .unwrap_or_else(|e| Err(anyhow::anyhow!("Server panicked: {e}"))),
                    None => Ok(()),
                }
            }
            res = async {
                match &mut srv_task {
                    Some(task) => task
                        .await
                        .unwrap_or_else(|e| Err(anyhow::anyhow!("Server panicked: {e}"))),
                    None => Ok(()),
                }
            } => {
                let _ = srv_task.take();
                res
            }
        };

        self.hub.close_all();
        if let Some(handle) = self.capture_handle.take() {
            let _ = handle.stop();
        }
        if let Some(task) = enc_task {
            let _ = task.await;
        }
        srv_res
    }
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
            let Some(composed) = compositor.compose(&cached_frames, &specs, config.max_width)?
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
