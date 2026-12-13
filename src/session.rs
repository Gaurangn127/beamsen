//! Shared live-streaming session orchestrator used by both CLI and desktop GUI.

use std::sync::Arc;

use anyhow::Result;
use axum::body::Bytes;
use tokio::sync::{Notify, broadcast};

use crate::capture::{self, CaptureHandle, FrameHub, RawFrame};
use crate::compose::{Compositor, LayoutMode, SourceSpec};
use crate::encode::{EncodeConfig, FrameEncoder};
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
    #[cfg(target_os = "windows")]
    parked: Vec<crate::occlusion::ParkedWindow>,
    capture_handle: Option<CaptureHandle>,
    encode_task: Option<tokio::task::JoinHandle<Result<()>>>,
    server_task: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl Drop for RunningSession {
    fn drop(&mut self) {
        self.hub.close_all();
        if let Some(handle) = self.capture_handle.take() {
            let _ = handle.stop();
        }
    }
}

impl RunningSession {
    /// Start capturing, encoding, and serving immediately.
    pub async fn start(config: StreamConfig) -> Result<Self> {
        let server = server::StreamServer::bind(config.port, config.tls).await?;
        let (hub, capture_handle, specs) =
            capture::start_session(config.specs, config.encode.fps).await?;
        let (tx, _) = broadcast::channel::<Bytes>(8);
        let keyframe = Arc::new(Notify::new());
        let local_url = server.local_url.clone();
        let lan_url = server.lan_url.clone();
        let encode_task = tokio::spawn(run_pipeline(
            specs,
            config.layout,
            config.encode,
            hub.clone(),
            tx.clone(),
            keyframe.clone(),
        ));
        let server_task = tokio::spawn(server.run(tx, hub.clone(), keyframe, config.print_banner));
        Ok(Self {
            local_url,
            lan_url,
            tls: config.tls,
            hub,
            #[cfg(target_os = "windows")]
            parked: Vec::new(),
            capture_handle: Some(capture_handle),
            encode_task: Some(encode_task),
            server_task: Some(server_task),
        })
    }

    #[cfg(target_os = "windows")]
    pub fn keep_visible(&mut self, index: usize, enabled: bool) -> Result<()> {
        let id = self
            .capture_handle
            .as_ref()
            .and_then(|h| h.window(index))
            .ok_or_else(|| anyhow::anyhow!("Select a running window source"))?;
        if let Some(found) = self.parked.iter().position(|p| p.id == id) {
            if !enabled {
                self.parked[found].restore()?;
                self.parked.remove(found);
            }
        } else if enabled {
            let slot = (0..4)
                .find(|i| !self.parked.iter().any(|p| p.slot == *i))
                .ok_or_else(|| anyhow::anyhow!("All four screen corners are in use"))?;
            self.parked
                .push(crate::occlusion::ParkedWindow::park(id, slot)?);
        }
        Ok(())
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
        self.hub.close_all();

        #[cfg(target_os = "windows")]
        let restore_res = {
            let mut result = Ok(());
            for mut window in self.parked.drain(..) {
                result = result.and(window.restore());
            }
            result
        };
        let capture_res = self
            .capture_handle
            .take()
            .map(CaptureHandle::stop)
            .transpose();
        let srv_res = match self.server_task.take() {
            Some(task) => task
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("Server panicked: {e}"))),
            None => Ok(()),
        };
        let enc_res = match self.encode_task.take() {
            Some(task) => task
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("Encoder panicked: {e}"))),
            None => Ok(()),
        };

        srv_res?;
        enc_res?;
        #[cfg(target_os = "windows")]
        restore_res?;
        capture_res?;
        Ok(())
    }

    /// Wait for the session to terminate on its own (or on `ctrl_c` signal) and clean up.
    pub async fn wait_with_ctrl_c(mut self) -> Result<()> {
        let result = tokio::select! {
            signal = tokio::signal::ctrl_c() => signal.map_err(anyhow::Error::from),
            result = self.server_task.as_mut().unwrap() => {
                self.server_task.take();
                result.unwrap_or_else(|e| Err(anyhow::anyhow!("Server panicked: {e}")))
            }
            result = self.encode_task.as_mut().unwrap() => {
                self.encode_task.take();
                result.unwrap_or_else(|e| Err(anyhow::anyhow!("Encoder panicked: {e}")))
            }
        };
        result.and(self.stop().await)
    }
}

