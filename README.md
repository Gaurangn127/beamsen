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

# Keep the captured window drawing when another app covers it (Windows)
beamsen share --window "Discord" --keep-visible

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

On the same Wi-Fi, scan the stream QR code or open the **full** LAN link from the terminal or **Copy stream link**. The part after `#` grants access to the video. Anyone with the link can watch until you stop. Each new session generates a fresh link.

JPEG uses unencrypted HTTP by default. Use it only on a trusted network or enable **HTTPS** (`--tls`). H.264 enables HTTPS automatically. If you use the separate certificate setup QR code, scan the stream QR code again to watch.

### Keeping a covered window active on Windows

If a Chrome or Discord video goes blank behind another app, restore the window from the taskbar and select **Keep video active** beside that source. You can also toggle it while streaming. The CLI flag `--keep-visible` applies to all selected windows.

The window stays in place, including when maximized. You can switch with **Alt+Tab** and open new windows normally. Keep the shared window unminimized on the active desktop. A transparent helper window uses Chromium's taskbar preview behavior. This can keep other Chromium windows rendering and increase power use while enabled. Clear the last checked source or stop the stream to close the helper.

This mode does not change browser policies or Discord startup settings. **Earlier browser settings** offers optional removal of matching Chrome or Edge settings from older releases. Only remove them if you know Beamsen set them. Older releases did not save the original values or Discord shortcuts.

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
# Optional per-user install for Windows Start search
.\install-windows.ps1
```

Search for **Beamsen** in Start. The script copies the executable to `%LOCALAPPDATA%\Programs\Beamsen` and adds a shortcut for your account. Close the installed app and rerun the script after rebuilding to update it.

The [SVG logo](assets/beamsen.svg) is the viewer favicon. The desktop app uses PNG and Windows icon sizes rendered from it. To refresh those after editing the SVG, follow the two commands in [render-icons.cjs](assets/render-icons.cjs) before building.

### Linux (Ubuntu / Debian)
```bash
sudo apt-get install -y libpipewire-0.3-dev libspa-0.2-dev pkg-config libclang-dev
cargo build --release
```

On Windows, `--codec h264` uses a Windows Media Foundation hardware or software encoder. On Linux, build with `cargo build --release --features h264` to enable OpenH264, then run `./target/release/beamsen share --codec h264`. The viewer uses WebCodecs for H.264 playback.
