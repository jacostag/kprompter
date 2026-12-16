# Phase 3 — OBS-Safe Webcam, Plasma Polish & IPC Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an optional OBS-safe PipeWire webcam (`Underlay` and `PiP` via `NV12` `Queue::write_texture` + GPU YUV→RGB shader), KDE Plasma 6 KWin frosted blur (`org_kde_kwin_blur_manager`), beam-splitter mirror polish, `xdg-desktop-portal` GlobalShortcuts, and session D-Bus `org.kprompter.Control` + `kprompter ctl` CLI control.

**Architecture:** Keep the single-binary, zero-Tokio, single-`wgpu` architecture: webcam capture runs on a dedicated PipeWire thread writing into a pre-allocated lock-free triple-buffered `VideoFrameSlot` (allocated lazily only when enabled and fully torn down when `Off`), uploaded via `wgpu::Queue::write_texture` into a shared `WgpuContext` shader pass behind the overlay scrim/text (`Underlay`) or docked rounded rect (`PiP`). KWin blur binds `org_kde_kwin_blur_manager` optionally via `wayland-protocols-plasma`, while D-Bus `org.kprompter.Control` (`zbus 6.6`) and `GlobalShortcuts` (`ashpd 0.14`) run on lightweight `async-io` background threads dispatching `UiAction` over `calloop::channel`.

**Tech Stack:** Rust (edition 2024), `wgpu 30.0`, `pipewire 0.9`, `ashpd 0.14` (`async-io`, `file_chooser`, `camera`, `global_shortcuts`), `zbus 6.6` (`async-io`), `wayland-protocols-plasma 0.3.12` (`client`), `zune-jpeg 0.5`, `futures-util 0.3`, `smithay-client-toolkit 0.21`, `egui 0.38`.

**Spec:** `teleprompter.openspec.md` (Sections 4.1, 5.3, 7, 8, 9.2–9.4, 10–11).

## Global Constraints

- **Single `wgpu` version:** `cargo tree --locked --offline -d -p wgpu` must show a single `wgpu v30.0.2`.
- **Zero X11 / XWayland protocol dependencies** and **zero Tokio runtime bloat** (use `async-io` + `zbus 6.6` + `ashpd 0.14`).
- **2-space indentation** enforced by `rustfmt.toml` (`cargo fmt --check`, `cargo clippy --all-targets --offline -- -D warnings`).
- **Webcam disabled by default (`WebcamMode::Off`):** Zero camera threads, zero staging buffers, and zero webcam GPU textures allocated until enabled; fully freed on switch back to `Off`.
- **OBS coexistence:** Always prefer `xdg-desktop-portal` Camera + PipeWire `pw_stream` (`MEDIA_TYPE=Video`, `MEDIA_CATEGORY=Capture`, `MEDIA_ROLE=Camera`) so Kprompter and OBS Studio share the same physical camera concurrently without V4L2 exclusive lock conflicts.
- **No unsafe `wgpu_hal` DMA-BUF interop:** Upload decoded/raw frames (`NV12` preferred, plus `YUYV`, `BGRx`, `MJPEG` fallback) via `wgpu::Queue::write_texture`.
- **Offline builds:** All new dependencies (`wayland-protocols-plasma 0.3.12`, `zbus 6.6`, `futures-util 0.3`, `zune-jpeg 0.5`, and `ashpd` features `camera` + `global_shortcuts`) are already present in the local Cargo cache so `--offline` builds and tests succeed cleanly.

## Review Focus

1. **Zero-overhead webcam teardown & frame-seq deduplication:** Switching `Underlay`/`PiP` → `Off` must join the PipeWire thread and drop staging + GPU textures; on 120–144 Hz monitors, `WebcamRenderer` must skip `Queue::write_texture` when `frame_seq` has not advanced.
2. **Strided/padded PipeWire video buffers & corrupt MJPEG payloads:** PipeWire buffers frequently carry `stride > width` or odd-aligned planes, and USB cameras can drop truncated MJPEG frames; pixel converters must obey row strides and discard malformed frames cleanly without panicking.
3. **Graceful degradation without KWin / portals / D-Bus:** Missing `org_kde_kwin_blur_manager`, missing `GlobalShortcuts` portal, denied Camera portal access, or an absent session D-Bus must never panic or block the overlay—always degrade with a clear log/status banner.
4. **D-Bus `kprompter ctl` boundary handling:** Invoking `kprompter ctl ...` when no Kprompter instance owns `org.kprompter.Control`, or passing `jump-heading 0` / out-of-range heading indices or invalid webcam modes, must return clean structured errors without panicking.
5. **KWin frosted blur interaction with resize, theme, and webcam underlay:** Blur must update its `wl_region` on overlay resize, automatically disable itself when `theme` is opaque/chroma or `webcam.mode == WebcamMode::Underlay` (preventing compositor artifacts), and cleanly call `unset` on teardown.

