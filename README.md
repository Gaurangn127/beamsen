<p align="center">
  <img src="assets/beamsen.png" width="104" height="104" alt="Beamsen logo">
</p>

# Beamsen

Stream a window, a display, or a custom layout from **Windows or Linux** to a browser on your local network. Scan a QR code to watch on your phone, tablet, or another computer. The viewer runs entirely in the browser.

<p align="center">
  <a href="https://github.com/Gaurangn127/beamsen/releases/latest/download/Beamsen-windows-x64-setup.exe"><img src="assets/download-windows.svg" width="224" height="60" alt="Download Windows Setup (x64)"></a>
  &nbsp;
  <a href="https://github.com/Gaurangn127/beamsen/releases/latest/download/Beamsen-x86_64.AppImage"><img src="assets/download-linux.svg" width="224" height="60" alt="Download Linux AppImage (x86-64)"></a>
  <br>
  <a href="https://github.com/Gaurangn127/beamsen/releases/latest">All downloads and checksums</a> · <a href="#install">Installation instructions</a>
</p>

If you present from a single monitor, you can keep your slides full screen and follow the meeting on your phone. Crop the participant grid from Google Meet, add the chat pane from Discord, and stack them vertically for a portrait screen.

Beamsen streams **video only**. Audio and input stay on the host computer.

## Install

