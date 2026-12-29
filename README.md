<p align="center">
  <img src="assets/icons/hicolor/128x128/apps/org.kprompter.Kprompter.png" alt="Kprompter icon" width="96" height="96" />
</p>

<h1 align="center">Kprompter</h1>

<p align="center">
  <a href="https://github.com/jacostag/kprompter/actions/workflows/ci.yml"><img src="https://github.com/jacostag/kprompter/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/jacostag/kprompter/actions/workflows/release.yml"><img src="https://github.com/jacostag/kprompter/actions/workflows/release.yml/badge.svg" alt="Release" /></a>
  <a href="https://github.com/jacostag/kprompter/releases/latest"><img src="https://img.shields.io/github/v/release/jacostag/kprompter" alt="Latest release" /></a>
  <img src="https://img.shields.io/badge/MSRV-1.85-blue" alt="MSRV 1.85" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-green" alt="License: GPL-3.0-or-later" /></a>
</p>

<p align="center">
  <strong>A fast, lightweight Wayland teleprompter that follows your voice.</strong><br/>
  Built for solo podcasts and video recording on KDE Plasma 6 and Wayland.
</p>

<p align="center">
  <img src="docs/media/demo.gif" alt="Kprompter teleprompter demo with Lorem Ipsum script" width="820" />
</p>

