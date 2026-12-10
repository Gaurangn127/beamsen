//! Cross-platform capture abstraction and latest-frame slot.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Result;
use tokio::sync::Notify;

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
    /// First visible window whose title contains this substring (case-insensitive).
    WindowTitle(String),
    /// Monitor matched by 1-based index.
    MonitorIndex(usize),
}

/// A raw BGRA8 captured frame.
#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
    pub bgra: Vec<u8>,
}

/// Single-slot latest-frame mailbox so stale frames are overwritten rather than queued.
///
/// This bounds memory usage to at most one pending frame and prevents latency buildup.
#[derive(Default)]
pub struct LatestFrameSlot {
    inner: Mutex<Option<RawFrame>>,
    notify: Notify,
    closed: AtomicBool,
}

impl LatestFrameSlot {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Store the latest frame, dropping any unconsumed older frame.
    pub fn push(&self, frame: RawFrame) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some(frame);
        }
        self.notify.notify_one();
    }

    /// Mark the capture source as closed and wake any waiter.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Wait asynchronously for the next available frame, or `None` once closed.
    pub async fn recv(&self) -> Option<RawFrame> {
        loop {
            let notified = self.notify.notified();
            if let Ok(mut guard) = self.inner.lock()
                && let Some(frame) = guard.take()
            {
                return Some(frame);
            }
            if self.is_closed() {
                return None;
            }
            notified.await;
        }
    }
}

/// Handle controlling an active OS capture session.
pub struct CaptureHandle {
    #[cfg(target_os = "windows")]
    inner: Option<windows::WindowsCaptureHandle>,
    #[cfg(not(target_os = "windows"))]
    inner: (),
}

impl CaptureHandle {
    /// Stop the capture session gracefully.
    pub fn stop(mut self) -> Result<()> {
        #[cfg(target_os = "windows")]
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

/// Start capturing the selected target at up to `max_fps`.
pub fn start_capture(
    target: CaptureTarget,
    max_fps: u32,
    slot: Arc<LatestFrameSlot>,
) -> Result<CaptureHandle> {
    #[cfg(target_os = "windows")]
    {
        let inner = windows::start_capture(target, max_fps, slot)?;
        Ok(CaptureHandle { inner: Some(inner) })
    }
    #[cfg(target_os = "linux")]
    {
        linux::start_capture(target, max_fps, slot)?;
        Ok(CaptureHandle { inner: () })
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (target, max_fps, slot);
        anyhow::bail!("Capture is not implemented for this operating system yet.")
    }
}