---

### File Structure Map

- **Modify:** `Cargo.toml` — enable `ashpd` `camera` & `global_shortcuts` features; add `wayland-protocols-plasma`, `zbus`, `futures-util`, `zune-jpeg`.
- **Modify:** `src/config.rs` — add `WebcamMode`, `PipCorner`, `WebcamConfig`, `ShortcutsConfig` to `AppConfig`.
- **Modify:** `src/cli.rs` — add `--webcam <off|underlay|pip>` flag and `CliCommand::Ctl(CtlSubcommand)`.
- **Modify:** `src/script/mod.rs` — add `ScriptDocument::headings()` and `ScriptDocument::heading_token_index(one_based_idx)`.
- **Create:** `src/video/mod.rs` — `VideoPixelFormat`, `VideoFrameSlot` (triple-buffered lock-free frame exchange), `VideoDeviceInfo`, strided `NV12`/`YUYV`/`BGRx`/`MJPEG` converters.
- **Create:** `src/video/capture.rs` — `VideoCaptureHandle` (`ashpd` Camera portal → PipeWire `pw_stream`, direct PipeWire fallback, `list_video_sources()`).
- **Create:** `src/render/webcam.rs` + `src/render/shaders/webcam.wgsl` — `WebcamRenderer` (`NV12` `R8Unorm`+`Rg8Unorm` / `Rgba8Unorm` `Queue::write_texture`, YUV→RGB, cover crop, mirror, dim, blur, Underlay & PiP passes).
- **Modify:** `src/render/overlay.rs` + `src/render/mod.rs` — integrate optional `WebcamRenderer` pass before scrim (`Underlay`) and after text (`PiP`).
- **Create:** `src/wayland/blur.rs` — `KwinBlurController` wrapping optional `OrgKdeKwinBlurManager` + `OrgKdeKwinBlur` with region sync and policy gating.
- **Create:** `src/ipc/mod.rs`, `src/ipc/dbus_service.rs`, `src/ipc/global_shortcuts.rs` — `SharedAppStatus`, `DbusControlHandle` (`org.kprompter.Control`), `run_ctl_command()`, and `GlobalShortcutsHandle` (`org.freedesktop.portal.GlobalShortcuts`).
- **Modify:** `src/ui/mod.rs`, `src/ui/setup.rs`, `src/ui/hud.rs`, `src/tray.rs`, `src/wayland/mod.rs`, `src/main.rs`, `src/lib.rs` — wire Phase 3 controls, lifecycle, and CLI dispatch.

---

### Task 1: Phase 3 Config, CLI (`--webcam`, `kprompter ctl`), and Heading Navigation

**Files:**
- Modify: `Cargo.toml`
- Modify: `src/config.rs`
- Modify: `src/cli.rs`
- Modify: `src/script/mod.rs`
- Modify: `src/ui/mod.rs`
- Test: `tests/phase3_config_cli.rs`

**Interfaces:**
- Consumes: `AppConfig`, `ScriptDocument`, `BlockKind::Heading`, `UiAction`
- Produces:
  - `crate::config::{WebcamMode, PipCorner, WebcamConfig, ShortcutsConfig}` and fields `AppConfig::{webcam, shortcuts}`
  - `crate::cli::{CliCommand::Ctl(CtlSubcommand), CtlSubcommand, CliArgs::webcam: Option<WebcamMode>}`
  - `ScriptDocument::headings(&self) -> Vec<(usize, String)>` and `ScriptDocument::heading_token_index(&self, one_based_index: usize) -> Option<usize>`
  - `UiAction::{ToggleWebcam, SetWebcamMode(WebcamMode), RefreshVideoDevices, JumpHeading(usize), LoadScriptFile(PathBuf), ConfigureGlobalShortcuts}`

- [ ] **Step 1: Write failing integration tests in `tests/phase3_config_cli.rs`**

