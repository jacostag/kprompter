# Technical Specification: Kprompter — Native Wayland Voice-Synced Teleprompter

## 1. Overview & Objectives

### 1.1 Purpose

**Kprompter** (`kprompter`) is a fast, lightweight, ultra-low-latency, native Linux/Wayland teleprompter built for **solo podcast and video recording**. It renders Markdown scripts and dynamically synchronizes scroll velocity (accelerating, slowing, pausing, skipping, and recovering from retakes) in real time based on **what the speaker is actually saying**, with an optional low-overhead live webcam feed that coexists cleanly with OBS Studio.

### 1.2 Hard Constraints

- **Platform:** Linux, Wayland-native only (no X11/XWayland dependency).
- **Desktop Environments:** All major Wayland compositors supported via standards-based fallbacks; **KDE Plasma 6 (KWin)** is the primary target and receives first-class shell, tray, and compositor integration.
- **Zero Web Technologies:** Strictly no Electron, Tauri/WebView, CEF, or embedded JS runtimes.
- **Resource Profile:** Minimal resident memory (outside of loaded speech model weights), low idle CPU, zero GPU contention with OBS encoding, smooth vsync-locked rendering (60–144+ FPS), and sub-180ms speech-to-scroll reaction latency.

---

## 2. Technology Stack Selection

The chosen stack is a **single native Rust binary**.

### 2.1 Language Rationale

- **Why Rust:**
  - First-class, zero-overhead Wayland client bindings (`wayland-client`, `smithay-client-toolkit`) without pulling in a heavy widget toolkit for the always-on overlay.
  - Direct, safe bindings to PipeWire (`pipewire-rs`), XDG Portals (`ashpd`), System Tray (`ksni`), lock-free SPSC ring buffers (`ringbuf`), and `sherpa-onnx`.
  - Memory safety across concurrent real-time audio, video, inference, and GPU threads without garbage collection pauses (which eliminates **Go** for deterministic real-time audio/vsync jitter budgets).
  - Faster iteration and safer string/Unicode/Markdown handling than **C** or **Zig**.
- **Why not Qt6/QML (C++):** QtQuick handles KDE Plasma 6 well, but pulls in ~60–120 MB of toolkit overhead and adds abstraction layers over raw `wl_surface` input-region control. A direct GPU-rendered Rust overlay stays under **~25–40 MB RAM** (excluding ASR model weights), while on-demand `egui-wgpu` provides a fast, zero-bloat Setup/Settings UI that tears down its resources when closed.

### 2.2 Core Subsystems Stack

| Subsystem                 | Component                                                      | Notes                                                                                                                               |
| :------------------------ | :------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------- |
| **Windowing / Shell**     | `smithay-client-toolkit` (SCTK)                                | Direct Wayland protocol control (`wlr-layer-shell` + `xdg-shell` + `wl_output` pinning).                                            |
| **GPU Rendering**         | `wgpu` (Vulkan/GL backend)                                     | Hardware-accelerated text, edge fade masks, YUV→RGB webcam shader, sub-pixel scroll, beam-splitter flip.                            |
| **Text Shaping & Layout** | `cosmic-text` + `glyphon`                                      | Proper kerning, bold/italic/heading glyph atlas caching on GPU.                                                                     |
| **Setup UI & Hover HUD**  | `egui` + `egui-wgpu` (on-demand)                               | Shares the existing `wgpu` device for Setup/Settings, quick-edit box, live mic VU meter, and hover controls; torn down when closed. |
| **System Tray**           | `ksni` (`StatusNotifierItem`)                                  | Native Plasma 6 tray icon to toggle Overlay, Click-Through, Play/Pause, and Setup (escape hatch if shortcuts are forgotten).        |
| **Markdown & File Watch** | `pulldown-cmark` + `notify` (inotify)                          | Zero-allocation CommonMark subset parser + live-reload on external editor save while preserving scroll anchor.                      |
| **Audio Capture**         | `pipewire-rs`                                                  | Native low-latency 16 kHz PCM capture directly from PipeWire graph with explicit source selection + VU meter.                       |
| **VAD + Streaming ASR**   | `sherpa-onnx` (Silero VAD + INT8 Streaming Zipformer)          | Local, offline, CPU-first (2 threads) streaming token emission; English default + pluggable language models.                        |
| **Webcam Capture (Ph 3)** | `ashpd` (XDG Camera Portal) + `pipewire-rs` (V4L2 fallback)    | PipeWire-first for multi-consumer coexistence with OBS; `NV12` `Queue::write_texture` + GPU YUV→RGB shader.                         |
| **IPC & Shortcuts**       | `zbus` (D-Bus `org.kprompter.Control`) + `ashpd` GlobalShortcuts | Wayland-compliant global hotkeys on Plasma 6 + `kprompter ctl` CLI for universal compositor bindings.                               |