async fn run_pipeline(
    specs: Vec<SourceSpec>,
    layout: LayoutMode,
    config: EncodeConfig,
    hub: Arc<FrameHub>,
    tx: broadcast::Sender<Bytes>,
    keyframe: Arc<Notify>,
) -> Result<()> {
    let mut cached_frames: Vec<Option<RawFrame>> = vec![None; specs.len()];
    let mut compositor = Compositor::new(layout);
    let mut encoder = FrameEncoder::new(config)?;

    loop {
        let force = tokio::select! {
            ok = hub.recv_updates(&mut cached_frames) => {
                if !ok { break; }
                false
            },
            () = keyframe.notified() => true,
        };
        if hub.is_closed() {
            break;
        }
        if tx.receiver_count() == 0 {
            continue;
        }

        let packet_opt = tokio::task::block_in_place(|| -> Result<Option<Bytes>> {
            let Some(composed) = compositor.compose(&cached_frames, &specs, config.max_width)?
            else {
                return Ok(None);
            };
            encoder.encode_if_changed(composed, force)
        })?;

        if let Some(packet) = packet_opt {
            let _ = tx.send(packet);
        }
    }

    Ok(())
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use crate::capture::CaptureTarget;
    use crate::encode::{CodecKind, PACKET_H264_KEY};

    #[tokio::test]
    async fn cli_reports_encoder_failure_and_joins_server() {
        let hub = FrameHub::new(1);
        let server_hub = hub.clone();
        let session = RunningSession {
            local_url: String::new(),
            lan_url: String::new(),
            tls: false,
            hub: hub.clone(),
            parked: Vec::new(),
            capture_handle: None,
            encode_task: Some(tokio::spawn(async { anyhow::bail!("encoding failed") })),
            server_task: Some(tokio::spawn(async move {
                server_hub.closed().await;
                Ok(())
            })),
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            session.wait_with_ctrl_c(),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap_err().to_string(), "encoding failed");
        assert!(hub.is_closed());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn static_h264_rejoins_with_self_contained_frame() {
        let hub = FrameHub::new(1);
        let sink = hub.sink(0);
        let (tx, mut rx) = broadcast::channel(8);
        let keyframe = Arc::new(Notify::new());
        let task = tokio::spawn(run_pipeline(
            vec![SourceSpec {
                target: CaptureTarget::MonitorIndex(1),
                crop: None,
            }],
            LayoutMode::Stack,
            EncodeConfig {
                codec: CodecKind::H264,
                max_width: 320,
                jpeg_quality: 70,
                fps: 30,
                bitrate_bps: 800_000,
            },
            hub.clone(),
            tx,
            keyframe.clone(),
        ));
        sink.push(RawFrame {
            width: 320,
            height: 240,
            timestamp_us: 100,
            bgra: vec![127; 320 * 240 * 4],
            already_cropped: false,
        });
        let read = async {
            assert_eq!(rx.recv().await.unwrap()[0], PACKET_H264_KEY);
            keyframe.notify_one();
            let packet = rx.recv().await.unwrap();
            assert_eq!(packet[0], PACKET_H264_KEY);
            for kind in [7, 8, 5] {
                assert!(
                    packet[17..]
                        .windows(4)
                        .any(|p| p[..3] == [0, 0, 1] && p[3] & 31 == kind)
                );
            }
            sink.close();
            task.await.unwrap().unwrap();
        };
        tokio::time::timeout(std::time::Duration::from_secs(12), read)
            .await
            .unwrap();
    }
}