```rust
use clap::Parser;
use kprompter::cli::{CliArgs, CliCommand, CtlSubcommand};
use kprompter::config::{AppConfig, PipCorner, WebcamMode};
use kprompter::script::parse_markdown;

#[test]
fn phase3_config_defaults_and_toml_roundtrip() {
  let cfg = AppConfig::default();
  assert_eq!(cfg.webcam.mode, WebcamMode::Off);
  assert_eq!(cfg.webcam.width, 1280);
  assert_eq!(cfg.webcam.height, 720);
  assert_eq!(cfg.webcam.fps, 30);
  assert!(cfg.webcam.mirror_self_view);
  assert!((cfg.webcam.dim_opacity - 0.35).abs() < 1e-4);
  assert!((cfg.webcam.blur_strength - 0.0).abs() < 1e-4);
  assert_eq!(cfg.webcam.pip_corner, PipCorner::BottomRight);
  assert!((cfg.webcam.pip_scale - 0.32).abs() < 1e-4);
  assert!(cfg.shortcuts.enabled);

  let mut custom = cfg;
  custom.webcam.mode = WebcamMode::Pip;
  custom.webcam.pip_corner = PipCorner::TopLeft;
  custom.webcam.source_node = Some("v4l2_input.pci-0000".into());
  custom.shortcuts.enabled = false;
  let encoded = toml::to_string_pretty(&custom).unwrap();
  let decoded = AppConfig::load_from_str(&encoded);
  assert!(decoded.warning.is_none());
  assert_eq!(decoded.config, custom);
}

#[test]
fn cli_parses_webcam_flag_and_ctl_subcommands() {
  let with_cam = CliArgs::try_parse_from(["kprompter", "--webcam", "underlay", "ep.md"]).unwrap();
  assert_eq!(with_cam.webcam, Some(WebcamMode::Underlay));
  assert_eq!(with_cam.script.as_deref(), Some("ep.md"));

  let ctl_pause = CliArgs::try_parse_from(["kprompter", "ctl", "pause"]).unwrap();
  assert_eq!(ctl_pause.command, Some(CliCommand::Ctl(CtlSubcommand::Pause)));

  let ctl_jump = CliArgs::try_parse_from(["kprompter", "ctl", "jump-heading", "2"]).unwrap();
  assert_eq!(
    ctl_jump.command,
    Some(CliCommand::Ctl(CtlSubcommand::JumpHeading { index: 2 }))
  );

  let ctl_speed = CliArgs::try_parse_from(["kprompter", "ctl", "speed", "--", "-15"]).unwrap();
  assert_eq!(
    ctl_speed.command,
    Some(CliCommand::Ctl(CtlSubcommand::Speed { delta: -15 }))
  );
}

#[test]
fn script_document_resolves_one_based_heading_token_indices() {
  let doc = parse_markdown("# Intro\n\nFirst body.\n\n## Second Beat\n\nMore text.\n", false);
  let headings = doc.headings();
  assert_eq!(headings.len(), 2);
  assert_eq!(headings[0].1, "Intro");
  assert_eq!(headings[1].1, "Second Beat");
  assert_eq!(doc.heading_token_index(0), None);
  assert_eq!(doc.heading_token_index(1), Some(headings[0].0));
  assert_eq!(doc.heading_token_index(2), Some(headings[1].0));
  assert_eq!(doc.heading_token_index(3), None);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test phase3_config_cli`
Expected: FAIL (missing `WebcamMode`, `CtlSubcommand`, `headings`).

- [ ] **Step 3: Update `Cargo.toml`, `src/config.rs`, `src/cli.rs`, `src/script/mod.rs`, `src/ui/mod.rs` (plus stub match arms in `src/wayland/mod.rs` and `src/main.rs`)**

  - `Cargo.toml`: enable `ashpd` features `["async-io", "file_chooser", "camera", "global_shortcuts"]`; add `futures-util = "0.3"`, `wayland-protocols-plasma = { version = "0.3.12", features = ["client"] }`, `zbus = { version = "6.6", default-features = false, features = ["async-io"] }`, `zune-jpeg = "0.5"`.
  - `src/config.rs`: define `WebcamMode` (`Off`, `Underlay`, `Pip`, `#[serde(rename_all = "snake_case")]`), `PipCorner` (`TopLeft`, `TopRight`, `BottomLeft`, `BottomRight`), `WebcamConfig` (defaults: `Off`, `None`, `1280`, `720`, `30`, `true`, `0.35`, `0.0`, `BottomRight`, `0.32`), and `ShortcutsConfig` (`enabled: bool = true`); attach `webcam` and `shortcuts` to `AppConfig` with `#[serde(default)]`.
  - `src/cli.rs`: add `webcam: Option<WebcamMode>` (`--webcam <off|underlay|pip>`) and `CliCommand::Ctl(CtlSubcommand)` with variants `Play`, `Pause`, `TogglePlay`, `Reset`, `ToggleClickthrough`, `ToggleOverlay`, `ToggleWebcam`, `Webcam { mode: WebcamMode }`, `Speed { delta: i16 }`, `JumpHeading { index: usize }`, `Load { path: PathBuf }`, `Status`.
  - `src/script/mod.rs`: implement `ScriptDocument::headings(&self) -> Vec<(usize, String)>` (iterating `self.blocks` where `BlockKind::Heading(_)`, collecting `(block.token_range.start, joined_raw_text)`) and `ScriptDocument::heading_token_index(&self, one_based_index: usize) -> Option<usize>` (returns `None` for `0` or out-of-range).
  - `src/ui/mod.rs`: add the 6 new `UiAction` variants and keep `src/ui/setup.rs::config_meaningfully_changed` comparing `webcam` and `shortcuts`.