---

## 3. System Architecture & Threading Model

To prevent inference spikes or camera I/O from causing dropped frames on the teleprompter scroll, Kprompter uses a **4-thread decoupled pipeline** connected via lock-free queues:

```
┌────────────────────────┐      SPSC RingBuffer       ┌──────────────────────────────┐
│  1. Audio Thread (RT)  │ ───(16kHz mono f32 PCM)──▶ │ 2. Speech & Alignment Thread │
│  PipeWire Audio Stream │                            │ Silero VAD → Streaming ASR   │
│  + Peak/RMS VU Atomic  │                            │ → Script-Constrained Aligner │
└────────────────────────┘                            └──────────────┬───────────────┘
                                                                     │ Atomic / Lock-free
                                                                     │ CursorState (WordIdx, WPM, Confidence)
                                                                     ▼
┌────────────────────────┐   NV12 Latest Frame        ┌──────────────────────────────┐
│  3. Video Thread       │ ───────(Triple Buffer)───▶ │ 4. Main / Render Thread      │
│  PipeWire Video Stream │                            │ Wayland Event Loop (vsync)   │
│  (Active only when ON) │                            │ Smooth Kinematics + GPU Draw │
└────────────────────────┘                            │ + On-Demand egui Setup/HUD   │
                                                      └──────────────────────────────┘
```

### Thread Responsibilities

1. **Audio Thread (Real-Time Priority):** Receives 10–20ms PipeWire audio buffers, converts/resamples to 16 kHz mono `f32` if needed, updates an atomic RMS/peak level for the Setup VU meter, and pushes samples into a pre-allocated lock-free SPSC ring buffer. Never allocates or locks.
2. **Speech & Alignment Thread:** Consumes 16 kHz chunks, runs Silero VAD + Streaming ASR inference (2 CPU threads, INT8 quantized), runs the Script-Constrained Aligner (including backward retake & forward skip recovery), and atomically publishes a lightweight `CursorState` struct (`target_word_index`, `speaking_rate_wpm`, `is_speaking`, `confidence`, `timestamp`).
3. **Video Thread (Active only when webcam enabled — Phase 3):** Negotiates PipeWire video stream (`NV12` preferred so Kprompter shares the camera cleanly alongside OBS), drops stale frames if rendering falls behind (latest-frame triple-buffer), and signals readiness for `wgpu::Queue::write_texture` upload.
4. **Main / Render Thread:** Drives the Wayland event loop (`wl_display`), handles keyboard/pointer/D-Bus/tray events, runs the **120Hz Smooth Kinematics Controller**, uploads latest webcam `NV12` planes when active, renders the overlay (and on-demand `egui-wgpu` HUD/Setup window), and submits GPU draw calls synchronized strictly to `wl_surface::frame` callbacks.

---

## 4. Wayland & Desktop Environment Integration

### 4.1 Dual-Shell Windowing & Monitor Pinning

Because compositor protocol support and screencast-hiding rules differ across Linux DEs, Kprompter probes globals at startup and supports two overlay shell modes:

