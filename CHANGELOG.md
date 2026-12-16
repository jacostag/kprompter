# Changelog

All notable user-facing changes to Kprompter are documented in this file.

## [v0.1.0] - 2026-12-16

- **Native Wayland Teleprompter Overlay:** Always-on-top translucent overlay anchored right below your webcam (`wlr-layer-shell` with floating window fallback), with KWin frosted glass blur, custom text colors, themes, mirror modes for beam-splitter rigs, and click-through mode.
- **Offline Voice Sync:** Follows your voice in real time using local Silero VAD and streaming speech recognition (English, Spanish, and Multilingual models), handling pauses, ad-libs, and retakes automatically — plus smooth Manual WPM fallback.
- **OBS-Safe PipeWire Webcam Preview:** Preview your camera right inside the prompter as a dimmed/blurred underlay, a non-blocking side-by-side Docked PiP panel, or an independent movable Camera window without locking OBS out of your webcam.
- **KDE Plasma 6 Settings & System Tray:** Clean Breeze Dark settings window for editing Markdown scripts, monitoring your mic with a smooth broadcast VU meter, managing local voice models, and configuring shortcuts. Left-click the tray icon to show/hide the overlay, or middle-click to open Settings.
- **Global Shortcuts & Remote Control:** Integrates with KDE Plasma Global Shortcuts and exposes D-Bus + `kprompter ctl` commands for foot pedals, Stream Decks, and scripts.
