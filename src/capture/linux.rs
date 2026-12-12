//! Linux capture backend via XDG Desktop Portal (`ashpd`) and PipeWire (`pipewire`).
//!
//! Works across Wayland compositors (GNOME, KDE, Hyprland, Sway) and portal-enabled X11 desktops.

use std::io::Cursor;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use ashpd::desktop::PersistMode;
use ashpd::desktop::screencast::{CursorMode, Screencast, SourceType};
use pipewire as pw;
use pw::spa;
use pw::spa::param::ParamType;
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Pod, Value};
use pw::stream::{StreamBox, StreamFlags, StreamState};
use tokio::sync::oneshot;

use super::{CaptureSourceInfo, CaptureTarget, FrameHub, RawFrame, SourceSink};
use crate::compose::SourceSpec;

pub struct LinuxCaptureHandle {
    quit_tx: pw::channel::Sender<()>,
    portal_close_tx: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl LinuxCaptureHandle {
    pub fn stop(mut self) -> Result<()> {
        let _ = self.quit_tx.send(());
        if let Some(tx) = self.portal_close_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        Ok(())
    }
}

pub fn list_sources() -> Result<Vec<CaptureSourceInfo>> {
    eprintln!(
        "Note: On Linux (Wayland), desktop security prevents listing other windows from CLI.\n\
         Run `beamsen share` (or `beamsen share --portal`) to pick one or more windows/screens\n\
         in the native desktop picker."
    );
    Ok(Vec::new())
}

pub async fn start_session(
    specs: Vec<SourceSpec>,
    max_fps: u32,
) -> Result<(Arc<FrameHub>, LinuxCaptureHandle, Vec<SourceSpec>)> {
    let proxy = Screencast::new()
        .await
        .context("Failed to connect to org.freedesktop.portal.ScreenCast (is xdg-desktop-portal running?)")?;
    let session = proxy
        .create_session()
        .await
        .context("Failed to create XDG ScreenCast session")?;

    let source_types = if specs
        .iter()
        .all(|s| matches!(s.target, CaptureTarget::MonitorIndex(_)))
    {
        SourceType::Monitor.into()
    } else if specs
        .iter()
        .all(|s| {
            matches!(
                s.target,
                CaptureTarget::WindowIndex(_)
                    | CaptureTarget::WindowTitle(_)
                    | CaptureTarget::WindowHandle(_)
            )
        })
    {
        SourceType::Window.into()
    } else {
        SourceType::Monitor | SourceType::Window
    };

    println!("Opening desktop picker — select one or more windows/monitors to beam...");

    proxy
        .select_sources(
            &session,
            CursorMode::Embedded,
            source_types,
            true,
            None,
            PersistMode::DoNot,
        )
        .await
        .context("Failed to configure portal source selection")?;

    let response = proxy
        .start(&session, None)
        .await
        .context("Failed to start portal screencast")?
        .response()
        .context("Portal screencast selection was canceled or denied")?;

    let streams = response.streams();
    if streams.is_empty() {
        bail!("No streams were selected in the desktop picker.");
    }

    let node_ids: Vec<u32> = streams.iter().map(|s| s.pipe_wire_node_id()).collect();
    let pw_fd = proxy
        .open_pipe_wire_remote(&session)
        .await
        .context("Failed to open PipeWire remote file descriptor from portal")?;

    let mut resolved_specs = Vec::with_capacity(node_ids.len());
    for (i, node_id) in node_ids.iter().enumerate() {
        let crop = specs.get(i).and_then(|s| s.crop);
        println!("Capturing PipeWire stream #{}: node_id={node_id}", i + 1);
        resolved_specs.push(SourceSpec {
            target: CaptureTarget::Portal,
            crop,
        });
    }

    let hub = FrameHub::new(node_ids.len());
    let (quit_tx, quit_rx) = pw::channel::channel();

    let thread_hub = Arc::clone(&hub);
    let thread = thread::spawn(move || {
        if let Err(err) = run_pipewire_loop(pw_fd, &node_ids, max_fps, thread_hub.clone(), quit_rx) {
            eprintln!("PipeWire capture error: {err:#}");
        }
        thread_hub.close_all();
    });

    // Keep the D-Bus proxy & portal session alive until capture stops.
    let (portal_close_tx, portal_close_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _keep_proxy = proxy;
        let _ = portal_close_rx.await;
        let _ = session.close().await;
    });

    let handle = LinuxCaptureHandle {
        quit_tx,
        portal_close_tx: Some(portal_close_tx),
        thread: Some(thread),
    };

    Ok((hub, handle, resolved_specs))
}

struct StreamStateData {
    sink: SourceSink,
    min_interval: Duration,
    start: Instant,
    last_sent: Option<Instant>,
    sent_initial: bool,
    format: Option<VideoInfoRaw>,
}