1. **Primary Mode — `zwlr_layer_shell_v1` (KDE Plasma 6 / KWin, COSMIC, Sway, Hyprland, Niri, River, Labwc):**
   - KWin in KDE Plasma 6 natively implements `wlr-layer-shell-unstable-v1`.
   - Creates a `layer_surface` on `Layer::Overlay` (or `Layer::Top` to stay beneath system lock screens/critical notifications).
   - **Multi-Monitor Output Pinning:** Binds explicitly to the user's chosen `wl_output` (identified by output name/description and persisted in `config.toml`) so the overlay always appears on the monitor with the physical webcam, anchored `TOP` with configurable width, height, and X/Y margin offsets, and `exclusive_zone = -1`.
   - **Interactive by Default + Manual Drag/Resize:** Because `wlr-layer-shell` has no compositor `interactive_move`/`interactive_resize`, Overlay Mode starts **interactive** and supports smooth pointer dragging and edge resizing by updating `zwlr_layer_surface_v1::set_margin` and `set_size` throttled strictly to `wl_surface::frame` callbacks.
   - **Click-Through Mode with Persistent Corner Pill:** Toggled via global shortcut, D-Bus CLI, or tray icon. Because committing an empty `wl_region` blocks pointer hover events (which would prevent an auto-hiding bar from appearing), click-through mode keeps a **tiny persistent clickable corner pill** (e.g., 28×20px) in `wl_surface::set_input_region` while passing clicks everywhere else through to windows underneath. Hovering or clicking the pill dynamically expands the input region to show the floating HUD, and collapses back on pointer leave.
2. **Fallback & Screencast-Privacy Mode — `xdg_shell` (`xdg_toplevel`):**
   - Automatically selected on GNOME/Mutter and compositors without `wlr-layer-shell`.
   - Also exposed as an **explicit user-selectable mode on KDE Plasma 6** (frameless translucent floating `xdg_toplevel` with `app_id = org.kprompter.Kprompter`) in case KWin's "Hide from screencast" window rule matches `xdg_toplevel` more reliably than `wlr-layer-shell` surfaces.

### 4.2 KDE Plasma 6 Specific Enhancements

- **System Tray (`StatusNotifierItem` via `ksni`):** Always-accessible Plasma tray menu for Show/Hide Overlay, Play/Pause Sync, Toggle Click-Through, Open Setup, and Quit.
- **Frosted Backdrop Blur:** Probe `org_kde_kwin_blur_manager`; when enabled by user, apply a blur region behind the teleprompter background surface for readability over busy desktops.
- **VSync & Smooth Pacing:** Listen to `wl_surface::frame` callbacks and optionally `wp_commit_timing_v1` (supported in KWin 6) for jitter-free frame pacing on high-refresh/VRR monitors.
- **Screen-Share Privacy Verification:** Provide a documented KWin Window Rule preset ("Exclude from capture" / hide from screencast matching `org.kprompter.Kprompter`), verified via an early Plasma 6 spike against both `wlr-layer-shell` and the optional `xdg_toplevel` overlay mode.

### 4.3 HiDPI & Color

- Implement `wp_fractional_scale_v1` + `wp_viewporter` for crisp fractional scaling (125%, 150%) on Plasma 6 without blurry upscaling.
- Use premultiplied alpha (`RGBA8` / `BGRA8`) surface formats for clean compositor alpha blending.

---

## 5. Markdown Engine & Teleprompter Display

### 5.1 Supported Markdown Subset

Optimized for rapid reading during podcast and video recording—not a full document browser:

- **Headings (`# H1` – `###### H6`):** Scaled typography (e.g., 1.6×, 1.35×, 1.15× of base font size) + distinct accent color/underline as visual section anchors.
- **Inline Emphasis:** `**bold**`, `*italic*`, `***bold italic***` mapped directly to font weight/style variants.
- **Links (`[label](https://...)`):** Rendered cleanly as `label`; the URL target is stripped from spoken tokens so the aligner never stalls on URLs.
- **Structural Elements:** Paragraphs, soft/hard line breaks, bullet/numbered lists (indented), blockquotes (vertical accent bar), and horizontal rules (`---`) as wide visual dividers.
- **Non-Spoken Stage Cues:** Text inside `[...]` (e.g., `[PAUSE]`, `[B-ROLL]`, `[SMILE]`), HTML comments (`<!-- notes -->`), and optionally blockquotes are flagged `is_spoken = false`, rendered with distinct muted/accent styling, and skipped by the speech aligner.

