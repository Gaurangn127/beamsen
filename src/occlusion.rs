//! Keep covered Chromium windows rendering without modifying any source window.
use anyhow::{Context, Result, ensure};
use std::sync::{OnceLock, mpsc};
use std::time::Duration;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegDeleteKeyValueW, RegGetValueW,
};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EVENT_OBJECT_SHOW, LWA_ALPHA,
    MSG, OBJID_WINDOW, PM_REMOVE, PeekMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
    SetLayeredWindowAttributes, ShowWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{HSTRING, w};

// Earlier versions wrote these values without saving their previous contents.
// Only offer an explicit undo for a matching pair. Never change them on stream startup.
const OLD_VALUES: [&str; 2] = ["WindowOcclusionEnabled", "NativeWindowOcclusionEnabled"];
const OLD_BROWSERS: [(&str, &str); 2] = [
    ("Chrome", r"Software\Policies\Google\Chrome"),
    ("Edge", r"Software\Policies\Microsoft\Edge"),
];

pub fn legacy_policies() -> Vec<(&'static str, &'static str)> {
    OLD_BROWSERS
        .into_iter()
        .filter(|(_, path)| {
            OLD_VALUES.iter().all(|name| {
                let mut value = 1u32;
                let mut size = size_of::<u32>() as u32;
                let result = unsafe {
                    RegGetValueW(
                        HKEY_CURRENT_USER,
                        &HSTRING::from(*path),
                        &HSTRING::from(*name),
                        RRF_RT_REG_DWORD,
                        None,
                        Some((&raw mut value).cast()),
                        Some(&mut size),
                    )
                };
                result.is_ok() && size == 4 && value == 0
            })
        })
        .collect()
}

pub fn remove_legacy_pair(path: &str) -> Result<()> {
    ensure!(
        legacy_policies().iter().any(|(_, key)| *key == path),
        "Policy settings have changed. Refresh sources."
    );
    for name in OLD_VALUES {
        unsafe {
            RegDeleteKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                &HSTRING::from(name),
            )
            .ok()
            .with_context(|| format!("Could not remove {name}"))?;
        }
    }
    Ok(())
}

// Chromium's NativeWindowOcclusionTrackerWin treats a visible taskbar preview
// as a request to render all visible windows. Its state is desktop-wide, so
// share a single preview across the selected sources in a session.
#[derive(Default)]
pub struct Preview {
    sources: Vec<usize>,
    worker: Option<(mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
}

impl Preview {
    pub fn set(&mut self, index: usize, enabled: bool) -> Result<()> {
        if !enabled {
            self.sources.retain(|&source| source != index);
            if self.sources.is_empty() {
                self.stop();
            }
        } else if !self.sources.contains(&index) {
            if self.worker.is_none() {
                let (stop, rx) = mpsc::channel();
                let (ready, result) = mpsc::sync_channel(1);
                let thread = std::thread::Builder::new()
                    .name("video-preview".into())
                    .spawn(move || match PreviewWindow::new() {
                        Ok(window) => {
                            if ready.send(Ok(())).is_ok() {
                                window.run(rx);
                            }
                        }
                        Err(err) => {
                            let _ = ready.send(Err(err));
                        }
                    })?;
                result.recv().context("Preview thread exited")??;
                self.worker = Some((stop, thread));
            }
            self.sources.push(index);
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        self.sources.clear();
        if let Some((stop, thread)) = self.worker.take() {
            let _ = stop.send(());
            let _ = thread.join();
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.stop();
    }
}

struct PreviewWindow(HWND);

unsafe extern "system" fn preview_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

impl PreviewWindow {
    fn new() -> Result<Self> {
        static CLASS: OnceLock<u16> = OnceLock::new();
        let name = w!("TaskListThumbnailWnd");
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let atom = CLASS.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(preview_proc),
                    hInstance: instance,
                    lpszClassName: name,
                    ..Default::default()
                })
            });
            ensure!(*atom != 0, "Windows could not register the video preview");
            let window = Self(CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                name,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance),
                None,
            )?);
            SetLayeredWindowAttributes(window.0, COLORREF(0), 0, LWA_ALPHA)?;
            let _ = ShowWindow(window.0, SW_SHOWNOACTIVATE);
            Ok(window)
        }
    }

    fn run(&self, stop: mpsc::Receiver<()>) {
        while let Err(mpsc::RecvTimeoutError::Timeout) =
            stop.recv_timeout(Duration::from_millis(200))
        {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = DispatchMessageW(&msg);
                }
                // Dismissing Alt+Tab or a real taskbar preview clears Chromium's
                // preview flag. Reassert visibility without moving any windows.
                NotifyWinEvent(EVENT_OBJECT_SHOW, self.0, OBJID_WINDOW.0, 0);
            }
        }
    }
}

impl Drop for PreviewWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = ShowWindow(self.0, SW_HIDE);
            // Out-of-process hide listeners query the class name asynchronously.
            std::thread::sleep(Duration::from_millis(120));
            let _ = DestroyWindow(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_sources_share_preview_until_last_release() {
        let mut preview = Preview::default();
        preview.set(0, true).unwrap();
        let thread = preview.worker.as_ref().unwrap().1.thread().id();
        preview.set(1, true).unwrap();
        preview.set(1, true).unwrap();
        preview.set(0, false).unwrap();
        assert_eq!(thread, preview.worker.as_ref().unwrap().1.thread().id());
        preview.set(1, false).unwrap();
        assert!(preview.worker.is_none());
        preview.set(0, true).unwrap();
        preview.stop();
        assert!(preview.sources.is_empty());
        assert!(preview.worker.is_none());
    }
}
