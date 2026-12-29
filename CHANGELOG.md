# Changelog

All notable user-facing changes to Kprompter are documented in this file.

## [v0.4.0] - 2026-12-29

- **Multi-Model Voice Sync (Parakeet, Whisper, Moonshine & TinyASR):** Added support for multiple `sherpa-onnx` model architectures alongside the default streaming Zipformer models — **Parakeet TDT 0.6B v3** (466 MB), **Whisper Tiny EN** (113 MB), and **Moonshine Tiny EN** (103 MB) — plus the pure-Rust **TinyASR EN/ES/IT/PT** INT4 model (31 MB).
- **Custom Model URLs & Verification:** Added `custom_models` in `config.toml`, a **Custom Model or URL Override** form in **Settings → Voice Sync & Models**, and `--url` / `--arch` / `--sha256` flags on `kprompter models download <id>`. Downloads validate HTTPS URLs and run an HTTP `HEAD` preflight check before fetching.
- **Silero VAD v5/v6 Upgrade:** Updated the shared `silero-vad` download to Silero VAD v5/v6 so both `TinyASR` and `sherpa-onnx` share the same verified VAD file.
- **More Readable Shortcuts Card:** Replaced the dense shortcuts paragraph in **Settings → Shortcuts & IPC** with a 2-column grid of raised keycap badges and plain-text key names (`Left / Right`, `Up / Down`, etc.), shared with **Playback → Overlay Keyboard Controls**.

## [v0.3.0] - 2026-12-29

- **Smoother Settings Window Resizing:** Fixed lag, layout jitter, and frame stalls when resizing the Settings window with the mouse on Wayland. Kept the sidebar width steady during drag, skipped redundant double layout passes while resizing, and advertised the opaque window region so KDE Plasma composites resize frames smoothly.

## [v0.2.0] - 2026-12-27

- **Smoother Window Resizing:** Dragging to resize the Settings window and the detached Camera window is now smooth and responsive instead of choppy.
- **Eyeline Guide & Reading Width:** Added a subtle top-center eyeline notch to keep your gaze near the webcam, plus a configurable maximum reading width with a live 3-line preview in Settings → Appearance.
- **Easier Navigation & Quick Adjustments:** Press `Backspace` to rewind one sentence, `Ctrl+Up`/`Ctrl+Down` to jump between sections, `Ctrl+Scroll` or `Ctrl+±` to resize text, and `Alt+Scroll` to adjust background opacity on the fly.
- **Better Script & Camera Controls:** Settings now shows word count and estimated read time, a Recent Scripts dropdown, Prev/Next Section buttons, a Reset Defaults button, and a quick link when Voice Sync needs mic setup. Double-click the detached Camera window to mirror it, or right-click to snap it to 16:9.
- **Clearer Status Feedback:** The overlay status dot now shows voice-sync lock confidence (green = locked, amber = speaking/searching, grey = idle, red = muted), and an optional subtle border flash signals the end of the countdown.
- **Smaller Download & Faster Footprint:** Optimized the Linux release binary from 56 MB down to 46 MB.

## [v0.1.1] - 2026-12-18

- **Custom Markdown & Heading Colors:** Configure separate colors for Headings (`H1`), Subheadings (`H2`–`H6`), Bold, Italic, and Bold-Italic text in Settings → Appearance.
- **Heading Jump Shortcuts:** Press `[` / `]` to jump to the previous/next Markdown heading and `1`–`9` to jump directly to headings 1–9 in the overlay. Added `CTRL+ALT+[` and `CTRL+ALT+]` global shortcuts plus `kprompter ctl prev-heading` and `kprompter ctl next-heading`.
- **Quick Quit (`Ctrl+Q`):** Press `Ctrl+Q` from any Kprompter window (Overlay, Settings, or Detached Camera) to exit the application immediately.
- **Wayland Window App Icon:** Kprompter windows now attach the app icon directly via Wayland `xdg_toplevel_icon_v1` so it displays reliably in taskbars, docks, and Alt-Tab switchers.
- **Clearer GlobalShortcuts Guidance:** Replaced raw D-Bus portal errors in Settings with plain-English, desktop-specific tips and one-click copyable KDE, Hyprland, and Sway keybind snippets.
- **License & Release Tagging:** Switched license to `GPL-3.0-or-later` and added an automatic `latest` git tag pointing to the newest release.

## [v0.1.0] - 2026-12-16

- **Native Wayland Teleprompter Overlay:** Always-on-top translucent overlay anchored right below your webcam (`wlr-layer-shell` with floating window fallback), with KWin frosted glass blur, custom text colors, themes, mirror modes for beam-splitter rigs, and click-through mode.
- **Offline Voice Sync:** Follows your voice in real time using local Silero VAD and streaming speech recognition (English, Spanish, and Multilingual models), handling pauses, ad-libs, and retakes automatically — plus smooth Manual WPM fallback.
- **OBS-Safe PipeWire Webcam Preview:** Preview your camera right inside the prompter as a dimmed/blurred underlay, a non-blocking side-by-side Docked PiP panel, or an independent movable Camera window without locking OBS out of your webcam.
- **KDE Plasma 6 Settings & System Tray:** Clean Breeze Dark settings window for editing Markdown scripts, monitoring your mic with a smooth broadcast VU meter, managing local voice models, and configuring shortcuts. Left-click the tray icon to show/hide the overlay, or middle-click to open Settings.
- **Global Shortcuts & Remote Control:** Integrates with KDE Plasma Global Shortcuts and exposes D-Bus + `kprompter ctl` commands for foot pedals, Stream Decks, and scripts.