### 5.2 Layout-to-Word Index Mapping & Spoken-Form Normalization

During Markdown parsing + text shaping (triggered only on load, edit, live-reload, font-size change, or window resize):

1. Strip formatting markers and run a **pluggable, language-aware Spoken-Form Normalizer** to produce a flat array of **`ScriptToken`s**:
   - `token_id: u32`
   - `display_span: Range<usize>` (for highlighting/dimming without re-layout)
   - `spoken_variants: SmallVec<[String; 2]>` — handles real-world spoken forms that ASR emits:
     - Contractions: `"don't"` → `["dont", "do not"]`
     - Numbers & years: `"2026"` → `["twenty twenty six", "two thousand twenty six"]`
     - Currency & percentages: `"$4.5M"` → `["four point five million dollars"]`, `"15%"` → `["fifteen percent"]`
     - Acronyms & tech terms: `"API"` → `["a p i", "api"]`, `"v2.1"` → `["version two point one", "v two point one"]`
   - `phonetic_keys: SmallVec<[u32; 2]>` (compact Double Metaphone / Soundex hashes per variant for fast fuzzy fallback)
   - `y_top: f32`, `y_bottom: f32` (exact vertical pixel coordinates in the shaped layout)
   - `is_spoken: bool` (false for comments/stage cues/URLs)
2. Every shaped glyph run references its `token_id`, enabling optional **active-word highlighting** or dimmed-past-text styling with zero re-layout cost.
3. On external file live-reload, diff/match the previous anchor token context into the updated token array so the speaker does not lose their scroll position when tweaking a line.

### 5.3 Visual & Readability Features

- **Reading Line / Eye-Line Marker:** High-visibility golden-yellow horizontal anchor with subtle glow at a configurable vertical position (default: top 25–30% of viewport) aligned closely with the physical webcam lens.
- **Progress & Remaining Time Readout:** Subtle, unobtrusive corner indicator (e.g., `42% • ~2:15 left`) dynamically estimated from the speaker's rolling WPM (or configured manual WPM).
- **Large Red 3-2-1 Countdown:** Prominent centered red countdown overlay that always appears on take restart (`R` / `Home` / HUD `Reset`), optionally appears on initial start, and offers an opt-in setting to also count down when resuming after a manual pause.
- **Edge Fade Masks:** GPU shader alpha-fade at the top and bottom 10% of the text viewport so lines appear/disappear gracefully.
- **Color Themes:** High-contrast dark translucent default (`#000000` at 78% opacity, `#F5F5F5` text, `#FFD166` headings), light mode, chroma-key modes, and fully configurable font family/size/line-height/margins.
- **Beam-Splitter Mirroring:** Optional horizontal and/or vertical text flip via a single projection matrix flip in the GPU vertex shader for physical glass teleprompters.

---

## 6. Real-Time Speech Synchronization Engine

Simple audio-volume (VAD) scrolling drifts immediately when speech cadence varies; pure offline Whisper has >1.5s latency. Kprompter uses a **Two-Stage Streaming + Script-Constrained Alignment** pipeline tuned specifically for **solo podcast and video recording**.

### 6.1 Stage 1: Acoustic Front-End & Streaming ASR

1. **Voice Activity Detection (Silero VAD):**
   - Runs on 30ms frames (~<1ms CPU).
   - Immediately sets `is_speaking = false` after ~150–250ms of trailing silence so the teleprompter pauses cleanly during breaths or dramatic pauses.
