//! Keep an opt-in window drawing while another app covers the desktop.
//! Only a small corner remains visible. Restore placement when the session ends.
use anyhow::{Context, Result, bail, ensure};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegDeleteKeyValueW, RegGetValueW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOTOWNER, GWL_EXSTYLE, GetAncestor, GetForegroundWindow, GetWindowLongW,
    GetWindowPlacement, GetWindowRect, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
    IsIconic, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SetWindowPlacement, SetWindowPos, WINDOWPLACEMENT, WS_EX_TOPMOST,
};
use windows::core::HSTRING;
use windows_capture::monitor::Monitor;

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

const PEEK: i32 = 28;

fn desktop_corner(slot: usize) -> Result<RECT> {
    let mut displays = Vec::new();
    for monitor in Monitor::enumerate()? {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe { GetMonitorInfoW(HMONITOR(monitor.as_raw_hmonitor()), &mut info).ok()? };
        displays.push(info.rcMonitor);
    }
    // Pick an outside edge so a second display won't show the entire window.
    let right = slot.is_multiple_of(2);
    displays
        .into_iter()
        .max_by_key(|r| {
            let edge = if right { r.right } else { -r.left };
            (edge, if slot < 2 { -r.top } else { r.bottom })
        })
        .context("No connected display")
}

fn position(display: RECT, width: i32, height: i32, slot: usize) -> (i32, i32) {
    let x = if slot.is_multiple_of(2) {
        display.right - PEEK
    } else {
        display.left + PEEK - width
    };
    let y = if slot < 2 {
        display.top + PEEK - height
    } else {
        display.bottom - PEEK
    };
    (x, y)
}

pub struct ParkedWindow {
    pub id: isize,
    pub slot: usize,
    stop: mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<Result<WindowState>>>,
}

// Watch independently of GUI repaints so Alt+Tab also works with Beamsen minimized
// or when the stream was started from the CLI.
impl ParkedWindow {
    pub fn park(id: isize, slot: usize) -> Result<Self> {
        let mut state = WindowState::park(id, slot)?;
        let (stop, rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("window-focus".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_millis(60))
                {
                    let hwnd = HWND(id as _);
                    if owner(hwnd) != state.owner {
                        break;
                    }
                    let foreground = unsafe { GetForegroundWindow() };
                    if foreground.0.is_null() || unsafe { IsIconic(hwnd).as_bool() } {
                        state.inactive_since = None;
                        continue;
                    }
                    // Settings and file pickers can own focus while the user edits the source.
                    let active = has_focus(hwnd, foreground);
                    if let Err(err) = state.update(active, Instant::now()) {
                        eprintln!("Could not update window placement: {err:#}");
                        return Err(err);
                    }
                }
                // The caller may own the window and cannot pump placement messages
                // while joining us. Return the state for synchronous restoration there.
                Ok(state)
            })?;
        Ok(Self {
            id,
            slot,
            stop,
            worker: Some(worker),
        })
    }

    pub fn restore(&mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            let _ = self.stop.send(());
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("Window watcher stopped unexpectedly"))??
                .restore()?;
        }
        Ok(())
    }
}

impl Drop for ParkedWindow {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

struct WindowState {
    id: isize,
    slot: usize,
    inactive_since: Option<Instant>,
    owner: (u32, u32),
    placement: WINDOWPLACEMENT,
    topmost: bool,
    restored: bool,
}

fn owner(hwnd: HWND) -> (u32, u32) {
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid, thread)
}

fn has_focus(hwnd: HWND, foreground: HWND) -> bool {
    foreground == hwnd || unsafe { GetAncestor(foreground, GA_ROOTOWNER) == hwnd }
}

impl WindowState {
    fn update(&mut self, active: bool, now: Instant) -> Result<()> {
        if active {
            self.inactive_since = None;
            return self.restore();
        }
        // Ignore transient focus changes while switching apps or opening menus.
        if self.restored
            && now.duration_since(*self.inactive_since.get_or_insert(now))
                >= Duration::from_millis(350)
        {
            // Re-read placement so moving, resizing or maximizing while editing sticks.
            *self = Self::park(self.id, self.slot)?;
        }
        Ok(())
    }

