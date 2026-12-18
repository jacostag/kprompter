<p align="center">
  <img src="assets/icons/hicolor/128x128/apps/org.kprompter.Kprompter.png" alt="Kprompter icon" width="96" height="96" />
</p>

<h1 align="center">Kprompter</h1>

<p align="center">
  <strong>A fast, lightweight native Wayland teleprompter that follows your voice.</strong><br/>
  Built for solo podcast and video recording on KDE Plasma 6 and Wayland desktops.
</p>

<p align="center">
  <img src="docs/media/demo.gif" alt="Kprompter teleprompter demo with Lorem Ipsum script" width="820" />
</p>

---

## Why Kprompter?

Kprompter sits right beneath your webcam as a translucent, GPU-accelerated Wayland overlay so you keep natural eye contact while recording podcasts, tutorials, or videos.

- **Follows Your Voice Offline:** Listens through PipeWire and smoothly scrolls as you speak using local speech recognition (English, Spanish, and Multilingual) — pauses when you pause, waits through ad-libs, and catches retakes. No cloud account or API keys required.
- **Zero-Overlap Webcam Modes (OBS-Safe):** Uses PipeWire so you can preview your camera alongside OBS at the same time — choose **Underlay**, **Docked PiP** (side-by-side so it never covers your script), or a separate movable **Detached Camera Window**.
- **Click-Through & Frosted Glass:** Keep the script on top while clicking through to OBS, DAWs, or slides underneath. Includes native KDE Plasma 6 KWin frosted blur and a system tray icon so you can never get locked out.
- **Markdown Scripts with Live Reload:** Write scripts in plain Markdown with headings for chapter jumps and `[stage cues]` highlighted without throwing off your pacing.
- **Remote Control Ready:** Works with KDE Global Shortcuts, D-Bus (`org.kprompter.Control`), and `kprompter ctl` CLI commands for Stream Decks and foot pedals.

---

## Screenshots

| Voice-Synced Overlay & Hover HUD | Non-Blocking Docked PiP |
| :---: | :---: |
| ![Voice-synced overlay](docs/media/overlay-voice-sync.png) | ![Docked PiP overlay](docs/media/overlay-docked-pip.png) |

<p align="center">
  <img src="docs/media/settings-plasma6.png" alt="KDE Plasma 6 Breeze Dark Settings Window" width="760" />
</p>

---

## Install Prebuilt Packages

Download the latest stripped release package for your distro from the [**GitHub Releases**](https://github.com/jacostag/kprompter/releases/latest) page:

### Arch Linux / CachyOS / EndeavourOS
```bash
sudo pacman -U kprompter-bin-*.pkg.tar.zst
# or the source-built Arch package:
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

### Any Linux Distro (Portable `.tar.gz`)
```bash
tar -xf kprompter-*-linux-x86_64.tar.gz
cd kprompter-*-linux-x86_64
./install.sh          # installs to ~/.local (or: sudo PREFIX=/usr ./install.sh)
```

---

## Compile and Install from Source

Kprompter is written in Rust (`edition = 2024`, Rust 1.85+ recommended) and ships a clean release profile (`strip = true`, `debug = false`, thin LTO).

### 1. Install Build Dependencies

#### Arch Linux / CachyOS / EndeavourOS
```bash
sudo pacman -S --needed base-devel rust clang cmake pkgconf pipewire wayland libxkbcommon vulkan-icd-loader
```

#### Fedora
```bash
sudo dnf install rust cargo gcc-c++ clang cmake pkgconf-pkg-config pipewire-devel wayland-devel libxkbcommon-devel vulkan-loader-devel
```

#### Debian / Ubuntu (24.04+ / Debian Trixie+)
```bash
sudo apt update
sudo apt install -y build-essential clang cmake pkg-config libpipewire-0.3-dev libclang-dev libwayland-dev libxkbcommon-dev libvulkan-dev curl
# If your distro's rustc is older than 1.85, install rustup:
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

### 2. Build (Release Mode, No Debug Info)
```bash
git clone https://github.com/jacostag/kprompter.git
cd kprompter
cargo build --release
```

### 3. Install Binary, App Icon, and `.desktop` Launcher

#### User install (`~/.local` — no root required)
```bash
install -Dm755 target/release/kprompter ~/.local/bin/kprompter
cp -r assets/icons/hicolor ~/.local/share/icons/
install -Dm644 assets/org.kprompter.Kprompter.desktop ~/.local/share/applications/org.kprompter.Kprompter.desktop
gtk-update-icon-cache -f ~/.local/share/icons/hicolor 2>/dev/null || true
kbuildsycoca6 2>/dev/null || true
```

#### System-wide install (`/usr/local`)
```bash
sudo install -Dm755 target/release/kprompter /usr/local/bin/kprompter
sudo cp -r assets/icons/hicolor /usr/local/share/icons/
sudo install -Dm644 assets/org.kprompter.Kprompter.desktop /usr/local/share/applications/org.kprompter.Kprompter.desktop
sudo gtk-update-icon-cache -f /usr/local/share/icons/hicolor 2>/dev/null || true
```

---

## Quick Start

```bash
# Open with a Markdown script
kprompter my-script.md

# Open Settings directly
kprompter --setup

# Start with offline Voice Sync enabled
kprompter --voice my-script.md

# Manage offline speech models (Silero VAD + Zipformer EN/ES/Multilingual)
kprompter models list
kprompter models download silero-vad
kprompter models download zipformer-en-int8
```

### Overlay Controls & System Tray

| Shortcut / Action | Behavior |
| --- | --- |
| `Space` | Play / Pause |
| `Left` / `Right` | Rewind / Forward 3 lines |
| `PageUp` / `PageDown` | Rewind / Forward 6 lines |
| `Up` / `Down` | Adjust manual speed (±10 WPM) |
| `[` / `]` | Jump to Previous / Next Markdown heading |
| `1`–`9` | Jump directly to Markdown heading 1–9 |
| `R` / `Home` | Restart from top with countdown |
| `C` | Toggle Click-Through mode |
| `S` | Open Settings |
| `Esc` | Hide overlay |
| `Ctrl+Q` | Quit Kprompter |
| **Tray Left-Click** | Show / Hide overlay |
| **Tray Middle-Click** | Open Settings |

### Remote Control CLI (`kprompter ctl`)

Bind any of these in **KDE System Settings → Keyboard → Shortcuts**, Stream Deck, or foot-pedal scripts:

```bash
kprompter ctl toggle-play
kprompter ctl reset
kprompter ctl speed +10
kprompter ctl prev-heading
kprompter ctl next-heading
kprompter ctl jump-heading 2
kprompter ctl webcam detached
kprompter ctl load /path/to/script.md
kprompter ctl status
```

---

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).