2. **Streaming ASR (`sherpa-onnx`):**
   - Uses a **Streaming Transducer** model (default: INT8 quantized **Streaming Zipformer English**) with a **pluggable model registry** supporting additional languages (e.g., Spanish, multilingual Zipformer/Paraformer) selectable per script or profile.
   - Emits partial hypothesis tokens every **40–100ms** with ~100–150ms acoustic latency.
   - **Compute & Linking Policy:**
     - _CPU-First Default:_ Runs on 2 CPU threads (<10–15% of one modern core, ~80–150 MB RAM depending on model), keeping **zero GPU contention** with OBS hardware video encoding.
     - _Runtime Linking:_ Supports linking system or bundled `libonnxruntime` / `libsherpa-onnx-c-api` so Arch/CachyOS and cross-distro builds remain straightforward.
     - _On-Demand Model Delivery:_ Models are downloaded and SHA-256 verified on demand into `~/.local/share/kprompter/models/`. Kprompter launches and works immediately in **Manual WPM mode** even before any ASR model is downloaded.
     - _Optional GPU EP (Future):_ Configurable ONNX Runtime Execution Provider (CUDA / ROCm / OpenVINO) as an opt-in power-user toggle.
   - **Hotwords / Context Biasing:** Where supported by the recognizer, inject rare proper nouns, brand names, or acronyms extracted from the loaded Markdown script to boost recognition accuracy.

### 6.2 Stage 2: Script-Constrained Monotonic Aligner

Rather than transcribing speech freely, the aligner solves a **constrained sequence alignment** problem: _"Where in the known script is the speaker right now?"_

- **Sliding Tail Buffer:** Keep the last $N = 12$ recognized words emitted by the streaming ASR (normalized).
- **Three Search Windows around Current Anchor `cursor_idx`:**
  1. **Active Local Window:** `[cursor_idx - 2, cursor_idx + 20]` spoken tokens (evaluated on every ASR partial update).
  2. **Backward Retake Window (Solo Recording Take-2 Recovery):** `[cursor_idx - 30, cursor_idx - 3]` spoken tokens — evaluated when local matching fails for **>1.0s** and **≥3 consecutive tokens** match behind with high confidence. Handles the common recording pattern of stumbling mid-sentence and restarting the sentence from the top.
  3. **Forward Skip Window:** `[cursor_idx + 21, cursor_idx + 120]` spoken tokens — evaluated when local matching fails for **>1.5s** and **≥3 consecutive tokens** match ahead with high confidence.
- **Scoring Algorithm:**
  - Lightweight **Needleman-Wunsch / Weighted Edit Distance** DP pass over the active window (~22 × 12 = 264 cells, taking **<20 microseconds**).
  - Match cost hierarchy: Exact normalized `spoken_variant` match > Phonetic key match (handles homophones & minor ASR mishearings like _"their/there"_, _"cite/site"_) > Character Levenshtein similarity ≥ 0.75.
  - Slight monotonic forward bias (`cursor_idx + 1..3`) inside the Active Local Window to prevent backward jitter on repeated common words (_"the"_, _"and"_).

### 6.3 Edge-Case Behavior Specification

| Scenario                               | System Behavior                                                                                                                                                                     |
| :------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Speaker slows down / pauses**        | ASR stops advancing; VAD drops → target velocity decays smoothly to `0 px/s`.                                                                                                       |
| **Speaker speeds up**                  | Aligner advances `cursor_idx` faster; speaking-rate EMA updates upward; kinematics controller accelerates smoothly to match.                                                        |
| **Ad-libbing / going off-script**      | ASR produces words with low alignment score inside Local Window → Aligner holds `cursor_idx` steady (freezes scroll) rather than drifting away.                                     |
| **Stumble / Retake ("take 2")**        | Speaker restarts a sentence → Local Window fails >1.0s while ≥3 consecutive tokens match in Backward Retake Window → cursor smoothly rewinds to the restarted line and re-locks.    |
| **Returning to script after ad-lib**   | As soon as 2–3 consecutive words match inside Local or Recovery Window, Aligner locks back onto the matched token and smoothly catches up.                                          |
| **Skipping a paragraph**               | If Local Window fails for >1.5s while ≥3 consecutive tokens match in Forward Skip Window with high confidence, cursor smoothly fast-scrolls to the new section.                     |
| **Manual Scroll / Rewind / Jump**      | User scroll wheel, rewind/forward hotkeys (`Left`/`Right`, `PageUp`/`PageDown`), or HUD `<<` immediately updates `cursor_idx` to the reading line and clears the ASR tail buffer.    |

