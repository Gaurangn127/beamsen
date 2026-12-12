# beamsen

Beam a screen, an application window, or a composite of multiple windows live to your phone or another device over LAN—with low RAM, single standalone binary (~8 MB including desktop GUI), and minimal CPU/GPU overhead.

Built in Rust for **Windows** and **Linux**.

## Why

When sharing your screen in Google Meet or Discord on a single monitor, your meeting chat, participant cameras, and preview get hidden behind the app you're presenting. **beamsen** lets you cast the Meet/Discord window (or cropped chat + video grid tiles) to your phone over Wi-Fi in seconds—no mobile app install required.

## Quick Start (Windows)

Double-click `beamsen.exe` (or run `beamsen gui`) to open the **desktop GUI** — pick windows/monitors, choose crop presets, toggle JPEG or Hardware H.264, load/save presets, and scan the QR code right inside the window. Or use the CLI directly:

```powershell
# Launch desktop GUI
beamsen

# List available monitors and windows
beamsen list

# Beam a single window
beamsen share --window "Discord"

# Beam only the chat pane (crop in % or pixels: x,y,w,h)
beamsen share --window "Discord" --crop 72%,0,28%,100%

# Stack two windows vertically for a portrait phone screen
beamsen share --window "Meet" --window "Discord" --layout stack

# Smooth 60fps Hardware H.264 stream with automatic HTTPS (`--tls` auto-enabled)
beamsen share --window "Chrome" --codec h264 --fps 60 --max-width 1280

# Combine per-window crops in one command and save it as a preset
beamsen share --source "window:Meet@0,0,100%,60%" --source "window:Discord@72%,0,28%,100%" --layout stack --save-preset meet-companion

# Next time, launch in one command:
beamsen share --preset meet-companion
```

Scan the QR code printed in your terminal from your phone on the same Wi-Fi (or open the printed `http://<LAN-IP>:8080` URL).

### Managing Presets

```powershell
beamsen preset init            # Create a starter presets.toml with examples
beamsen preset list            # List saved presets
beamsen preset path            # Show active config file location
beamsen preset delete <name>   # Delete a saved preset
```

By default, `beamsen` checks `./beamsen.toml` in the current directory and falls back to `%APPDATA%\beamsen\presets.toml` (Windows) or `~/.config/beamsen/presets.toml` (Linux). You can also pass `--config <path>` to any command.

## Quick Start (Linux — Wayland & X11)

On Linux, **beamsen** uses `xdg-desktop-portal` + PipeWire so it works on GNOME, KDE, Hyprland, Sway, and portal-enabled X11 desktops:

```bash
# Opens the native desktop picker (select one or more windows/monitors)
beamsen share

# With portrait stacking & cropping
beamsen share --portal --layout stack --crop 0,0,100%,100% --crop 72%,0,28%,100%
```

## Building from Source

### Windows
```powershell
cargo build --release
```

### Linux (Ubuntu / Debian)
```bash
sudo apt-get install -y libpipewire-0.3-dev libspa-0.2-dev pkg-config libclang-dev
cargo build --release
```

*(On Windows, `--codec h264` uses the OS Windows Media Foundation hardware/software H.264 encoder automatically with zero extra dependencies, and auto-enables `--tls` HTTPS so phone browsers can hardware-decode via WebCodecs `VideoDecoder`. On Linux, optional OpenH264 support is enabled with `cargo build --release --features h264 -- --codec h264`.)*
