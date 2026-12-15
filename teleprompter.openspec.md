# Technical Specification: Native Wayland Voice-Synced Teleprompter

## 1. Overview & Objectives

### 1.1 Purpose

A lightweight, ultra-low-latency, native Linux/Wayland teleprompter application that renders Markdown scripts and dynamically synchronizes scroll velocity (accelerating, slowing, pausing, and recovering) in real time based on **what the speaker is actually saying**, with an optional low-overhead live webcam feed.

### 1.2 Hard Constraints

- **Platform:** Linux, Wayland-native only (no X11/XWayland dependency).
- **Desktop Environments:** All major Wayland compositors supported via standards-based fallbacks; **KDE Plasma 6 (KWin)** is the primary target and receives first-class shell/compositor integration.
- **Zero Web Technologies:** Strictly no Electron, Tauri/WebView, CEF, or embedded JS runtimes.
- **Resource Profile:** Minimal resident memory (outside of loaded speech model weights), low idle CPU, smooth vsync-locked rendering (60–144+ FPS), and sub-200ms speech-to-scroll reaction latency.

---

## 2. Technology Stack Selection

The recommended stack is **Rust**

### 2.1 Language Rationale

- **Why Rust (Recommended):**
  - First-class, zero-overhead Wayland client bindings (`wayland-client`, `smithay-client-toolkit`) without needing a heavy widget toolkit.
  - Direct, safe bindings to PipeWire (`pipewire-rs`), XDG Portals (`ashpd`), lock-free SPSC ring buffers (`ringbuf`), and `sherpa-onnx` (`sherpa-onnx` crate).
  - Memory safety across concurrent real-time audio, video, inference, and GPU threads without garbage collection pauses (which eliminates **Go** for deterministic real-time audio/vsync jitter budgets).
  - Faster iteration and safer string/Unicode/Markdown handling than **C** or **Zig** (though Zig remains viable as a C-ABI wrapper around `libwayland-client`, `libpipewire`, and `sherpa-onnx` C API if a custom C-only dependency tree is preferred).
- **Why not Qt6/QML (C++) as the default:** QtQuick handles KDE Plasma 6 well, but pulls in ~60–120 MB of toolkit overhead and adds abstraction layers over raw `wl_surface` input-region and `DMA-BUF` webcam texture pipelines. A direct GPU-rendered Rust surface stays under **~25–40 MB RAM** (excluding ASR model weights).

### 2.2 Core Subsystems Stack

| Subsystem                 | Recommended Component                                            | Notes                                                                                                        |
| :------------------------ | :--------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------- |
| **Windowing / Shell**     | `smithay-client-toolkit` (SCTK)                                  | Direct Wayland protocol control (`wlr-layer-shell` + `xdg-shell`).                                           |
| **GPU Rendering**         | `wgpu` (Vulkan/GL backend) or raw OpenGL ES 3.0 (`glow`)         | Hardware-accelerated text, gradients, YUV→RGB webcam shader, sub-pixel scroll.                               |
| **Text Shaping & Layout** | `cosmic-text` (or `pango` + `harfbuzz`) + `glyphon`              | Proper kerning, bold/italic/heading glyph atlas caching on GPU.                                              |
| **Markdown Parser**       | `pulldown-cmark`                                                 | Zero-allocation pull parser for CommonMark subset.                                                           |
| **Audio Capture**         | `pipewire-rs`                                                    | Native low-latency 16 kHz PCM capture directly from PipeWire graph.                                          |
| **VAD + Streaming ASR**   | `sherpa-onnx` (Silero VAD + Streaming Zipformer / FastConformer) | Local, offline, streaming token emission with low CPU usage (~1–2 cores) or optional GPU execution provider. |
| **Webcam Capture**        | `ashpd` (XDG Camera Portal) + `pipewire-rs` (V4L2 fallback)      | Portal-compliant capture with zero-copy `DMA-BUF` frame sharing.                                             |

---

## 3. System Architecture & Threading Model

To prevent inference spikes or camera I/O from causing dropped frames on the teleprompter scroll, the application uses a **4-thread decoupled pipeline** connected via lock-free queues:

