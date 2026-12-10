# beamsen Roadmap & Architecture

> **Goal:** Beam a screen, a single application window, or a custom composite of multiple windows live to a phone or secondary device over LAN—with minimal RAM, storage, CPU, and GPU overhead, running natively on **Windows** and **Linux**.

---

## 1. Recommended Cross-Platform Stack (Windows + Linux)

The stack favors **OS-native APIs** and **pure/lightweight Rust crates** over heavy bundled runtimes (no Electron, no statically bundled FFmpeg, no heavy WebRTC C++ stacks).

| Layer | Windows | Linux (Wayland & X11) | Why This Choice |
| :--- | :--- | :--- | :--- |
| **Capture** | `windows-capture` (Windows Graphics Capture API) | `ashpd` (`xdg-desktop-portal`) + `pipewire` (with X11 fallback if needed) | Event-driven capture; on Windows WGC captures occluded (behind-other-apps) windows cleanly as long as they aren't minimized. On Linux, PipeWire + Portal works on modern Wayland compositors (GNOME, KDE, Hyprland, Sway). |
| **Internal Abstraction** | `CaptureBackend` trait yielding `BGRA8` / `NV12` frame buffers on new-frame events | Same trait | Keeps platform code isolated behind `#[cfg(target_os = "...")]` without locking into a lowest-common-denominator wrapper. |
| **Crop & Multi-Window Composite** | `fast_image_resize` (SIMD CPU) for 2D crop/tile; optional `wgpu` shader path later | Same | No 60fps 3D render loop or GPU context required for simple 2D chat/video tiling; avoids waking a laptop's discrete GPU. |
| **Video Encoding** | Baseline: `openh264` (software)<br>HW path: Windows Media Foundation (`IMFTransform` H.264) | Baseline: `openh264` (software)<br>HW path: VA-API (`libva`) / NVENC | H.264 Constrained Baseline is hardware-decoded by virtually all phone browsers. Media Foundation and VA-API ship with the OS (zero bundled codecs). |
| **Server & Transport** | `tokio` + `axum` (HTTP + WebSocket) | Same | Serves the tiny embedded web viewer (`include_str!`) and streams raw H.264 NAL units over WebSocket. |
| **Phone Receiver** | Browser **WebCodecs (`VideoDecoder`)** + `<canvas>` | Same | Zero app install on Android Chrome and iOS Safari (16.4+). Scan a QR code (`qrcode` crate) to connect instantly. |
| **Host UI** | Headless CLI + Terminal QR + optional `tray-icon` / browser control page | Same | Avoids 150–300 MB WebView/Electron RAM overhead. |

> **Future NAT/Remote Transport:** If streaming outside LAN or over lossy Wi-Fi becomes a priority later, `str0m` (pure-Rust Sans-I/O WebRTC) can be layered in without pulling heavy C++ dependencies.

---

## 2. Lightweight Resource Budget & Design Rules

Target footprint during active streaming of a 720p/1080p window at 15–30 fps:
- **RAM:** ~15–40 MB (pre-allocated 2–3 slot frame ring buffer; zero per-frame heap allocations; stale frames dropped instead of queued).
- **Storage / Binary Size:** ~5–15 MB release binary (`strip = true`, `lto = "thin"`, `opt-level = "z"`, no bundled FFmpeg/Chromium).
- **CPU:** Event/damage-driven pipeline—**0% encode work when the captured window is static** (ideal for Discord/Meet chat). Adaptive FPS cap (e.g., 15 fps default for UI/chat, 30–60 fps option for video).
- **GPU:** No continuous render loop; avoid triggering dGPU wake-ups on hybrid laptops for simple cropping/tiling; scale down to phone-appropriate resolution before encoding.

---

## 3. Milestones

### Milestone 1 — Single-Window MVP (Windows First, Cross-Platform Core)
- [ ] Initialize Cargo workspace/crate with clean module boundaries: `capture`, `encode`, `server`, `cli`.
- [ ] Define the platform-agnostic `CaptureBackend` trait and `Frame` buffer pool (fixed-size reusable buffers).
- [ ] Implement Windows window enumeration + single-window capture via `windows-capture` (WGC).
- [ ] Add `openh264` encoder with `BGRA -> YUV420` SIMD conversion and low-latency settings (no B-frames, IDR on client join).
- [ ] Build `axum` local HTTP + WebSocket server embedding a minimal HTML/JS WebCodecs viewer.
- [ ] Print LAN URL + terminal QR code (`qrcode`) so a phone can scan and view immediately.
- [ ] Enforce event-driven FPS throttling and frame-drop backpressure (keep latency <100 ms on LAN).

### Milestone 2 — Linux Support (Wayland + X11)
- [ ] Implement Linux `CaptureBackend` using `ashpd` (Screencast portal) + `pipewire`.
- [ ] Support selecting one or more portal streams cleanly on GNOME, KDE, and wlroots/Hyprland.
- [ ] Verify end-to-end streaming from Linux desktop to phone browser on the same LAN.
- [ ] Add CI checks (GitHub Actions) compiling both `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu`.

### Milestone 3 — Multi-Window Compositor & Presets
- [ ] Support capturing multiple windows simultaneously (e.g., Meet video grid + Discord chat).
- [ ] Add a lightweight 2D dirty-rect compositor (`fast_image_resize` SIMD) for:
  - Side-by-side / stacked / grid layouts.
  - Per-window rectangular **cropping** (e.g., beam *only* the chat sidebar, not the whole app).
  - Target resolution scaling (e.g., fit phone portrait or landscape dimensions).
- [ ] Persist layout presets in a lightweight TOML config file (e.g., `meet-companion`, `discord-chat`).

### Milestone 4 — Hardware Acceleration & Polish
- [ ] **Windows HW encode:** Optional Media Foundation (`IMFTransform`) H.264 backend (uses Intel QSV / AMD AMF / NVIDIA NVENC via OS APIs).
- [ ] **Linux HW encode:** Optional VA-API (`libva`) backend for Intel/AMD iGPUs.
- [ ] **Optional Audio:** Per-application audio loopback capture on Windows (`WASAPI` process loopback) & PipeWire audio node on Linux, streamed via Opus -> WebCodecs `AudioDecoder`.
- [ ] **Lightweight Controls:** Minimal system tray icon (`tray-icon`) to switch presets, pause stream, or show QR code; optional touch-to-scroll / mute hotkey bridge from phone UI.
- [ ] **Fallback Viewer / Remote Mode:** Evaluate `str0m` WebRTC or fMP4 fallback for older mobile browsers or multi-viewer reliability.