- [ ] **Step 4: Run verification**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline`
Expected: PASS (all existing tests + `phase3_config_cli` green; `cargo tree --locked --offline -d -p wgpu` still shows single `wgpu v30.0.2`).

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock src/config.rs src/cli.rs src/script/mod.rs src/ui/mod.rs src/ui/setup.rs src/wayland/mod.rs src/main.rs tests/phase3_config_cli.rs
git commit -m "feat: add Phase 3 webcam/shortcuts config, ctl CLI, and heading lookup"
```

---

### Task 2: OBS-Safe PipeWire Webcam Pipeline & Triple-Buffered `VideoFrameSlot`

**Files:**
- Create: `src/video/mod.rs`
- Create: `src/video/capture.rs`
- Modify: `src/lib.rs`
- Test: `tests/video_pipeline.rs`

**Interfaces:**
- Consumes: `crate::config::WebcamConfig`, `pipewire`, `ashpd::desktop::camera::Camera`, `zune_jpeg::JpegDecoder`
- Produces:
  - `crate::video::{VideoPixelFormat, VideoFrameView, VideoFrameSlot, VideoDeviceInfo, VideoError, VideoCaptureHandle}`
  - `VideoFrameSlot::new() -> Self`
  - `VideoFrameSlot::write_nv12(&self, width: u32, height: u32, y_src: &[u8], y_stride: usize, uv_src: &[u8], uv_stride: usize) -> bool`
  - `VideoFrameSlot::write_rgba(&self, width: u32, height: u32, rgba_src: &[u8], stride: usize) -> bool`
  - `VideoFrameSlot::latest_seq(&self) -> u64`
  - `VideoFrameSlot::with_latest_frame<R>(&self, f: impl FnOnce(VideoFrameView<'_>) -> R) -> Option<R>`
  - `VideoFrameSlot::clear(&self)`
  - `crate::video::convert::{convert_yuyv_to_rgba, convert_bgrx_to_rgba, decode_mjpeg_to_rgba}`
  - `VideoCaptureHandle::start(cfg: &WebcamConfig, slot: Arc<VideoFrameSlot>) -> Result<Self, VideoError>`
  - `VideoCaptureHandle::list_video_sources() -> Vec<VideoDeviceInfo>`

- [ ] **Step 1: Write failing tests in `tests/video_pipeline.rs`**