    pub fn park(id: isize, slot: usize) -> Result<Self> {
        ensure!(slot < 4, "All four screen corners are in use");
        let hwnd = HWND(id as _);
        let display = desktop_corner(slot)?;
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        unsafe {
            ensure!(
                !IsIconic(hwnd).as_bool(),
                "Restore the minimized window first"
            );
            GetWindowPlacement(hwnd, &mut placement)?;
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect)?;
            let original = Self {
                id,
                slot,
                inactive_since: None,
                owner: owner(hwnd),
                placement,
                topmost: GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0,
                restored: has_focus(hwnd, GetForegroundWindow()),
            };
            if original.restored {
                return Ok(original);
            }
            // Restore maximized windows before moving them. Preserve their captured dimensions.
            if placement.showCmd == 3 {
                let mut normal = placement;
                normal.showCmd = SW_SHOWNOACTIVATE.0 as u32;
                SetWindowPlacement(hwnd, &normal)?;
            }
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            let (x, y) = position(display, width, height, slot);
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            )
            .context("Windows could not move the selected window")?;
            GetWindowRect(hwnd, &mut rect)?;
            if (rect.left - x).abs() > 12 || (rect.top - y).abs() > 12 {
                bail!("This app restricts window placement. Try windowed mode.");
            }
            Ok(original)
        }
    }

    pub fn restore(&mut self) -> Result<()> {
        let hwnd = HWND(self.id as _);
        if self.restored || owner(hwnd) != self.owner {
            return Ok(());
        }
        unsafe {
            let order = if self.topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            let z = SetWindowPos(
                hwnd,
                Some(order),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
            SetWindowPlacement(hwnd, &self.placement)
                .context("Could not restore window placement")?;
            z.context("Could not restore window order")?;
        }
        self.restored = true;
        Ok(())
    }
}

impl Drop for WindowState {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!("Window restoration failed: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_placement_and_topmost_on_drop() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::w;
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("beamsen test"),
                WS_POPUP,
                50,
                50,
                320,
                240,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let mut before = RECT::default();
            GetWindowRect(hwnd, &mut before).unwrap();
            let parked = ParkedWindow::park(hwnd.0 as isize, 0).unwrap();
            assert_ne!(
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0,
                0
            );
            drop(parked);
            let mut after = RECT::default();
            GetWindowRect(hwnd, &mut after).unwrap();
            assert_eq!(before, after);
            assert_eq!(
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0,
                0
            );
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn switching_back_restores_latest_user_placement() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SWP_NOZORDER, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        use windows::core::w;
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("beamsen focus test"),
                WS_POPUP,
                50,
                50,
                320,
                240,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let rect = || {
                let mut r = RECT::default();
                GetWindowRect(hwnd, &mut r).unwrap();
                r
            };
            let before = rect();
            let mut state = WindowState::park(hwnd.0 as isize, 0).unwrap();
            let now = Instant::now();
            assert_ne!(rect(), before);
            state.update(true, now).unwrap();
            assert_eq!(rect(), before);
            SetWindowPos(
                hwnd,
                None,
                120,
                150,
                480,
                360,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
            let edited = rect();
            state.update(false, now).unwrap();
            state
                .update(false, now + Duration::from_millis(150))
                .unwrap();
            assert_eq!(rect(), edited);
            state
                .update(true, now + Duration::from_millis(200))
                .unwrap();
            state
                .update(false, now + Duration::from_millis(500))
                .unwrap();
            assert_eq!(rect(), edited);
            state.update(false, now + Duration::from_secs(1)).unwrap();
            assert_ne!(rect(), edited);
            state.update(true, now + Duration::from_secs(2)).unwrap();
            assert_eq!(rect(), edited);
            drop(state);
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn exposes_only_a_corner_on_offset_displays() {
        let r = RECT {
            left: -1920,
            top: -100,
            right: 0,
            bottom: 980,
        };
        for slot in 0..4 {
            let (x, y) = position(r, 1280, 720, slot);
            assert_eq!((x + 1280).min(r.right) - x.max(r.left), PEEK);
            assert_eq!((y + 720).min(r.bottom) - y.max(r.top), PEEK);
        }
    }
}