```
┌────────────────────────┐      SPSC RingBuffer       ┌──────────────────────────────┐
│  1. Audio Thread (RT)  │ ───(16kHz mono f32 PCM)──▶ │ 2. Speech & Alignment Thread │
│  PipeWire Audio Stream │                            │ Silero VAD → Streaming ASR   │
└────────────────────────┘                            │ → Fuzzy Script Cursor Aligner│
                                                      └──────────────┬───────────────┘
                                                                     │ Atomic / Lock-free
                                                                     │ CursorState (WordIdx, WPM, Confidence)
                                                                     ▼
┌────────────────────────┐   DMA-BUF / Latest Frame   ┌──────────────────────────────┐
│  3. Video Thread       │ ───────(Triple Buffer)───▶ │ 4. Main / Render Thread      │
│  PipeWire Video Stream │                            │ Wayland Event Loop (vsync)   │
└────────────────────────┘                            │ Smooth Kinematics + GPU Draw │
                                                      └──────────────────────────────┘
```

### Thread Responsibilities

1. **Audio Thread (Real-Time Priority):** Receives 10–20ms PipeWire audio buffers, converts/resamples to 16 kHz mono `f32` if needed, and pushes into a pre-allocated lock-free SPSC ring buffer. Never allocates or locks.
2. **Speech & Alignment Thread:** Consumes 16 kHz chunks, runs Silero VAD + Streaming ASR inference, runs the Script-Constrained Aligner, and atomically publishes a lightweight `CursorState` struct (`target_word_index`, `speaking_rate_wpm`, `is_speaking`, `confidence`, `timestamp`).
3. **Video Thread (Active only when webcam enabled):** Negotiates PipeWire video stream (preferring `NV12`/`YUYV` DMA-BUF), drops stale frames if rendering falls behind (latest-frame triple-buffer), and signals readiness.
4. **Main / Render Thread:** Drives the Wayland event loop (`wl_display`), handles keyboard/pointer/D-Bus IPC events, runs the **120Hz Smooth Kinematics Controller**, imports latest webcam texture, and submits GPU draw calls synchronized strictly to `wl_surface::frame` callbacks.

---

## 4. Wayland & Desktop Environment Integration

### 4.1 Dual-Shell Windowing Strategy

Because compositor protocol support differs across Linux DEs, the windowing layer must probe globals at startup and choose the best available shell:

1. **Primary Mode — `zwlr_layer_shell_v1` (KDE Plasma 6 / KWin, COSMIC, Sway, Hyprland, Niri, River, Labwc):**
   - KWin in KDE Plasma 6 natively implements `wlr-layer-shell-unstable-v1`.
   - Creates a `layer_surface` on `Layer::Overlay` (or `Layer::Top` to stay beneath system lock screens/critical notifications).
   - Anchored to `TOP` (centered horizontally directly beneath the physical webcam lens) with configurable margins and `exclusive_zone = -1` (floats over existing windows without pushing maximized windows out of the way).
   - Supports **Click-Through (Pass-Through) Mode**: By committing an empty `wl_region` to `wl_surface::set_input_region` and setting `keyboard_interactivity = None`, pointer clicks pass cleanly to windows underneath (e.g., slide decks, IDE, video call controls). An optional small interactive "drag/control pill" region can remain clickable, or the user toggles click-through via global shortcut.
2. **Fallback Mode — `xdg_shell` (`xdg_toplevel`) (GNOME / Mutter and minimal compositors):**
   - GNOME Mutter does not implement `wlr-layer-shell`.
   - Falls back to a frameless, translucent `xdg_toplevel` floating window (client-side minimal border/titlebar on hover only) using `zxdg_decoration_manager_v1` when Server-Side Decorations are desired in Edit mode.
   - Documents/guides the user on compositor-specific "Keep Above Others" rules if using GNOME.

### 4.2 KDE Plasma 6 Specific Enhancements

