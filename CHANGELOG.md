# Changelog

All notable user-facing changes to Kprompter are documented in this file.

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