- [Why Kprompter?](#why-kprompter)
- [Features](#features)
- [Screenshots](#screenshots)
- [Install](#install)
- [Update](#update)
- [Quick start](#quick-start)
- [Configuration](#configuration)
- [Keybindings & remote control](#keybindings--remote-control)
- [Troubleshooting](#troubleshooting)
- [License](#license)

---

## Why Kprompter?

Kprompter sits right beneath your webcam so you can read your script and keep natural eye contact while recording. Everything runs on your machine with no cloud account, no browser tab, and no fighting OBS for your camera.

| App | Native Wayland overlay | Offline voice sync | OBS-safe webcam preview | Click-through & blur | CLI / D-Bus remote control |
| --- | :---: | :---: | :---: | :---: | :---: |
| **Kprompter** | Yes | Yes (local models) | Yes (PipeWire) | Yes (KWin blur) | Yes (`kprompter ctl`) |
| Browser teleprompters | No (browser window) | Usually cloud or none | Competes for camera | No | No |
| QPrompt | Windowed app | No (manual/timer) | No | Partial | No |

---

## Features

- **Follows your voice offline:** Listens through PipeWire and scrolls as you speak using local speech models (English, Spanish, and Multilingual). Pauses when you pause and handles retakes.
- **Webcam preview without blocking OBS:** Shares your camera over PipeWire in three modes: **Underlay**, **Docked PiP** (side-by-side so it never covers your words), or a separate movable **Detached** window.
- **Click-through frosted glass:** Click right through the script into OBS, your DAW, or slides underneath. A system tray icon and small hover tab keep you from ever getting locked out.
- **Plain Markdown scripts:** Write scripts in Markdown, jump between headings like chapters, and add `[stage cues]` without throwing off your pace. Files reload automatically when saved.
- **Remote control ready:** Works with KDE Global Shortcuts, D-Bus, and `kprompter ctl` commands for Stream Decks and foot pedals.

---

## Screenshots

| Voice-Synced Overlay & Hover HUD | Non-Blocking Docked PiP |
| :---: | :---: |
| ![Voice-synced overlay](docs/media/overlay-voice-sync.png) | ![Docked PiP overlay](docs/media/overlay-docked-pip.png) |

<p align="center">
  <img src="docs/media/settings-plasma6.png" alt="KDE Plasma 6 Breeze Dark Settings Window" width="760" />
</p>

---

## Install

Download prebuilt `x86_64` packages from the [**GitHub Releases**](https://github.com/jacostag/kprompter/releases/latest) page. Every release includes a `SHA256SUMS.txt` file you can verify with `sha256sum -c SHA256SUMS.txt`.

### AppImage (any Linux distro)

```bash
chmod +x kprompter-*-x86_64.AppImage
./kprompter-*-x86_64.AppImage
```

Uses your system's PipeWire, Wayland, `libxkbcommon`, and Vulkan drivers.

### Flatpak

```bash
flatpak install --user ./kprompter-*-x86_64.flatpak
flatpak run org.kprompter.Kprompter
```

### Snap (strict confinement)

```bash
sudo snap install --dangerous ./kprompter_*_amd64.snap
```

If audio, camera, or Wayland access is blocked on a local `--dangerous` install, connect the interfaces once:

```bash
sudo snap connect kprompter:audio-record
sudo snap connect kprompter:camera
sudo snap connect kprompter:wayland
```

### Nix (`x86_64-linux`)

```bash
nix run github:jacostag/kprompter
```

`nix develop` opens a dev shell with Rust and the native libraries needed to build Kprompter. Flakes must be enabled.

### Arch Linux / CachyOS / EndeavourOS

```bash
sudo pacman -U kprompter-bin-*.pkg.tar.zst
# or the source-built package:
sudo pacman -U kprompter-[0-9]*.pkg.tar.zst
```

### Fedora

```bash
sudo dnf install ./kprompter-*.rpm
```

### Debian / Ubuntu

```bash
sudo apt install ./kprompter_*.deb
```

### Portable `.tar.gz`

```bash
tar -xf kprompter-*-linux-x86_64.tar.gz
cd kprompter-*-linux-x86_64
./install.sh          # installs to ~/.local (or: sudo PREFIX=/usr ./install.sh)
```

### From source

```bash
git clone https://github.com/jacostag/kprompter.git
cd kprompter
cargo build --release
install -Dm755 target/release/kprompter ~/.local/bin/kprompter
cp -R assets/icons/hicolor ~/.local/share/icons/
install -Dm644 assets/org.kprompter.Kprompter.desktop ~/.local/share/applications/org.kprompter.Kprompter.desktop
gtk-update-icon-cache -f ~/.local/share/icons/hicolor 2>/dev/null || true
kbuildsycoca6 2>/dev/null || true
```

<details>
<summary>Linux build dependencies</summary>

```bash
# Arch Linux / CachyOS / EndeavourOS
sudo pacman -S --needed base-devel rust clang cmake pkgconf pipewire wayland libxkbcommon vulkan-icd-loader

# Fedora
sudo dnf install rust cargo gcc-c++ clang cmake pkgconf-pkg-config pipewire-devel wayland-devel libxkbcommon-devel vulkan-loader-devel

# Debian / Ubuntu (24.04+ / Debian Trixie+)
sudo apt update
sudo apt install -y build-essential clang cmake pkg-config libpipewire-0.3-dev libclang-dev libwayland-dev libxkbcommon-dev libvulkan-dev curl
# If your distro's rustc is older than 1.85:
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

</details>

---

## Update

Download the newer release artifact and re-run the install command for your format (for example, `sudo apt install ./kprompter_*.deb`, `sudo dnf install ./kprompter-*.rpm`, `sudo pacman -U kprompter-bin-*.pkg.tar.zst`, or `flatpak install --user --reinstall ./kprompter-*-x86_64.flatpak`).

For Nix or source builds:

```bash
nix run github:jacostag/kprompter --refresh   # Nix
git pull && cargo build --release             # From source
kprompter --version
```

---

## Quick start

```bash
# Open a Markdown script
kprompter my-script.md

# Open Settings directly
kprompter --settings

# Start with offline Voice Sync enabled
kprompter --voice my-script.md

# Download speech models (Silero VAD + Zipformer, Parakeet, Whisper, Moonshine, or TinyASR)
kprompter models list
kprompter models download silero-vad
kprompter models download zipformer-en-int8
# Or the compact 31 MB multilingual TinyASR model:
kprompter models download tinyasr-en-es-it-pt
```

---

## Configuration

Settings live in `~/.config/kprompter/config.toml` and speech models in `~/.local/share/kprompter/models`. See [CONFIGURATION.md](CONFIGURATION.md) for every option and default value.

---

## Keybindings & remote control

See [KEYBINDINGS.md](KEYBINDINGS.md) for all overlay shortcuts, tray actions, CLI flags, `kprompter ctl` commands, and `kprompter models` commands.

---

## Troubleshooting

- **"GlobalShortcuts portal unavailable: An app id is required":** KDE needs the desktop file installed so the portal recognizes Kprompter. Run:
  ```bash
  install -Dm644 assets/org.kprompter.Kprompter.desktop ~/.local/share/applications/org.kprompter.Kprompter.desktop
  kbuildsycoca6 2>/dev/null || true
  ```
  You can also bind `kprompter ctl` commands directly in **KDE System Settings → Keyboard → Shortcuts**.
- **Snap cannot access mic, camera, or Wayland:** Run the `sudo snap connect` commands listed in the [Snap install section](#snap-strict-confinement).
- **Config file got into a bad state:** Kprompter falls back to defaults and prints a warning. Delete or edit `~/.config/kprompter/config.toml` to reset.
- **Debugging a crash or device issue:** Run `RUST_LOG=kprompter=debug kprompter` and include the output plus `kprompter --version` in a [bug report](.github/ISSUE_TEMPLATE/bug_report.yml).

---

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).