Cover:
1. Triple-buffer `VideoFrameSlot` publishes strided `NV12` frames (`stride = width + 16`), increments `latest_seq()`, compacts rows tightly without padding artifacts, handles concurrent reader/writer without tearing, and `clear()` releases backing memory.
2. `convert_yuyv_to_rgba` and `convert_bgrx_to_rgba` convert known color bars (black, white, pure red/green/blue) accurately with `stride > width * bpp` and reject truncated input cleanly without panicking.
3. `decode_mjpeg_to_rgba` rejects empty/corrupt JPEG bytes cleanly (`Err`) without panicking, and decodes a minimal valid baseline JPEG fixture into expected RGBA dimensions.
4. `VideoCaptureHandle::start` with nonexistent PipeWire remote returns `Err(VideoError::PipeWireUnavailable(_))` cleanly and `list_video_sources()` handles unavailable PipeWire without panicking.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test video_pipeline`
Expected: FAIL (missing `kprompter::video`).

- [ ] **Step 3: Implement `src/video/mod.rs` and `src/video/capture.rs`**

  - `VideoFrameSlot`: 3 pre-allocated `VideoFrameBuffer` slots protected by atomic indices (writer writes to non-front/non-reading slot, swaps ready slot atomically with `Release`/`Acquire`, zero heap allocations once resolution stabilizes, `clear()` shrinks buffers to 0 when webcam stops).
  - `VideoPixelFormat`: `Nv12` (tight `w*h` Y + `w*(h/2)` interleaved UV) and `Rgba8` (`w*h*4`).
  - `src/video/capture.rs`:
    - Primary OBS-safe acquisition: try `ashpd::desktop::camera::Camera::new()` → `is_present()` → `request_access()` → `open_pipe_wire_remote()` (on the capture thread via `crate::render::block_on`) to obtain an `OwnedFd`, then `context.connect_fd(fd, None)`. If the portal is absent or not running on minimal compositors, fall back cleanly to `context.connect_rc(None)` so standard PipeWire `Video/Source` nodes still work without exclusive V4L2 locks.
    - Open `pw::stream::StreamBox` with `MEDIA_TYPE => "Video"`, `MEDIA_CATEGORY => "Capture"`, `MEDIA_ROLE => "Camera"`, `APP_NAME => "Kprompter"`, `NODE_NAME => "kprompter-webcam"`, optional `TARGET_OBJECT` from `cfg.source_node`.
    - Negotiate SPA `EnumFormat` pods in priority order: `NV12` → `YUY2`/`YUYV` → `BGRx` → `MJPEG` at requested `width x height @ fps` (plus unconstrained size/fps fallback so every camera negotiates reliably!).
    - In `process` callback: handle `NV12` multi-plane or single-plane packed buffers with arbitrary SPA `chunk.stride()`, `YUYV`, `BGRx`, and `MJPEG` (`zune-jpeg`), never allocating in steady-state for `NV12`/`YUYV`/`BGRx` and ignoring corrupted/empty chunks cleanly.
    - `list_video_sources()`: enumerate PipeWire registry nodes whose `media.class` starts with `"Video/Source"`.

- [ ] **Step 4: Run verification**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline --test video_pipeline`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/lib.rs src/video/mod.rs src/video/capture.rs tests/video_pipeline.rs
git commit -m "feat: add OBS-safe PipeWire webcam capture and triple-buffered NV12 frame slot"
```

---

### Task 3: GPU Webcam Renderer (`Queue::write_texture` `NV12` YUV→RGB + Underlay & PiP)

**Files:**
- Create: `src/render/shaders/webcam.wgsl`
- Create: `src/render/webcam.rs`
- Modify: `src/render/overlay.rs`
- Modify: `src/render/mod.rs`
- Test: `tests/webcam_shader.rs`

**Interfaces:**
- Consumes: `WgpuContext`, `VideoFrameSlot`, `VideoPixelFormat`, `WebcamMode`, `PipCorner`, `WebcamConfig`
- Produces:
  - `crate::render::webcam::{WebcamRenderer, WebcamDrawParams, compute_pip_rect_px}`
  - `WebcamRenderer::new(ctx: &WgpuContext, target_format: wgpu::TextureFormat) -> Self`
  - `WebcamRenderer::upload_if_changed(&mut self, ctx: &WgpuContext, slot: &VideoFrameSlot) -> bool`
  - `WebcamRenderer::has_frame(&self) -> bool`
  - `WebcamRenderer::prepare_uniforms(&self, ctx: &WgpuContext, params: WebcamDrawParams)`
  - `WebcamRenderer::render<'a>(&'a self, rpass: &mut wgpu::RenderPass<'a>)`
  - Updated `OverlayRenderer::render_frame` (or sibling `render_frame_with_webcam`) supporting optional `Underlay` pass before scrim and `PiP` pass after text composite (before HUD!).

- [ ] **Step 1: Write failing tests in `tests/webcam_shader.rs`**

