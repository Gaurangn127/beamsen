//! Cross-platform capture abstraction and multi-source latest-frame hub.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use anyhow::Result;
use tokio::sync::Notify;

use crate::compose::SourceSpec;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

/// Kind of capturable desktop source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Window,
    Monitor,
}

/// Human-readable metadata for a capturable window or monitor.
#[derive(Debug, Clone)]
pub struct CaptureSourceInfo {
    pub index: usize,
    pub kind: SourceKind,
    pub title: String,
    pub detail: String,
}

/// Target to capture.
#[derive(Debug, Clone)]
pub enum CaptureTarget {
    /// Window matched by 1-based index from `list_sources` (among windows).
    WindowIndex(usize),
    /// First visible window whose title/process matches this substring (case-insensitive).
    WindowTitle(String),
    /// Monitor matched by 1-based index.
    MonitorIndex(usize),
    /// Interactive desktop portal picker (Linux Wayland/X11).
    Portal,
}

/// A raw BGRA8 captured frame.
#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
    pub bgra: Vec<u8>,
}

/// Shared multi-source mailbox: each capture source overwrites only its own slot,
/// bounding memory to at most one pending frame per source and waking the compositor on updates.
pub struct FrameHub {
    slots: Vec<Mutex<Option<RawFrame>>>,
    notify: Notify,
    total_sources: usize,
    closed_sources: AtomicUsize,
    force_closed: AtomicBool,
}

impl FrameHub {
    pub fn new(total_sources: usize) -> Arc<Self> {
        let slots = (0..total_sources).map(|_| Mutex::new(None)).collect();
        Arc::new(Self {
            slots,
            notify: Notify::new(),
            total_sources,
            closed_sources: AtomicUsize::new(0),
            force_closed: AtomicBool::new(false),
        })
    }

    pub fn sink(self: &Arc<Self>, index: usize) -> SourceSink {
        SourceSink {
            hub: Arc::clone(self),
            index,
            closed: AtomicBool::new(false),
        }
    }

    pub fn close_all(&self) {
        self.force_closed.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_closed(&self) -> bool {
        self.force_closed.load(Ordering::SeqCst)
            || (self.total_sources > 0
                && self.closed_sources.load(Ordering::SeqCst) >= self.total_sources)
    }

    /// Wait until at least one slot has a new frame (or all sources close),
    /// then drain all newly arrived frames into `cached`. Returns `false` once closed.
    pub async fn recv_updates(&self, cached: &mut [Option<RawFrame>]) -> bool {
        loop {
            let notified = self.notify.notified();
            let mut got_any = false;
            for (i, slot) in self.slots.iter().enumerate() {
                if let Ok(mut guard) = slot.lock()
                    && let Some(frame) = guard.take()
                {
                    cached[i] = Some(frame);
                    got_any = true;
                }
            }
            if got_any {
                return true;
            }
            if self.is_closed() {
                return false;
            }
            notified.await;
        }
    }
}

/// Per-source handle for pushing frames into a [`FrameHub`].
pub struct SourceSink {
    hub: Arc<FrameHub>,
    index: usize,
    closed: AtomicBool,
}

impl SourceSink {
    pub fn push(&self, frame: RawFrame) {
        if let Some(slot) = self.hub.slots.get(self.index)
            && let Ok(mut guard) = slot.lock()
        {
            *guard = Some(frame);
        }
        self.hub.notify.notify_one();
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            self.hub.closed_sources.fetch_add(1, Ordering::SeqCst);
            self.hub.notify.notify_waiters();
        }
    }
}

/// Handle controlling one or more active OS capture sessions.
pub struct CaptureHandle {
    #[cfg(target_os = "windows")]
    inner: Vec<windows::WindowsCaptureHandle>,
    #[cfg(target_os = "linux")]
    inner: Option<linux::LinuxCaptureHandle>,
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    inner: (),
}

impl CaptureHandle {
    /// Stop all capture sessions gracefully.
    pub fn stop(mut self) -> Result<()> {
        #[cfg(target_os = "windows")]
        for handle in self.inner.drain(..) {
            handle.stop()?;
        }
        #[cfg(target_os = "linux")]
        if let Some(handle) = self.inner.take() {
            handle.stop()?;
        }
        Ok(())
    }
}

/// Enumerate capturable monitors and top-level windows.
pub fn list_sources() -> Result<Vec<CaptureSourceInfo>> {
    #[cfg(target_os = "windows")]
    {
        windows::list_sources()
    }
    #[cfg(target_os = "linux")]
    {
        linux::list_sources()
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        anyhow::bail!("Capture is not implemented for this operating system yet.")
    }
}

/// Start a capture session for the requested specs, returning the shared `FrameHub`,
/// `CaptureHandle`, and the resolved `SourceSpec` list (which on Linux reflects the
/// streams chosen in the desktop portal picker).
pub async fn start_session(
    specs: Vec<SourceSpec>,
    max_fps: u32,
) -> Result<(Arc<FrameHub>, CaptureHandle, Vec<SourceSpec>)> {
    #[cfg(target_os = "windows")]
    {
        let hub = FrameHub::new(specs.len());
        let mut handles = Vec::with_capacity(specs.len());
        for (i, spec) in specs.iter().enumerate() {
            let sink = hub.sink(i);
            match windows::start_capture(spec.target.clone(), max_fps, sink) {
                Ok(h) => handles.push(h),
                Err(err) => {
                    for started in handles {
                        let _ = started.stop();
                    }
                    return Err(err);
                }
            }
        }
        Ok((hub, CaptureHandle { inner: handles }, specs))
    }
    #[cfg(target_os = "linux")]
    {
        let (hub, handle, resolved_specs) = linux::start_session(specs, max_fps).await?;
        Ok((
            hub,
            CaptureHandle {
                inner: Some(handle),
            },
            resolved_specs,
        ))
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (specs, max_fps);
        anyhow::bail!("Capture is not implemented for this operating system yet.")
    }
}