fn run_pipewire_loop(
    fd: OwnedFd,
    node_ids: &[u32],
    max_fps: u32,
    hub: Arc<FrameHub>,
    quit_rx: pw::channel::Receiver<()>,
) -> Result<()> {
    pw::init();

    let mainloop =
        pw::main_loop::MainLoopRc::new(None).context("Failed to create PipeWire MainLoop")?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None)
        .context("Failed to create PipeWire Context")?;
    let core = context
        .connect_fd(fd, None)
        .context("Failed to connect to portal PipeWire fd")?;

    let mainloop_quit = mainloop.clone();
    let _quit_guard = quit_rx.attach(mainloop.loop_(), move |_| {
        mainloop_quit.quit();
    });

    let min_interval = Duration::from_secs_f64(1.0 / f64::from(max_fps.max(1)));
    let format_bytes = build_format_pod()?;
    let format_pod = Pod::from_bytes(&format_bytes).context("Failed to parse format Pod")?;

    let mut _streams = Vec::with_capacity(node_ids.len());
    let mut _listeners = Vec::with_capacity(node_ids.len());

    for (idx, &node_id) in node_ids.iter().enumerate() {
        let stream = StreamBox::new(
            &core,
            &format!("beamsen-capture-{idx}"),
            pw::properties::properties! {
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::MEDIA_ROLE => "Screen",
            },
        )
        .context("Failed to create PipeWire stream")?;

        let user_data = StreamStateData {
            sink: hub.sink(idx),
            min_interval: min_interval.mul_f64(0.85),
            start: Instant::now(),
            last_sent: None,
            sent_initial: false,
            format: None,
        };

        let listener = stream
            .add_local_listener_with_user_data(user_data)
            .state_changed(|_, data, _old, new| {
                if matches!(new, StreamState::Error(_) | StreamState::Unconnected) {
                    data.sink.close();
                }
            })
            .param_changed(|_, data, id, param| {
                if id != ParamType::Format.as_raw() {
                    return;
                }
                let Some(pod) = param else { return };
                let mut info = VideoInfoRaw::default();
                if info.parse(pod).is_ok() {
                    data.format = Some(info);
                }
            })
            .process(|stream, data| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                if data.sent_initial && !data.sink.has_viewers() {
                    return;
                }
                let now = Instant::now();
                if let Some(last) = data.last_sent
                    && now.duration_since(last) < data.min_interval
                {
                    return;
                }
                let Some(info) = data.format else {
                    return;
                };

                let width = info.size().width;
                let height = info.size().height;
                if width == 0 || height == 0 {
                    return;
                }

                let datas = buffer.datas_mut();
                if datas.is_empty() {
                    return;
                }
                let spa_data = &mut datas[0];
                let (offset, size, stride) = {
                    let chunk = spa_data.chunk();
                    (
                        chunk.offset() as usize,
                        chunk.size() as usize,
                        (chunk.stride().max(0) as usize).max(width as usize * 4),
                    )
                };

                let Some(raw) = spa_data.data() else {
                    return;
                };
                if offset + size > raw.len() || size == 0 {
                    return;
                }
                let src = &raw[offset..offset + size];
                if src.len() < (height as usize - 1) * stride + width as usize * 4 {
                    return;
                }

                let is_rgba = matches!(info.format(), VideoFormat::RGBA | VideoFormat::RGBx);
                let mut bgra = data.sink.take_buffer();
                pack_to_bgra(src, width, height, stride, is_rgba, &mut bgra);

                data.sink.push(RawFrame {
                    width,
                    height,
                    timestamp_us: data.start.elapsed().as_micros() as u64,
                    bgra,
                    already_cropped: false,
                });
                data.last_sent = Some(now);
                data.sent_initial = true;
            })
            .register()
            .context("Failed to register PipeWire stream listener")?;

        let mut params = [format_pod];
        stream
            .connect(
                pw::spa::utils::Direction::Input,
                Some(node_id),
                StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
                &mut params,
            )
            .with_context(|| format!("Failed to connect PipeWire stream to node {node_id}"))?;

        _streams.push(stream);
        _listeners.push(listener);
    }

    mainloop.run();
    Ok(())
}

fn build_format_pod() -> Result<Vec<u8>> {
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        spa::pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRA,
            VideoFormat::BGRA,
            VideoFormat::BGRx,
            VideoFormat::RGBA,
            VideoFormat::RGBx
        ),
    );

    let (cursor, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .map_err(|e| anyhow::anyhow!("Failed to serialize PipeWire format pod: {e:?}"))?;
    Ok(cursor.into_inner())
}

fn pack_to_bgra(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    swap_rb: bool,
    dst: &mut Vec<u8>,
) {
    let row_bytes = width as usize * 4;
    dst.resize(row_bytes * height as usize, 0);

    for y in 0..height as usize {
        let src_row = &src[y * stride..y * stride + row_bytes];
        let dst_row = &mut dst[y * row_bytes..(y + 1) * row_bytes];
        if swap_rb {
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        } else {
            dst_row.copy_from_slice(src_row);
        }
    }
}