Cover:
1. `webcam.wgsl` parses and validates cleanly with `naga::front::wgsl::parse_str` and `naga::valid::Validator`.
2. `compute_pip_rect_px` positions rounded PiP rectangles within all 4 `PipCorner` values (`TopLeft`, `TopRight`, `BottomLeft`, `BottomRight`) with margin insets and aspect-clamped dimensions without ever overflowing the overlay surface.
3. `WebcamRenderer::upload_if_changed` returns `true` on new `frame_seq`, returns `false` (skipping redundant GPU uploads) when `frame_seq` is unchanged, reallocates textures cleanly on resolution or pixel-format (`NV12` ↔ `RGBA8`) change, and renders cleanly into an offscreen `wgpu` texture when a GPU adapter is available.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test webcam_shader`
Expected: FAIL (missing `kprompter::render::webcam`).

- [ ] **Step 3: Implement `src/render/shaders/webcam.wgsl`, `src/render/webcam.rs`, and wire into `src/render/overlay.rs`**

  - `webcam.wgsl`: fullscreen triangle with `WebcamUniforms` (`surface_size_px`, `dest_rect_px`, `video_size_px`, `corner_radius_px`, `dim_opacity`, `blur_strength`, `flags`: `format` 0=NV12/1=RGBA8, `mirror_x`, `is_srgb`, `draw_border`). Samples `y_tex` (`R8Unorm`) + `uv_tex` (`Rg8Unorm`) with BT.709/BT.601 YUV→RGB or `rgba_tex` (`Rgba8Unorm`), applies aspect-preserving cover UV crop, optional horizontal mirror, 9-tap box blur scaled by `blur_strength`, dim darkening for Underlay readability, and rounded-rect premultiplied alpha mask.
  - `WebcamRenderer`: pre-allocates `y_tex`, `uv_tex`, and `rgba_tex` on first frame (or when dimensions change), uploads via `ctx.queue.write_texture(...)` ONLY when `slot.latest_seq() != self.last_uploaded_seq`.
  - `OverlayRenderer`: in `render_frame`, draw `Underlay` webcam before `scrim_pipeline` (and dim scrim nicely over video), and draw `PiP` webcam after `fade_composite_pipeline` and before `hud_render` so the PiP preview sits cleanly above faded text while HUD stays interactive on top!

- [ ] **Step 4: Run verification**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline --test webcam_shader && cargo test --offline`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/render/shaders/webcam.wgsl src/render/webcam.rs src/render/overlay.rs src/render/mod.rs tests/webcam_shader.rs
git commit -m "feat: add wgpu NV12/RGBA webcam renderer for Underlay and PiP modes"
```

---

### Task 4: KWin Frosted Blur (`org_kde_kwin_blur_manager`) & Beam-Splitter Mirror Policy

**Files:**
- Create: `src/wayland/blur.rs`
- Modify: `src/wayland/mod.rs`
- Test: `tests/kwin_blur_and_mirror.rs`

**Interfaces:**
- Consumes: `wayland_protocols_plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager`, `org_kde_kwin_blur::OrgKdeKwinBlur`, `ThemePreset`, `WebcamMode`
- Produces:
  - `crate::wayland::blur::{should_enable_kwin_blur, KwinBlurState}`
  - `should_enable_kwin_blur(frosted_blur: bool, theme: ThemePreset, background_opacity: f32, webcam_mode: WebcamMode) -> bool`
  - `KwinBlurState::sync(&mut self, manager: Option<&OrgKdeKwinBlurManager>, compositor: &CompositorState, surface: &wl_surface::WlSurface, qh: &QueueHandle<WaylandApp>, enabled: bool, logical_size: (u32, u32))`
  - `KwinBlurState::unset(&mut self, manager: Option<&OrgKdeKwinBlurManager>, surface: &wl_surface::WlSurface)`

- [ ] **Step 1: Write failing tests in `tests/kwin_blur_and_mirror.rs`**

Cover:
1. `should_enable_kwin_blur` returns `true` only when `frosted_blur == true`, `theme` is translucent (`DarkTranslucent` or `Light` with `opacity < 0.99`), and `webcam_mode != WebcamMode::Underlay` (returns `false` for `ChromaGreen`/`ChromaBlue`, `opacity >= 0.99`, `Underlay`, or `frosted_blur == false`).
2. `KwinBlurState` with `manager = None` (non-KWin compositor) is a safe no-op and reports `is_active() == false`.
3. Beam-splitter `mirror_horizontal` and `mirror_vertical` flags propagate cleanly into `OverlayFrameParams` without affecting `reading_line_ratio` or `scroll_y` bounds.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test kwin_blur_and_mirror`
Expected: FAIL (missing `kprompter::wayland::blur`).

- [ ] **Step 3: Implement `src/wayland/blur.rs` and bind `OrgKdeKwinBlurManager` in `src/wayland/mod.rs`**

  - Bind `SimpleGlobal::<OrgKdeKwinBlurManager, 1>::bind(&globals, &qh).ok()` in `WaylandRuntime` (optional; never fails startup on Sway/Hyprland/GNOME).
  - Add `Dispatch<OrgKdeKwinBlurManager, ()>` and `Dispatch<OrgKdeKwinBlur, ()>` noop impls.
  - Sync blur on overlay surface create, configure/resize, `apply_updated_config`, and webcam mode changes; call `unset` before destroying overlay surface!

- [ ] **Step 4: Run verification**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline --test kwin_blur_and_mirror && cargo test --offline`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/wayland/blur.rs src/wayland/mod.rs tests/kwin_blur_and_mirror.rs
git commit -m "feat: add optional KWin frosted blur protocol support and policy guards"
```

---

### Task 5: `GlobalShortcuts` Portal & D-Bus `org.kprompter.Control` / `kprompter ctl` CLI

**Files:**
- Create: `src/ipc/mod.rs`
- Create: `src/ipc/dbus_service.rs`
- Create: `src/ipc/global_shortcuts.rs`
- Modify: `src/lib.rs`
- Modify: `src/main.rs`
- Test: `tests/ipc_control.rs`