### 6.4 Smooth Scroll Kinematics (60–144Hz)

Because ASR updates arrive discretely (~every 60–100ms), jumping directly to `token.y_top` would look jittery.

- Maintain a continuous floating-point `scroll_y` updated every vsync frame (`dt`).
- Compute `target_y` from `tokens[cursor_idx].y_top` minus the configured `reading_line_offset`.
- Combine a **critically damped spring** (pulling `scroll_y` toward `target_y` without overshoot) with a **micro-predictive feedforward velocity** derived from the speaker's rolling WPM while `is_speaking == true`.
- In **Manual WPM Mode** (first-class fallback/non-mic mode), advance `scroll_y` smoothly at `wpm_to_px_per_sec(configured_wpm)` with Spacebar pause/resume and Up/Down speed steps.

---

## 7. Webcam Subsystem (Optional Phase 3 Module)

Disabled by default (zero camera/GPU overhead when off). Toggled via UI button, tray menu, CLI flag, or global shortcut.

### 7.1 Capture Pipeline (OBS-Friendly)

1. **Primary Path (Multi-Consumer & Sandbox-Safe):** Request camera access via **`xdg-desktop-portal` (`org.freedesktop.portal.Camera`)**, obtaining a PipeWire file descriptor and node ID, then open a `pw_stream` via `pipewire-rs`. Using PipeWire allows **Kprompter and OBS Studio to read the same physical camera simultaneously** without V4L2 exclusive-lock conflicts.
2. **Fallback Path:** Direct **V4L2** (`/dev/video*`) capture only when PipeWire camera routing is unavailable on minimal compositors.

### 7.2 Reliable Cross-GPU Video Path

To avoid fragile unsafe `wgpu_hal` `DMA-BUF` / DRM-modifier interop across AMD/Intel/Nvidia drivers and `wgpu` upgrades:

- Negotiate raw `NV12` (preferred) or `YUYV`/`BGRx` frames from PipeWire at 720p@30fps by default.
- Upload the `Y` and `UV` planes into pre-allocated `wgpu` textures via `wgpu::Queue::write_texture` (~1.3 MB/frame ≈ ~40 MB/s at 720p@30fps, <1% CPU) and perform **YUV → RGB**, self-view horizontal mirror, dim scrim, and optional blur in a lightweight fragment shader.
- _MJPEG Fallback:_ If the camera only exposes `MJPEG` at the requested resolution/FPS, decode on the Video Thread (via `libjpeg-turbo`) into the staging buffer.
- _Future Optional Optimization:_ True compositor zero-copy via `wl_subsurface` + `zwp_linux_dmabuf_v1` may be considered later only if profiling demonstrates a need (noting that compositor subsurfaces limit custom shader effects on the video feed).

### 7.3 Webcam Presentation Modes

- **Off:** No camera initialized.
- **Background Underlay:** Webcam renders full-bleed inside the teleprompter window behind the semi-transparent dark scrim and scrolling Markdown text (ideal for checking framing while maintaining lens eye contact).
- **Picture-in-Picture (PiP):** Small rounded-corner feed docked to the bottom or side of the teleprompter surface.
- **Controls:** Resolution/FPS selector (default 720p@30fps), horizontal self-view mirror toggle, background dim/blur slider.

---

## 8. Non-Functional Requirements & Resource Budgets

