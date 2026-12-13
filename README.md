<p align="center">
  <img src="assets/beamsen.png" width="104" height="104" alt="Beamsen logo">
</p>

# Beamsen

Stream a window, a display, or a custom layout from **Windows or Linux** to a browser on your local network. Scan a QR code to watch on your phone, tablet, or another computer. The viewer runs entirely in the browser.

If you present from a single monitor, you can keep your slides full screen and follow the meeting on your phone. Crop the participant grid from Google Meet, add the chat pane from Discord, and stack them vertically for a portrait screen.

Beamsen streams **video only**. Audio and input stay on the host computer.

## Start a stream

1. Connect your computer and viewing device to the same local network.
2. Open Beamsen. On Windows, launch `beamsen.exe` or search for **Beamsen** in Start after installation. On Linux, run `./beamsen` from the directory containing the executable. See [Build and install](#build-and-install) for setup.
3. On **Windows**, search **Sources** and select a window or display. On **Linux**, the desktop picker opens when you start streaming.
4. Choose **JPEG** for a first run on trusted Wi-Fi, then click **Start streaming**. On Linux, approve the windows or displays in the picker.
5. Scan the QR code under **Connect a device** or use **Copy stream link**. To check the picture locally, click **Open viewer on this PC**.

Tap the video to show the viewer controls. **Fit** keeps the whole picture visible, **Fill** crops it to the screen, and **Screenshot** saves the current frame as a PNG. You can also switch to **Fullscreen** and check the resolution and frame rate.

**Keep the full link private.** The part after `#` grants access. Anyone with the link can watch while the stream is running. **Stop streaming** disconnects viewers and expires the link. Each new stream gets a fresh QR code.

## Set up your view

- **Crop each source** with a preset such as **Right chat (28%)** or **Top Half (50%)**. For a custom region, enter `x,y,width,height` in pixels or percentages, measured from the top left. For example, `72%,0,28%,100%` keeps the rightmost 28% at full height.
- **Arrange multiple sources** with **Up** and **Down**, then choose **Stack**, **Side by side**, or a two-column **Grid**.
- **Save a setup** under **Presets** to reuse the sources, crops, layout, and video settings. Linux asks you to select the actual windows or displays each session.
- **Tune the stream** with maximum width, frame rate, and JPEG quality or H.264 bitrate. The defaults are JPEG at quality 65, up to 960 pixels wide and 30 fps. Beamsen skips identical frames, so a static image can show 0 fps.

### Keep covered video active on Windows

If Chrome or Discord goes blank behind a full-screen app, enable **Keep video active** beside the source. You can toggle it during a stream. Keep the source window open and unminimized on the active desktop.

Beamsen uses a transparent preview window to keep Chromium drawing while the source stays in place. You can switch back with **Alt+Tab**. This can also keep other Chromium windows rendering and increase power use. Clear the last checked source or stop streaming to close the preview.

### Choose a video format

| Format | Host support | Browser and connection |
| --- | --- | --- |
| **JPEG** | Included on Windows and Linux | HTTP by default. Use a trusted network or enable **HTTPS**. |
| **H.264** | Windows Media Foundation uses hardware or software encoding. Linux requires the optional OpenH264 build. | Enables HTTPS automatically. The viewer needs WebCodecs with H.264 decoding. |

For HTTPS, choose **Set up phone certificate** and scan the setup QR code. The page includes Android and iPhone instructions for trusting the local certificate authority (CA). Only trust a CA from a computer you control. Then select **Show stream QR** and scan the stream code to watch.

The host reuses its local CA across sessions. Its certificate and private key live in the `tls` directory under the user configuration folder. Keep `ca-key.pem` private.

## Build and install

Install stable Rust with Cargo and run the commands from the repository root. The executable includes the desktop interface, CLI, and browser viewer.

### Windows

Use a Windows Rust toolchain with a resource compiler. The MSVC build uses `rc.exe` from the Windows SDK. The GNU build uses `windres`.

```powershell
cargo build --release --locked
.\target\release\beamsen.exe
```

For a per-user installation, close the installed copy and run the [Windows installer script](install-windows.ps1) from the repository root.

```powershell
.\install-windows.ps1
```

The script copies the executable and icon to `%LOCALAPPDATA%\Programs\Beamsen` and creates a **Beamsen** shortcut in Windows Start. Rerun the script after rebuilding to update the installed copy.

### Linux

Capture uses PipeWire and the ScreenCast portal. Your Wayland or X11 desktop needs a running `xdg-desktop-portal` service and a compatible desktop backend.

On Ubuntu or Debian, install the build dependencies and compile the app.

```bash
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libclang-dev libpipewire-0.3-dev libspa-0.2-dev
cargo build --release --locked
./target/release/beamsen
```

To include H.264 support, build with `cargo build --release --locked --features h264`.

## Command line

The following PowerShell examples run from the repository root after a Windows build. Press **Ctrl+C** to stop a CLI stream.

```powershell
$beam = ".\target\release\beamsen.exe"

# List windows and displays with their current 1-based indices
& $beam list

# Share a window by title and keep covered video active
& $beam share --window "Discord" --keep-visible

# Share the first display using H.264 over HTTPS
& $beam share --monitor 1 --codec h264 --fps 60 --max-width 1280

# Stack a meeting above a cropped chat pane and save the setup
& $beam share --source "window:Meet@0,0,100%,60%" --source "window:Discord@72%,0,28%,100%" --layout stack --save-preset meeting

# Reuse the setup with a different frame rate
& $beam share --preset meeting --fps 15

# Show all capture, layout, and encoding options
& $beam share --help
```

Window matching is case-insensitive. If several titles match, use `--window-index` with the index from `list`. For multiple sources, repeat `--source` in display order. The layout values are `stack`, `side`, and `grid`.

On Linux, `share` opens the system picker. Repeated crops apply in the order the portal returns the sources.

```bash
./target/release/beamsen share
./target/release/beamsen share --portal --layout stack --crop "0,0,100%,60%" --crop "72%,0,28%,100%"
```

### Preset files

Use `preset path` to find the active TOML file, `preset list` to see saved setups, `preset init` to create an example file, and `preset delete <name>` to remove a setup.

Beamsen uses an existing `beamsen.toml` in the working directory first. Otherwise it uses the user configuration file.

| Platform | Default preset file |
| --- | --- |
| Windows | `%APPDATA%\beamsen\presets.toml` |
| Linux | `$XDG_CONFIG_HOME/beamsen/presets.toml` or `~/.config/beamsen/presets.toml` |

Pass `--config <path>` to `share` or a preset subcommand to select a specific file, for example `& $beam preset list --config ".\team.toml"`.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| The phone cannot connect | Try **Open viewer on this PC**. Check that both devices can reach each other on the LAN and the host firewall allows the selected TCP port (default `8080`). |
| The viewer asks for a link or shows “Stream unavailable” | Scan the current stream QR or use **Copy stream link**. The address printed below the QR omits the access key. |
| H.264 playback fails | Check that the browser trusts the host certificate and supports H.264 through WebCodecs. Try JPEG to check connectivity. |
| A covered window freezes | Restore the window and keep it on the active desktop. On Windows, try **Keep video active**. |
| The Linux picker fails to open | Check that PipeWire and the ScreenCast portal backend for your desktop are running. |

## License

Beamsen is licensed under the [GNU General Public License v3.0 only](LICENSE).
