//! Cross-platform capture abstraction, buffer pool, and multi-source latest-frame hub.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use anyhow::Result;
use tokio::sync::{Notify, watch};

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
    /// Stable OS handle for the window (Windows `HWND` cast to `isize`), if available.
    pub native_id: Option<isize>,
}

/// Target to capture.
#[derive(Debug, Clone)]
pub enum CaptureTarget {
    /// Exact OS window handle (`HWND` on Windows) — immune to Z-order changes.
    WindowHandle(isize),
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
    /// True when the OS capture backend already applied the source's crop on GPU.
    pub already_cropped: bool,
}

/// Shared multi-source mailbox with a small reusable buffer pool and viewer counter.
pub struct FrameHub {
    slots: Vec<Mutex<Option<RawFrame>>>,
    pool: Mutex<Vec<Vec<u8>>>,
    max_pool_size: usize,
    notify: Notify,
    total_sources: usize,
    closed_sources: AtomicUsize,
    closed: watch::Sender<bool>,
    active_viewers: AtomicUsize,
}

impl FrameHub {
    pub fn new(total_sources: usize) -> Arc<Self> {
        let slots = (0..total_sources).map(|_| Mutex::new(None)).collect();
        let max_pool_size = (total_sources * 2 + 2).max(4);
        Arc::new(Self {
            slots,
            pool: Mutex::new(Vec::with_capacity(max_pool_size)),
            max_pool_size,
            notify: Notify::new(),
            total_sources,
            closed_sources: AtomicUsize::new(0),
            closed: watch::Sender::new(false),
            active_viewers: AtomicUsize::new(0),
        })
    }

    pub fn sink(self: &Arc<Self>, index: usize) -> SourceSink {
        SourceSink {
            hub: Arc::clone(self),
            index,
            closed: AtomicBool::new(false),
        }
    }

    pub fn viewer_guard(self: &Arc<Self>) -> ViewerGuard {
        self.active_viewers.fetch_add(1, Ordering::SeqCst);
        self.notify.notify_one();
        ViewerGuard {
            hub: Arc::clone(self),
        }
    }

    pub fn has_viewers(&self) -> bool {
        self.active_viewers.load(Ordering::Relaxed) > 0
    }

    pub fn viewer_count(&self) -> usize {
        self.active_viewers.load(Ordering::Relaxed)
    }

    pub fn recycle(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 {
            return;
        }
        buf.clear();
        if let Ok(mut pool) = self.pool.lock()
            && pool.len() < self.max_pool_size
        {
            pool.push(buf);
        }
    }

    pub fn take_buffer(&self) -> Vec<u8> {
        if let Ok(mut pool) = self.pool.lock()
            && let Some(buf) = pool.pop()
        {
            return buf;
        }
        Vec::new()
    }

    pub fn close_all(&self) {
        self.closed.send_replace(true);
        self.notify.notify_waiters();
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub async fn closed(&self) {
        let _ = self.closed.subscribe().wait_for(|closed| *closed).await;
    }

    /// Wait until at least one slot has a new frame (or all sources close),
    /// then drain all newly arrived frames into `cached`. Returns `false` once closed.
    pub async fn recv_updates(&self, cached: &mut [Option<RawFrame>]) -> bool {
        loop {
            let notified = self.notify.notified();
            if self.is_closed() {
                return false;
            }
            let mut got_any = false;
            for (i, slot) in self.slots.iter().enumerate() {
                if let Ok(mut guard) = slot.lock()
                    && let Some(frame) = guard.take()
                {
                    if let Some(old) = cached[i].replace(frame) {
                        self.recycle(old.bgra);
                    }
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

/// RAII guard tracking an active WebSocket viewer on [`FrameHub`].
pub struct ViewerGuard {
    hub: Arc<FrameHub>,
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.hub.active_viewers.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Per-source handle for pushing frames into a [`FrameHub`].
pub struct SourceSink {
    hub: Arc<FrameHub>,
    index: usize,
    closed: AtomicBool,
}

impl SourceSink {
    pub fn has_viewers(&self) -> bool {
        self.hub.has_viewers()
    }

    pub fn take_buffer(&self) -> Vec<u8> {
        self.hub.take_buffer()
    }

    pub fn push(&self, frame: RawFrame) {
        let displaced = if let Some(slot) = self.hub.slots.get(self.index)
            && let Ok(mut guard) = slot.lock()
        {
            guard.replace(frame)
        } else {
            None
        };
        if let Some(old) = displaced {
            self.hub.recycle(old.bgra);
        }
        self.hub.notify.notify_one();
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let count = self.hub.closed_sources.fetch_add(1, Ordering::SeqCst) + 1;
            if count == self.hub.total_sources {
                self.hub.close_all();
            }
        }
    }
}

impl Drop for SourceSink {
    fn drop(&mut self) {
        self.close();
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
    #[cfg(target_os = "windows")]
    pub fn window(&self, index: usize) -> Option<isize> {
        self.inner.get(index)?.window
    }

    /// Stop all capture sessions gracefully.
    pub fn stop(mut self) -> Result<()> {
        #[cfg(target_os = "windows")]
        {
            let mut result = Ok(());
            for handle in self.inner.drain(..) {
                result = result.and(handle.stop());
            }
            result?;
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
/// `CaptureHandle`, and the resolved `SourceSpec` list.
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
            match windows::start_capture(spec.target.clone(), spec.crop, max_fps, sink) {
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