| Metric                                              | Target Budget                                                              |
| :-------------------------------------------------- | :------------------------------------------------------------------------- |
| **Speech-to-Visual-Reaction Latency**               | **< 180 ms** (Audio capture → VAD/ASR → Aligner → next vsync frame)        |
| **Manual Scroll / Hotkey Latency**                  | **< 16 ms** (next frame)                                                   |
| **Memory (Idle Overlay, Setup closed, no ASR)**     | **< 40 MB RSS**                                                            |
| **Memory (Active with INT8 Streaming ASR + VAD)**   | **< 250 MB RSS** (model-dependent; INT8 models preferred)                  |
| **Memory (With 720p30 Webcam Active)**              | **+30–50 MB** (pre-allocated `NV12` staging/triple buffers + GPU textures) |
| **CPU Usage (Active Prompting, 2-thread CPU ASR)**  | **< 15% total** on a modern 8-core CPU (zero GPU contention with OBS)      |
| **GPU Usage**                                       | **< 5%** (simple textured quads + single YUV shader pass)                  |
| **Frame Pacing**                                    | Zero dropped frames at monitor refresh rate (60Hz / 120Hz / 144Hz)         |

---

## 9. User Experience, Controls & Configuration

### 9.1 Script Input & Authoring Workflow

- **External `.md` Files (Primary):** Load via XDG FileChooser portal, drag-and-drop (`wl_data_device`), or CLI path (`kprompter episode-12.md`). Live-reloads automatically on save (`notify`/inotify) while preserving the current reading position.
- **Clipboard Paste & `stdin`:** One-click "Paste from Clipboard" in Setup Mode or `cat script.md | kprompter -` for rapid ad-hoc takes.
- **Quick-Edit Box in Setup Mode:** Lightweight multi-line Markdown text editor (`egui`) inside Setup Mode for fast last-minute phrasing edits before hitting Record (with Save / Save As when backed by a file).

### 9.2 Application Modes

1. **Settings Window (On-Demand Two-Tab `xdg_toplevel` Window rendered via `egui-wgpu`):**
   - Lazily created when opened (`S`, HUD `Settings`, Tray `Open Settings…`, or `--settings` / `--setup`) and torn down on close to free UI resources.
   - **Tab 1 — Script (Main / Default):** Spacious Markdown quick-edit buffer, XDG FileChooser `.md` loader, one-click clipboard paste, Apply, and Save to File controls.
   - **Tab 2 — Configuration:**
     - Target monitor (`wl_output`) selector, overlay shell mode (`wlr-layer-shell` vs `xdg_toplevel`), font/theme/opacity/margin/mirror controls.
     - Playback & Countdown controls (Manual WPM speed, countdown seconds, countdown on start, **countdown after manual pause**, progress/ETA toggle).
     - PipeWire mic selector + **live VU meter** (to verify input gain and prevent recording silence or the wrong source).
     - Voice Sync & ASR Models: clear **Silero VAD (`Active (Always On)`)** status alongside the ASR language/model selector & on-demand model downloader (with progress bar & SHA-256 verification), and Webcam settings (Phase 3).
2. **Teleprompter Overlay Mode (`wlr-layer-shell` primary / `xdg_toplevel` fallback):**
   - Minimalist translucent HUD anchored near top-center of the pinned monitor (directly under the webcam), **interactive by default** (draggable/resizable/scrollable).
   - Subtle floating control HUD (`egui-wgpu`) on hover (Play/Pause, Rewind `<<`, Reset + Countdown, Voice vs. Manual WPM toggle, Mic Mute, Speed +/-, Toggle Click-Through, Settings, Hide Overlay).
   - In Click-Through mode, a tiny persistent corner pill remains clickable/hoverable to re-open the HUD at any time.

### 9.3 Global Shortcuts, Tray & IPC (Wayland-Compliant)

Because Wayland intentionally blocks applications from sniffing global keystrokes:

- **Plasma 6 Tray Icon (`StatusNotifierItem` via `ksni`):** Quick menu for Show/Hide, Play/Pause, Toggle Click-Through, Open Settings, and Quit.
- **`xdg-desktop-portal` GlobalShortcuts (`org.freedesktop.portal.GlobalShortcuts`):** Native Plasma 6 global hotkeys for Play/Pause, Reset, Speed +/-, Toggle Click-Through, and Toggle Overlay.
- **D-Bus & CLI Control:** Expose `org.kprompter.Control` over session D-Bus + CLI subcommands (`kprompter ctl pause`, `toggle-clickthrough`, `reset`, `jump-heading 2`, `load /path/to/script.md`) so users on any compositor (Plasma custom shortcuts, Sway, Hyprland, Stream Deck / foot pedals) can bind controls reliably.