- **Frosted Backdrop Blur:** Probe `org_kde_kwin_blur_manager`; when enabled by user, apply a blur region behind the teleprompter background surface for readability over busy desktops.
- **VSync & Smooth Pacing:** Listen to `wl_surface::frame` callbacks and optionally `wp_commit_timing_v1` (supported in KWin 6) for jitter-free frame pacing on high-refresh/VRR monitors.
- **Screen-Share Privacy Consideration:** Wayland has no universal protocol for excluding a window from screencasts yet; provide a documented KWin Window Rule preset (matching the app's `app_id` / layer namespace) so KDE users can hide the teleprompter from OBS/Zoom/Teams screen shares while keeping it visible on their monitor.

### 4.3 HiDPI & Color

- Implement `wp_fractional_scale_v1` + `wp_viewporter` for crisp fractional scaling (125%, 150%) on Plasma 6 without blurry upscaling.
- Use premultiplied alpha (`RGBA8` / `BGRA8`) surface formats for clean compositor alpha blending.

---

## 5. Markdown Engine & Teleprompter Display

### 5.1 Supported Markdown Subset

Optimized for rapid reading—not a full document browser:

- **Headings (`# H1` – `###### H6`):** Scaled typography (e.g., 1.6x, 1.35x, 1.15x of base font size) + distinct accent color/underline to act as visual section anchors.
- **Inline Emphasis:** `**bold**`, `*italic*`, `***bold italic***` mapped directly to font weight/style variants.
- **Structural Elements:** Paragraphs, soft/hard line breaks, bullet/numbered lists (indented), blockquotes (vertical accent bar, useful for stage directions/cues like `[PAUSE]` or `[SMILE]`), and horizontal rules (`---`) as wide visual dividers.
- **Non-spoken Cues (Optional Syntax Convention):** Text inside `[...]` or `<!-- ... -->` or blockquotes can optionally be flagged as **non-spoken stage directions** (rendered distinctly, skipped by the speech aligner so the speaker doesn't get stuck trying to "read" a cue aloud).

### 5.2 Layout-to-Word Index Mapping

During Markdown parsing + text shaping (triggered only on load, edit, font-size change, or window resize):

1. Strip formatting markers and normalize punctuation/case to produce a flat array of **`ScriptToken`s**:
   - `token_id: u32`
   - `normalized_word: String` (e.g., `"don't"` → `"dont"` / `"do not"` variants, numbers normalized if needed)
   - `phonetic_key: u32` (compact Double Metaphone / Soundex hash for fast fuzzy fallback)
   - `y_top: f32`, `y_bottom: f32` (exact vertical pixel coordinates in the shaped layout)
   - `is_spoken: bool` (false for comments/stage cues)
2. Every shaped glyph run references its `token_id`, enabling optional **active-word highlighting** or dimmed-past-text styling with zero re-layout cost.

### 5.3 Visual & Readability Features

- **Reading Line / Eye-Line Marker:** Configurable vertical anchor (default: top 25–30% of viewport) aligned closely with the physical webcam lens.
- **Edge Fade Masks:** GPU shader alpha-fade at the top and bottom 10% of the text viewport so lines appear/disappear gracefully.
- **Color Themes:** High-contrast dark translucent default (e.g., `#000000` at 78% opacity, `#F5F5F5` text, `#FFD166` headings), light mode, chroma-key modes, and fully configurable font family/size/line-height/margins.
- **Mirroring:**
  - _Text Horizontal/Vertical Flip:_ Single projection matrix flip in the GPU vertex shader for physical beam-splitter glass teleprompters as an option.

---

## 6. Real-Time Speech Synchronization Engine

This is the core differentiator. Simple audio-volume (VAD) scrolling drifts immediately when speech cadence varies; pure offline Whisper has >1.5s latency. Instead, the app uses a **Two-Stage Streaming + Script-Constrained Alignment** pipeline.

### 6.1 Stage 1: Acoustic Front-End & Streaming ASR

1. **Voice Activity Detection (Silero VAD):**
   - Runs on 30ms frames (~<1ms CPU).
   - Immediately sets `is_speaking = false` after ~150–250ms of trailing silence so the teleprompter pauses cleanly during breaths or dramatic pauses.
2. **Streaming ASR (`sherpa-onnx`):**
   - Uses a **Streaming Transducer** model (e.g., Zipformer-EN / Streaming FastConformer, INT8 quantized).
   - Emits partial hypothesis tokens every **40–100ms** with ~100–150ms acoustic latency.
   - **Compute Modes:**
     - _CPU Mode (Default):_ Runs comfortably on 2 threads at <10–15% of one modern core (~80–150 MB RAM depending on model).
     - _GPU Mode (Optional):_ Configurable ONNX Runtime Execution Provider (CUDA / ROCm / OpenVINO / Vulkan-based `whisper.cpp` streaming fallback) for users wanting zero CPU contention during heavy OBS encoding.
   - **Grammar/Vocabulary Hinting (Optional):** Where supported by the recognizer (hotwords/context biasing), inject rare proper nouns, brand names, or acronyms extracted from the loaded Markdown script to boost recognition accuracy.

### 6.2 Stage 2: Script-Constrained Monotonic Aligner

Rather than transcribing the whole speech freely, the aligner solves a **constrained sequence alignment** problem: _"Where in the known script is the speaker right now?"_

- **Sliding Tail Buffer:** Keep the last $N = 12$ recognized words emitted by the streaming ASR (normalized).
- **Search Windows around Current Anchor `cursor_idx`:**
  1. **Active Local Window:** `[cursor_idx - 2, cursor_idx + 20]` spoken tokens.
  2. **Recovery / Skip Window:** `[cursor_idx + 21, cursor_idx + 120]` spoken tokens (used only when local matching fails for >1.5s).
- **Scoring Algorithm:**
  - Run a lightweight **Needleman-Wunsch / Weighted Edit Distance** DP pass over the small local window (`~22` tokens × `~12` ASR tokens = 264 cells, taking **<20 microseconds**).
  - Match cost weights: Exact normalized word match > Phonetic key match (handles homophones & minor ASR mishearings like _"their/there"_, _"cite/site"_) > Character Levenshtein similarity ≥ 0.75.
  - Bias slightly toward monotonic forward progression (`cursor_idx + 1..3`) to prevent backward jumps on repeated common words (_"the"_, _"and"_).

### 6.3 Edge-Case Behavior Specification

| Scenario                             | System Behavior                                                                                                                                                               |
| :----------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Speaker slows down / pauses**      | ASR stops advancing; VAD drops → target velocity decays smoothly to `0 px/s`.                                                                                                 |
| **Speaker speeds up**                | Aligner advances `cursor_idx` faster; speaking-rate EMA updates upward; kinematics controller accelerates smoothly to match.                                                  |
| **Ad-libbing / going off-script**    | ASR produces words with low alignment score inside Local Window → Aligner holds `cursor_idx` steady (freezes scroll) rather than drifting away.                               |
| **Returning to script after ad-lib** | As soon as 2–3 consecutive words match inside Local or Recovery Window, Aligner locks back onto the matched token and smoothly catches up.                                    |
| **Skipping a paragraph**             | If Local Window fails for >1.5s while ≥3 consecutive tokens match in Recovery Window with high confidence, cursor advances smoothly (or fast-scrolls) to the new section.     |
| **Manual Scroll / Jump**             | User scroll wheel or hotkey immediately updates `cursor_idx` to the token at the reading line and clears the ASR sliding tail buffer so old words don't pull the cursor back. |

### 6.4 Smooth Scroll Kinematics (60–144Hz)

Because ASR updates arrive discretely (~every 60–100ms), jumping directly to `token.y_top` would look jittery.

- Maintain a continuous floating-point `scroll_y` updated every vsync frame (`dt`).
- Compute `target_y` from `tokens[cursor_idx].y_top` minus the configured `reading_line_offset`.
- Combine a **critically damped spring** (pulling `scroll_y` toward `target_y` without overshoot) with a **micro-predictive feedforward velocity** derived from the speaker's rolling WPM while `is_speaking == true`.
- Result: Continuous, silky-smooth sub-pixel scrolling that breathes naturally with the speaker's voice.

---

## 7. Webcam Subsystem (Optional Module)

Disabled by default (zero camera/GPU overhead when off). Toggled via UI button, CLI flag, or global shortcut.

### 7.1 Capture Pipeline

1. **Primary Path (Desktop-Agnostic & Sandbox-Safe):** Request camera access via **`xdg-desktop-portal` (`org.freedesktop.portal.Camera`)**, obtaining a PipeWire file descriptor and node ID, then open a `pw_stream` via `pipewire-rs`.
2. **Fallback Path:** Direct **V4L2** (`/dev/video*`) capture if portal/PipeWire camera routing is unavailable on minimal compositors.

### 7.2 Zero-Copy GPU Video Path

- Negotiate raw formats (`NV12`, `YUYV`, or `BGRx`) backed by **`DMA-BUF`** descriptors when supported by PipeWire/kernel driver.
- Import `DMA-BUF` directly into GPU texture (`wgpu`/EGLImage) and perform **YUV → RGB** conversion inside a lightweight fragment shader.
- _Fallback:_ If the camera only outputs `MJPEG` at high resolution/FPS, decode on the Video Thread (via `libjpeg-turbo` or VA-API hardware decode if available) and upload to a pre-allocated staging texture.

### 7.3 Webcam Presentation Modes

- **Off:** No camera initialized.
- **Background Underlay:** Webcam renders full-bleed inside the teleprompter window behind the semi-transparent dark scrim and scrolling Markdown text (ideal for checking framing while maintaining lens eye contact).
- **Picture-in-Picture (PiP):** Small rounded-corner feed docked to the bottom or side of the teleprompter surface.
- **Controls:** Resolution/FPS selector (default 720p@30fps to minimize bus/GPU load), horizontal self-view mirror toggle, background dim/blur slider.

---

## 8. Non-Functional Requirements & Resource Budgets

| Metric                                              | Target Budget                                                       |
| :-------------------------------------------------- | :------------------------------------------------------------------ |
| **Speech-to-Visual-Reaction Latency**               | **< 180 ms** (Audio capture → VAD/ASR → Aligner → next vsync frame) |
| **Manual Scroll / Hotkey Latency**                  | **< 16 ms** (next frame)                                            |
| **Memory (Idle / Text-Only, no ASR loaded)**        | **< 40 MB RSS**                                                     |
| **Memory (Active with Streaming ASR + Silero VAD)** | **< 250 MB RSS** (model-dependent; INT8 models preferred)           |
| **Memory (With 720p Webcam Active)**                | **+30–60 MB** (VRAM/RAM ring buffers)                               |
| **CPU Usage (Active Prompting, CPU ASR)**           | **< 15% total** on a modern 8-core laptop CPU                       |
| **GPU Usage**                                       | **< 5%** (simple textured quads + single YUV shader pass)           |
| **Frame Pacing**                                    | Zero dropped frames at monitor refresh rate (60Hz / 120Hz / 144Hz)  |

---

## 9. User Experience, Controls & Configuration

### 9.1 Application Modes

1. **Setup / Script Mode (Standard `xdg_toplevel` Window):**
   - Load `.md` file (file picker via XDG FileChooser portal, drag-and-drop via `wl_data_device`, CLI path, or watch-file live reload on external editor save).
   - Quick settings: Mic selector, ASR model selector, Webcam mode, Font/Opacity/Mirror settings, Manual WPM fallback mode (for testing without mic).
2. **Teleprompter Overlay Mode (`wlr-layer-shell` / floating fallback):**
   - Minimalist translucent HUD anchored near top-center (under webcam).
   - Subtle auto-hiding floating control bar on hover (Play/Pause Sync, Mic Mute, Reset to Top, Toggle Webcam, Toggle Click-Through, Exit Overlay).

### 9.2 Global Shortcuts & IPC (Wayland-Compliant)

Because Wayland intentionally blocks applications from sniffing global keystrokes:

- Support **`xdg-desktop-portal` GlobalShortcuts portal** (`org.freedesktop.portal.GlobalShortcuts`, supported on KDE Plasma 6) for Play/Pause, Reset, Speed +/-, and Toggle Click-Through.
- Expose a lightweight **D-Bus interface** (e.g., `org.teleprompter.Control`) + simple CLI flags (`teleprompter-ctl pause`, `toggle-clickthrough`, `jump-heading 2`) so users on any compositor (Sway, Hyprland, Plasma custom shortcuts) can bind OS-level shortcuts reliably.

### 9.3 Configuration & Persistence

- XDG-compliant TOML config (`~/.config/<app>/config.toml`) storing visual preferences, selected audio/video devices, model paths, and hotkey bindings.
- Model manager CLI/UI helper to download and verify checksums of quantized `sherpa-onnx` models into `~/.local/share/<app>/models/`.

---

## 10. Recommended Phased Delivery Plan

- **Phase 1 — Wayland Overlay & Markdown Renderer:**
  `wlr-layer-shell` + `xdg-shell` fallback, GPU text rendering of Markdown (`H1–H6`, bold, italic), vsync-locked manual scrolling, click-through input region, and file live-reload.
- **Phase 2 — PipeWire Audio + Speech-Sync Aligner:**
  PipeWire 16 kHz capture, Silero VAD + `sherpa-onnx` streaming ASR, Script-Constrained Fuzzy Aligner, and 120Hz Smooth Kinematics Controller.
- **Phase 3 — Webcam & Polish:**
  XDG Camera Portal + PipeWire `DMA-BUF` GPU texture pipeline, Background/PiP webcam modes, KWin blur integration, beam-splitter mirror mode, and D-Bus / GlobalShortcuts IPC.

---

### Open Questions to Finalize Before Implementation

1. **Languages:** Primarily prompt in English, options for multilingual/mixed-language ASR models (e.g., Spanish/English, CJK)? _(Determines default Zipformer vs. multilingual model packaging.)_
2. **Click-Through Default:** In Overlay Mode, should the window start interactive (draggable/scrollable) and toggle to click-through via shortcut, or default to click-through?