Choose a download for your x64 computer from the [latest release](https://github.com/Gaurangn127/beamsen/releases/latest) or [build from source](#build-from-source). For versioned files, replace `0.2.1` in the examples with the version you downloaded. Close Beamsen before upgrading. Uninstalling keeps your presets and local certificates.

### Windows

Run **`Beamsen-windows-x64-setup.exe`** to install Beamsen for your account. Choose a folder on first install. Setup adds Beamsen to **Start** and offers a desktop shortcut and an optional user PATH entry. With PATH enabled, open a new terminal and run `beamsen --help`.

Run a newer setup to upgrade in place. To remove Beamsen, open **Settings → Apps → Installed apps → Beamsen → Uninstall**.

For a standalone copy, launch **`Beamsen-0.2.1-windows-x64-portable.exe`** directly. It uses the same user settings as the installed app.

### Linux

Beamsen needs PipeWire and a ScreenCast portal backend for your desktop. The prebuilt packages target x86-64 systems with glibc. If your distribution has an older glibc than the package requires, build locally.

**AppImage** — make the file executable and launch it directly. The AppImage uses your system's PipeWire and graphics libraries.

```bash
chmod +x Beamsen-x86_64.AppImage
./Beamsen-x86_64.AppImage
```

If FUSE is unavailable, run `./Beamsen-x86_64.AppImage --appimage-extract-and-run`.

**Debian or Ubuntu** — install the downloaded package with APT, then open Beamsen from the applications menu or run `beamsen`.

```bash
sudo apt install ./beamsen_0.2.1_amd64.deb
```

Remove it with `sudo apt remove beamsen`.

**Fedora and compatible RPM systems** — install with `sudo dnf install ./beamsen-0.2.1.x86_64.rpm` and remove with `sudo dnf remove beamsen`.

**Per-user installation** — unpack the archive and run the included installer as your regular user. This also works on other compatible Linux distributions.

```bash
tar -xzf beamsen-0.2.1-linux-x64.tar.gz
cd beamsen-0.2.1-linux-x64
./install.sh
```

Open **Beamsen** from the applications menu or run `~/.local/bin/beamsen`. To remove it, run `"${XDG_DATA_HOME:-$HOME/.local/share}/beamsen/uninstall.sh"`.

## Start a stream

1. Connect your computer and viewing device to the same local network.
2. Open **Beamsen** from Start, the applications menu, or the standalone download.
3. On **Windows**, search **Sources** and select a window or display. On **Linux**, the desktop picker opens when you start streaming.
4. Choose **JPEG** for a first run on trusted Wi-Fi, then click **Start streaming**. On Linux, approve the windows or displays in the picker.
5. Scan the QR code under **Connect a device** or use **Copy stream link**. To check the picture locally, click **Open viewer on this PC**.

Tap the video to show the viewer controls. **Fit** keeps the whole picture visible, **Fill** crops it to the screen, and **Screenshot** saves the current frame as a PNG. You can also switch to **Fullscreen** and check the resolution and frame rate.

**Keep the full link private.** The part after `#` grants access. Anyone with the link can watch while the stream is running. **Stop streaming** disconnects viewers and expires the link. Each new stream gets a fresh QR code.

### Connecting on Omarchy or another Linux system using UFW

[Omarchy blocks incoming connections by default](https://omarchy.org/manual/security/). If the viewer opens on your PC but your phone times out, check that both devices are on the same trusted network. Guest Wi-Fi may prevent devices from reaching each other.

1. Start streaming and click **Allow on local network** below the QR code.
2. Approve the Linux authentication prompt. It may name **Python 3**, which runs Beamsen’s [embedded firewall helper](src/ufw.py).
3. Scan the QR code. If you already scanned it, reload the viewer.

The button appears on Linux systems with UFW installed. It needs active UFW, a graphical polkit agent, `pkexec`, Python 3, `ip` and `iptables`. It works with a private IPv4 LAN address and a stream port from 1024 to 65535.

The temporary rule lets **any device on the local subnet** reach the selected TCP port on the PC’s current network interface. The private link is still required to watch. Beamsen appends the rule after existing UFW user rules and leaves saved firewall settings alone. **Remove temporary rule** closes the exception to new connections. **Stop streaming** also disconnects existing viewers. Starting another stream requires a fresh approval if the firewall still blocks it.

Beamsen requests cleanup when you stop or quit. The helper also checks for network changes. If the helper itself is forcibly killed, a UFW reload or reboot clears the temporary rule. Other firewall managers and networks with client isolation need separate configuration.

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
| **H.264** | Windows uses Media Foundation. Linux uses the OpenH264 software encoder in default builds. | Enables HTTPS automatically. The viewer needs WebCodecs with H.264 decoding. |

If you use the JPEG-only v0.2.0 Linux packages, upgrade to v0.2.1 or later for H.264 and the UFW firewall helper.

For HTTPS, choose **Set up phone certificate** and scan the setup QR code. The page includes Android and iPhone instructions for trusting the local certificate authority (CA). Only trust a CA from a computer you control. Then select **Show stream QR** and scan the stream code to watch.

The host reuses its local CA across sessions. Its certificate and private key live in the `tls` directory under the user configuration folder. Keep `ca-key.pem` private.

## Build from source

Install stable Rust with Cargo and run the commands from the repository root. The executable includes the desktop interface, CLI, and browser viewer.

### Windows

Use a Windows Rust toolchain with a resource compiler. The MSVC build uses `rc.exe` from the Windows SDK. The GNU build uses `windres`.

```powershell
cargo build --release --locked
.\target\release\beamsen.exe
```

To build the setup wizard, install NSIS 3 and run the packaging script from PowerShell. Adjust the compiler path if needed.

```powershell
.\packaging\windows\build.ps1 -MakeNSIS "${env:ProgramFiles(x86)}\NSIS\makensis.exe"
```

The default folder is `%LOCALAPPDATA%\Programs\Beamsen`. For unattended setup, pass `/S` with optional `/CLI` and `/DESKTOP` switches. For a development copy with a Start shortcut only, run [install-windows.ps1](install-windows.ps1) after building.

### Linux

Capture uses PipeWire and the ScreenCast portal. Your Wayland or X11 desktop needs a running `xdg-desktop-portal` service and a compatible desktop backend.

On Ubuntu or Debian, install the build dependencies and compile the app.

```bash
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libclang-dev libpipewire-0.3-dev libspa-0.2-dev
cargo build --release --locked
./target/release/beamsen
```

Default builds include OpenH264 from source and require a C++ compiler. For a JPEG-only Linux build, run `cargo build --release --locked --no-default-features`. To check a build, run `./target/release/beamsen share --help` and look for `h264` in the possible values for `--codec`.

Run `bash packaging/linux/install.sh` to install your local build for your account. To create the AppImage, DEB, RPM, and tar archive, install nFPM (CI uses 2.49.2), GNU tar, gzip, curl, gettext (`envsubst`), and squashfs-tools. Run `bash packaging/linux/build.sh`. The first build downloads and verifies the AppImage runtime.

### Installer artifacts

Both packaging scripts write to `target/dist/`. The [CI workflow](.github/workflows/ci.yml) collects all six files and `SHA256SUMS` into a **beamsen-release** artifact. Extract the ZIP and run `sha256sum -c SHA256SUMS` inside the extracted folder to verify it. To generate checksums locally, place both platforms' outputs in `target/dist/` and run `bash packaging/checksums.sh` from the repository root.

### Publishing a release

Update the package version in `Cargo.toml`, run `cargo check` to refresh `Cargo.lock`, and commit both files. To include release notes, add a file named for the tag, such as [`.github/releases/v0.2.1.md`](.github/releases/v0.2.1.md), to the commit. Push the release commit and a matching tag such as `v0.2.1`. GitHub Actions checks the tag against the version, tests the Windows and Linux packages, and publishes the six downloads and `SHA256SUMS` to GitHub Releases. Only a tag push triggers publication. Keep the Setup and AppImage filenames stable for the download buttons.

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