### 9.4 Configuration & Persistence

- XDG-compliant TOML config (`~/.config/kprompter/config.toml`) storing visual preferences, pinned `wl_output` name + geometry/margins, shell mode, selected audio/video PipeWire nodes, active ASR model, countdown preference, and keybindings.
- Verified ASR models stored under `~/.local/share/kprompter/models/` managed via both Setup UI and `kprompter models` CLI commands.

---

## 10. Phased Delivery Plan

- **Phase 1 — Wayland Overlay, Markdown Renderer & Production Manual Mode:**
  `wlr-layer-shell` + `xdg_toplevel` fallback/privacy toggle, `wl_output` monitor pinning, smooth frame-throttled manual drag/resize, click-through with persistent corner pill, `ksni` tray icon, GPU Markdown renderer (`H1–H6`, bold/italic, links, stage cues, edge fade masks, progress/ETA, 3-2-1 countdown), on-demand `egui-wgpu` Setup window (quick-edit, clipboard paste/`stdin`, live-reload), and first-class **Manual WPM auto-scroll mode**.
- **Phase 2 — PipeWire Audio, Spoken-Form Normalizer & Voice-Sync Aligner:**
  PipeWire 16 kHz capture + live VU meter, CPU-first INT8 `sherpa-onnx` (Silero VAD + Streaming Zipformer EN default + pluggable language model downloader/verifier), spoken-form normalizer (numbers/currency/acronyms/links), Script-Constrained Aligner (active local window + backward retake recovery + forward skip recovery), and 120Hz Smooth Kinematics Controller.
- **Phase 3 — OBS-Safe Webcam, Plasma Polish & IPC:**
  XDG Camera Portal + PipeWire multi-consumer `NV12` capture (`Queue::write_texture` + GPU YUV→RGB shader), Background Underlay & PiP webcam modes, KWin frosted blur (`org_kde_kwin_blur_manager`), beam-splitter H/V mirror mode, and `GlobalShortcuts` portal + `org.kprompter.Control` D-Bus / `kprompter ctl` CLI.

---

## 11. Resolved Design Decisions

1. **Primary Use Case:** Solo podcast and video recording (optimizing for continuous speech tracking, natural pause decay, and automatic backward retake recovery).
2. **Languages:** English INT8 streaming model by default, with a pluggable model manager for additional languages (e.g., Spanish, multilingual) and language-aware spoken-form normalization.
3. **UI & Controls Architecture:** Single Rust binary — pure `SCTK + wgpu + glyphon` overlay, on-demand `egui-wgpu` for Setup/Settings & hover HUD (torn down when closed), plus a `StatusNotifierItem` (`ksni`) tray icon.
4. **Overlay Interaction & Privacy:** Interactive by default on a pinned monitor; click-through keeps a tiny persistent clickable corner pill (solving the empty-`wl_region` hover conflict); explicit `xdg_toplevel` overlay option included for KWin screencast-exclusion reliability.
5. **Webcam Strategy:** Phase 3, off by default, PipeWire-first for OBS coexistence, using reliable `NV12` `Queue::write_texture` + GPU YUV→RGB shader instead of fragile `wgpu_hal` `DMA-BUF` interop.
6. **Script Authoring:** External `.md` with live-reload + clipboard paste/`stdin` + lightweight quick-edit box in Setup Mode, paired with Manual WPM mode, progress/ETA readout, and optional 3-2-1 countdown.
7. **ASR Runtime & Packaging:** CPU-first INT8 `sherpa-onnx` (2 threads, zero GPU contention with OBS), linking system or bundled `libonnxruntime`, with verified on-demand model downloads into `~/.local/share/kprompter/models/`.