**Interfaces:**
- Consumes: `UiAction`, `CtlSubcommand`, `WebcamMode`, `PlaybackMode`, `zbus 6.6`, `ashpd::desktop::global_shortcuts::GlobalShortcuts`
- Produces:
  - `crate::ipc::{AppStatusSnapshot, SharedAppStatus, IpcError, DBUS_SERVICE_NAME, DBUS_OBJECT_PATH, DBUS_INTERFACE_NAME}`
  - `crate::ipc::dbus_service::{DbusControlHandle, run_ctl_command}`
  - `crate::ipc::global_shortcuts::{GlobalShortcutsHandle, SHORTCUT_SPECS, shortcut_id_to_action}`
  - `DbusControlHandle::spawn(tx: calloop::channel::Sender<UiAction>, status: Arc<SharedAppStatus>) -> Result<Self, IpcError>`
  - `GlobalShortcutsHandle::spawn(tx: calloop::channel::Sender<UiAction>) -> Result<Self, IpcError>`
  - `GlobalShortcutsHandle::request_configure(&self)`

- [ ] **Step 1: Write failing tests in `tests/ipc_control.rs`**

Cover:
1. `shortcut_id_to_action` maps all 8 registered portal shortcut IDs (`toggle-play`, `reset`, `rewind`, `speed-up`, `speed-down`, `toggle-click-through`, `toggle-overlay`, `toggle-webcam`) to exact `UiAction` values and returns `None` for unknown IDs.
2. `SharedAppStatus` lock-free / RwLock snapshot round-trips `to_json()` cleanly containing `overlay_visible`, `is_playing`, `playback_mode`, `wpm`, `click_through`, `mic_muted`, `webcam_mode`, `current_token_idx`, `script_path`.
3. D-Bus command translator validates `SetWebcamMode` (`"off"`, `"underlay"`, `"pip"` ok; invalid string returns `Err`), `JumpHeading` (`0` returns `Err`; `>= 1` dispatches `UiAction::JumpHeading`), `LoadScript` (empty path returns `Err`), and `AdjustWpm` dispatches `UiAction::AdjustWpm`.
4. `run_ctl_command(CtlSubcommand::Status)` against an unavailable/unowned D-Bus service returns a clear `Err(IpcError)` without panicking.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test ipc_control`
Expected: FAIL (missing `kprompter::ipc`).

- [ ] **Step 3: Implement `src/ipc/mod.rs`, `src/ipc/dbus_service.rs`, `src/ipc/global_shortcuts.rs`, and wire `kprompter ctl` in `src/main.rs`**

  - Constants: `DBUS_SERVICE_NAME = "org.kprompter.Control"`, `DBUS_OBJECT_PATH = "/org/kprompter/Control"`, `DBUS_INTERFACE_NAME = "org.kprompter.Control"`.
  - `DbusControlHandle`: spawns dedicated `"kprompter-dbus"` thread running `async_io::block_on` with `zbus::connection::Builder::session()?.name(DBUS_SERVICE_NAME)?.serve_at(DBUS_OBJECT_PATH, ControlInterface { tx, status })?.build().await?`, waiting cleanly on an `async_channel` shutdown signal on `Drop` so thread join never hangs.
  - `run_ctl_command`: connects to session bus via `zbus::Connection::session().await`, invokes the corresponding method on `org.kprompter.Control`, prints JSON on `Status` or confirmation line, and exits with a helpful error if Kprompter is not running.
  - `GlobalShortcutsHandle`: spawns dedicated `"kprompter-shortcuts"` thread calling `GlobalShortcuts::new().await` → `create_session` → `bind_shortcuts` (with Plasma-friendly preferred triggers e.g. `CTRL+ALT+SPACE`, `CTRL+ALT+R`, `CTRL+ALT+LEFT`, `CTRL+ALT+UP`, `CTRL+ALT+DOWN`, `CTRL+ALT+C`, `CTRL+ALT+H`, `CTRL+ALT+W`), then selects between `receive_activated()` stream, configure-request channel, and shutdown channel. Degrades gracefully with `tracing::info!` if portal unavailable.
  - `src/main.rs`: handle `Some(CliCommand::Ctl(cmd))` before starting Wayland, exiting 0 on success or 1 with clear stderr message on error.

- [ ] **Step 4: Run verification**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline --test ipc_control && cargo test --offline`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/lib.rs src/ipc/mod.rs src/ipc/dbus_service.rs src/ipc/global_shortcuts.rs src/main.rs tests/ipc_control.rs
git commit -m "feat: add GlobalShortcuts portal and org.kprompter.Control D-Bus IPC with ctl CLI"
```

---

### Task 6: Phase 3 UI & Wayland Lifecycle Integration + Full Verification

**Files:**
- Modify: `src/ui/setup.rs`
- Modify: `src/ui/hud.rs`
- Modify: `src/ui/mod.rs`
- Modify: `src/tray.rs`
- Modify: `src/wayland/mod.rs`
- Modify: `src/main.rs`
- Test: `tests/phase3_integration.rs`

**Interfaces:**
- Consumes: `VideoCaptureHandle`, `VideoFrameSlot`, `WebcamRenderer`, `KwinBlurState`, `DbusControlHandle`, `GlobalShortcutsHandle`, `SharedAppStatus`
- Produces: Complete end-to-end Phase 3 runtime in `WaylandApp`, Settings Configuration UI, hover HUD `"Cam"` toggle, and Tray `"Toggle Webcam"` menu item.

- [ ] **Step 1: Write failing tests in `tests/phase3_integration.rs`**

Cover:
1. `WaylandApp` handles `UiAction::JumpHeading(2)` (advances `playback.current_token_idx()` to heading 2, bumps `speech_epoch`, marks spring settling) and ignores out-of-range heading indices safely.
2. `WaylandApp` handles `UiAction::LoadScriptFile(path)` loading Markdown from disk cleanly and reporting status on missing file without crashing.
3. `WaylandApp` handles `UiAction::ToggleWebcam` / `UiAction::SetWebcamMode`: turning webcam `Off` clears `video_capture`, `video_frame_slot`, and `webcam_renderer` (`webcam_active() == false`), and missing camera/PipeWire falls back cleanly to `WebcamMode::Off` with an actionable `webcam_status` banner.
4. `draw_setup_ui` on `SettingsTab::Configuration` renders the **Frosted Blur (KDE Plasma)** checkbox, **Webcam (OBS-Safe PipeWire)** section (Off/Underlay/PiP, Camera selector, Resolution, Mirror, Dim, Blur, PiP Corner/Scale), and **Global Shortcuts & IPC** section; `draw_overlay_hud` renders `"Cam"` while staying `<= 44px` tall; `build_tray_menu_labels` includes webcam toggle label.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test phase3_integration`
Expected: FAIL.

