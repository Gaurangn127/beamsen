# beamsen Roadmap & Architecture

> **Goal:** Beam a screen, a single application window, or a custom composite of multiple windows live to a phone or secondary device over LAN—with minimal RAM, storage, CPU, and GPU overhead, running natively on **Windows** and **Linux**.

---

## 1. Recommended Cross-Platform Stack (Windows + Linux)

The stack favors **OS-native APIs** and **pure/lightweight Rust crates** over heavy bundled runtimes (no Electron, no statically bundled FFmpeg, no heavy WebRTC C++ stacks).

| Layer | Windows | Linux (Wayland & X11) | Why This Choice |
| :--- | :--- | :--- | :--- |
| **Capture** | `windows-capture` (Windows Graphics Capture API) | `ashpd` (`xdg-desktop-portal`) + `pipewire` (Milestone 3) | Event-driven capture; on Windows WGC captures occluded (behind-other-apps) windows cleanly as long as they aren't minimized. On Linux, PipeWire + Portal works on modern Wayland compositors (GNOME, KDE, Hyprland, Sway). |
| **Internal Abstraction** | `CaptureTarget` / `LatestFrameSlot` single-slot mailbox | Same | Keeps platform code isolated behind `#[cfg(target_os = "...")]` and bounds memory to at most 1 pending frame. |
| **Crop & Multi-Window Composite** | `fast_image_resize` (SIMD CPU) for 2D crop/tile | Same | No 60fps 3D render loop or GPU context required for simple 2D chat/video tiling; avoids waking a laptop's discrete GPU. |
| **Video Encoding** | Default: `jpeg-encoder` (pure-Rust SIMD)<br>Hardware H.264: Windows Media Foundation (`IMFTransform`) | Default: `jpeg-encoder`<br>Optional (`--features h264`): `openh264`<br>Future HW: VA-API | Pure-Rust JPEG works over plain `http://<LAN-IP>` in every phone browser with zero TLS setup. On Windows, `--codec h264` uses OS Media Foundation (Intel QSV / AMD AMF / NVIDIA NVENC / MS SW) and auto-HTTPS (`--tls`) for hardware-decoded WebCodecs on phones. |
| **Server & Transport** | `tokio` + `axum` (HTTP + WebSocket) | Same | Serves the tiny embedded web viewer (`include_str!`) and streams framed binary packets over WebSocket. |
| **Phone Receiver** | Browser `<canvas>` (`createImageBitmap` for JPEG + WebCodecs `VideoDecoder` for H.264) | Same | Zero app install on Android Chrome and iOS Safari. Scan a terminal QR code (`qrcode` crate) to connect instantly. |
| **Host UI** | Headless CLI + Terminal QR + optional `tray-icon` later | Same | Avoids 150–300 MB WebView/Electron RAM overhead. |

> **Future NAT/Remote Transport:** If streaming outside LAN or over lossy Wi-Fi becomes a priority later, `str0m` (pure-Rust Sans-I/O WebRTC) can be layered in without pulling heavy C++ dependencies.

---

## 2. Lightweight Resource Budget & Design Rules

Target footprint during active streaming of a 720p/1080p window at 15–30 fps:
- **RAM:** ~15–40 MB (single-slot latest-frame mailbox + reusable resize/encode buffers; stale frames dropped instead of queued).
- **Storage / Binary Size:** ~2–10 MB release binary (`strip = true`, `lto = "thin"`, `opt-level = "z"`, currently **~1.9 MB** on Windows).
- **CPU:** Event/damage-driven pipeline—**0% encode work when no viewers are connected or when the captured window is static** (ideal for Discord/Meet chat). Adaptive FPS cap (e.g., 15 fps default for UI/chat, 30–60 fps option for video).
- **GPU:** No continuous render loop; avoid triggering dGPU wake-ups on hybrid laptops for simple cropping/tiling; scale down to phone-appropriate resolution before encoding.

---

## 3. Milestones

### Milestone 1 — Single-Window MVP (Windows First, Cross-Platform Core)
- [x] Initialize Cargo crate with clean module boundaries: `capture`, `encode`, `server`, `main`.
- [x] Define platform-agnostic `CaptureTarget`, `RawFrame`, and `LatestFrameSlot` (single-slot frame mailbox).
- [x] Implement Windows window/monitor enumeration + single-window capture via `windows-capture` (WGC).
- [x] Add SIMD downscaling (`fast_image_resize`), pure-Rust JPEG baseline (`jpeg-encoder`), and optional `--features h264` (`openh264`).
- [x] Build `axum` local HTTP + WebSocket server embedding a minimal HTML/JS viewer (`createImageBitmap` + WebCodecs `VideoDecoder`).
- [x] Print LAN URL + terminal QR code (`qrcode`) so a phone can scan and view immediately.
- [x] Enforce event-driven FPS throttling and frame-drop backpressure (keep latency minimal on LAN).

### Milestone 2 — Multi-Window Compositor, Cropping & Idle Optimization (Windows)
- [x] Add per-source rectangular **cropping** (e.g., `--crop x,y,w,h` or percentages) so you can beam *only* a chat sidebar or video grid.
- [x] Support capturing **multiple sources** simultaneously (e.g., Meet video grid + Discord chat).
- [x] Add a lightweight 2D SIMD compositor (`fast_image_resize`) for **stacked** (portrait phone) and **side-by-side / grid** (landscape) layouts.
- [x] Skip encoding completely when frames are unchanged (fast pixel/dirty-region check) and skip work when 0 viewers are connected.
- [x] Optional TOML preset config (`--preset meet-companion`, `--save-preset`, `beamsen preset`) for one-command launch.

### Milestone 3 — Linux Support (Wayland + X11) & CI
- [x] Implement Linux capture backend (`src/capture/linux.rs`) using `ashpd` (`xdg-desktop-portal`) + `pipewire`.
- [x] Support selecting one or more portal streams cleanly on GNOME, KDE, and wlroots/Hyprland (with `--portal` / multi-stream `FrameHub` integration).
- [x] Add CI checks (GitHub Actions) compiling release binaries for both Windows and Linux.
- [ ] Verify end-to-end streaming from Linux desktop to phone browser on the same LAN.

### Milestone 4 — Hardware Acceleration & Polish
- [x] **Windows HW encode:** Windows Media Foundation (`IMFTransform`) H.264 backend (uses Intel QSV / AMD AMF / NVIDIA NVENC via OS APIs, with MS software fallback) + auto-HTTPS (`--tls`) via `rcgen` & `axum-server` (`ring`).
- [ ] **Linux HW encode:** Optional VA-API (`libva`) backend for Intel/AMD iGPUs.
- [ ] **Optional Audio:** Per-application audio loopback capture on Windows (`WASAPI` process loopback) & PipeWire audio node on Linux, streamed via Opus -> WebCodecs `AudioDecoder`.
- [ ] **Lightweight Controls:** Minimal system tray icon (`tray-icon`) to switch presets, pause stream, or show QR code; optional touch-to-scroll / mute hotkey bridge from phone UI.
- [ ] **Fallback Viewer / Remote Mode:** Evaluate `str0m` WebRTC or fMP4 fallback for older mobile browsers or multi-viewer reliability.