- [ ] **Step 3: Wire everything cleanly across `src/ui/*`, `src/tray.rs`, `src/wayland/mod.rs`, and `src/main.rs`**

  - `src/wayland/mod.rs`:
    - Lazy webcam lifecycle: only spawn `VideoCaptureHandle` and create `WebcamRenderer` when `config.webcam.mode != WebcamMode::Off`; drop both + `video_frame_slot.clear()` immediately when switched to `Off` or on overlay hide/quit!
    - Drive frame updates smoothly when webcam is active (`needs_event_timer` / `is_animating` wakes at ~30fps when `video_frame_slot.latest_seq() != last_video_seq` so webcam animates smoothly even while paused!).
    - Start `DbusControlHandle` (always) and `GlobalShortcutsHandle` (when `config.shortcuts.enabled`) in `WaylandApp::run()`, sync `SharedAppStatus` in `post_dispatch()`, and cleanly drop handles on exit.
    - Apply `--webcam` CLI override on launch in `src/main.rs` → `WaylandApp::run()`.
    - Wire `UiAction::JumpHeading`, `UiAction::LoadScriptFile`, `UiAction::ToggleWebcam`, `UiAction::SetWebcamMode`, `UiAction::RefreshVideoDevices`, `UiAction::ConfigureGlobalShortcuts`.
  - `src/ui/setup.rs`: add Frosted Blur toggle, Webcam (OBS-Safe PipeWire) section, and Global Shortcuts & IPC section under `SettingsTab::Configuration`.
  - `src/ui/hud.rs`: add `"Cam"` toggle button (`UiAction::ToggleWebcam`) keeping `HUD_BAR_HEIGHT = 40.0` (`<= 44px`).
  - `src/tray.rs`: add `"Webcam"` checkmark item (`UiAction::ToggleWebcam`) to the Plasma tray menu.

- [ ] **Step 4: Run complete Phase 3 verification suite**

Run:
```bash
cargo fmt --check
cargo clippy --all-targets --offline -- -D warnings
cargo test --offline
cargo build --release --offline
cargo tree --locked --offline -d -p wgpu
```
Expected: ALL pass with 0 warnings, 0 failures, single `wgpu v30.0.2`, zero X11 deps, and freshly built `target/release/kprompter`.

- [ ] **Step 5: Commit**

```bash
git add src/ui/setup.rs src/ui/hud.rs src/ui/mod.rs src/tray.rs src/wayland/mod.rs src/main.rs tests/phase3_integration.rs
git commit -m "feat: integrate Phase 3 webcam UI, KWin blur, GlobalShortcuts, and D-Bus control"
```
