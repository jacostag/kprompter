# Kprompter Phase 1: Wayland Overlay, Markdown Renderer & Manual Mode Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build Phase 1 of **Kprompter**—a native Rust/Wayland teleprompter overlay with GPU Markdown rendering, monitor pinning, click-through corner pill, on-demand `egui-wgpu` Setup/HUD, Plasma 6 tray icon, live-reload/paste/quick-edit scripts, and first-class Manual WPM auto-scroll mode.

**Architecture:** Single native Rust binary split into headless, unit-tested core modules (`config`, `script`, `playback`, `wayland::{input_region, drag, fractional_scale}`) and thin platform/GPU shells (`render`, `wayland`, `ui`, `tray`). The overlay runs directly on `smithay-client-toolkit` + `wgpu` + `glyphon`, while Setup/Settings and the hover HUD render on demand via `egui-wgpu` sharing the same `wgpu::Device` and tearing down Setup surfaces on close.

**Tech Stack:** Rust (2021/2024 edition), `smithay-client-toolkit` + `calloop`, `wgpu`, `cosmic-text` + `glyphon`, `egui` + `egui-wgpu`, `ksni`, `pulldown-cmark`, `notify`, `ashpd`, `clap`, `serde` + `toml`, `directories`, `wl-clipboard-rs`.

**Spec:** [teleprompter.openspec.md](../../../teleprompter.openspec.md)

## Global Constraints

- **Wayland-native only:** No X11/XWayland dependency; no Electron/Tauri/WebView/CEF/JS runtimes.
- **App identity:** Binary `kprompter`, Wayland `app_id` & layer namespace `org.kprompter.Kprompter`, config `~/.config/kprompter/config.toml`, models dir `~/.local/share/kprompter/models/`.
- **Single shared `wgpu` version:** `wgpu`, `glyphon`, and `egui-wgpu` must resolve to one shared `wgpu` major version (`cargo tree -d -p wgpu` must report zero duplicates).
- **Resource & frame budgets:** Idle overlay RSS (Setup closed, no ASR) < 40 MB; manual scroll/hotkey latency < 16 ms; all redraws and drag/resize updates throttled to `wl_surface::frame`; premultiplied alpha (`PreMultiplied`) surface compositing.
- **Coding style & Git:** 2-space indentation where formatting config applies (`rustfmt.toml` or standard `cargo fmt`); commit cleanly after each task.

## Review Focus

1. **Empty, whitespace-only, or stage-cues-only Markdown scripts:** Must render a clean empty state without divide-by-zero in progress/ETA math or out-of-bounds token indexing (pinned in Tasks 2 & 3).
2. **External editor atomic-save live-reload (rename-over-inode & duplicate bursts):** Watching the parent directory with debounce must reload reliably on Vim/Neovim/VS Code/Obsidian atomic saves and preserve the reader's anchor token (pinned in Task 2).
3. **Disconnected or renamed pinned `wl_output`:** If `config.pinned_output` is absent at startup or unplugged at runtime, fall back cleanly to the first available output without crashing or clobbering the saved name (pinned in Task 6).
4. **Zero-sized initial compositor `configure(0, 0)` and edge-clamped corner pill:** `xdg_toplevel` initial `(0, 0)` configure must resolve to configured overlay size, and the 28×20px click-through corner pill must always stay inside visible surface bounds (pinned in Task 4).
5. **Partial/malformed `config.toml` or invalid `--stdin` input:** Missing TOML fields must default gracefully; syntactically broken TOML must warn and fall back to defaults instead of crashing; empty/non-UTF-8 stdin must return a clean error (pinned in Task 1).

---

## File Structure

```text
Cargo.toml
src/
  lib.rs                      # Public module exports for unit & integration tests
  main.rs                     # CLI (clap), stdin/file bootstrap, calloop entry point
  config.rs                   # AppConfig, ShellMode, ThemePreset, OverlayGeometry, XDG TOML I/O
  script/
    mod.rs                    # ScriptDocument, ScriptBlock, ScriptToken, StyleFlags, reanchor_cursor
    markdown.rs               # pulldown-cmark parser -> headings, emphasis, links (URL-stripped), stage cues
    watcher.rs                # notify parent-dir watcher with debounce + atomic-save handling
  playback/
    mod.rs                    # PlaybackController: Manual WPM, spring kinematics, 3-2-1 countdown, ETA/progress
  wayland/
    mod.rs                    # Calloop + WaylandSource AppState, Dual-Shell, wl_output pinning, DnD, shortcuts
    input_region.rs           # InputRegionState: interactive vs click-through corner pill + HUD expansion
    drag.rs                   # DragResizeController: frame-throttled margin/size drag & edge resize clamping
    fractional_scale.rs       # wp_fractional_scale_v1 + wp_viewporter scale_120 -> physical px helpers
  render/
    mod.rs                    # Shared WgpuContext (Instance, Adapter, Device, Queue), Premultiplied Surface
    overlay.rs                # OverlayRenderer: scrim, reading line, edge fade shader, glyphon layout, ETA/countdown
    shaders/overlay.wgsl      # Background scrim, reading-line marker, top/bottom 10% alpha fade mask
    egui_bridge.rs            # Shared egui-wgpu renderer wrapper + SCTK event -> egui::RawInput adapter
  ui/
    mod.rs                    # UiAction enum shared by hover HUD, Setup window, and Tray
    hud.rs                    # Floating overlay hover control HUD (egui)
    setup.rs                  # On-demand Setup/Settings xdg_toplevel window (egui-wgpu), torn down on close
  tray.rs                     # StatusNotifierItem (ksni) tray menu emitting UiAction via calloop channel
tests/
  config_roundtrip.rs
  markdown_tokens.rs
  playback_kinematics.rs
  input_and_drag.rs
```

---

### Task 1: Project Scaffold, Config Schema & CLI Bootstrap

**Files:**
- Create: `Cargo.toml`
- Create: `src/lib.rs`
- Create: `src/config.rs`
- Create: `src/main.rs`
- Test: `tests/config_roundtrip.rs`

**Interfaces:**
- Consumes: none
- Produces:
  - `kprompter::config::{AppConfig, ShellMode, ThemePreset, OverlayGeometry, FontConfig, PlaybackConfig, ConfigLoadResult}`
  - `AppConfig::default_path() -> PathBuf` (`~/.config/kprompter/config.toml`)
  - `AppConfig::load_from_str(raw: &str) -> ConfigLoadResult`
  - `AppConfig::load_or_default(path: &Path) -> ConfigLoadResult`
  - `AppConfig::save(&self, path: &Path) -> std::io::Result<()>`
  - `kprompter::cli::{CliArgs, ScriptSource}` (parsed via `clap`: optional file path or `"-"` for stdin, `--setup`, `--shell <layer|toplevel>`, `--wpm <u16>`)

- [ ] **Step 1: Scaffold `Cargo.toml` and verify single `wgpu` dependency graph**

Create `Cargo.toml` with package `name = "kprompter"`, `edition = "2024"`, and compatible crate versions for `smithay-client-toolkit`, `calloop`, `wgpu`, `glyphon`, `cosmic-text`, `egui`, `egui-wgpu`, `ksni`, `pulldown-cmark`, `notify`, `ashpd`, `clap` (derive), `serde` (derive), `toml`, `directories`, `wl-clipboard-rs`, `bytemuck`, `tracing`, `tracing-subscriber`, `thiserror`. Pin `glyphon` and `egui-wgpu` to matching `wgpu` major versions (e.g., check `cargo tree -d -p wgpu`).

Run: `cargo check --tests` and `cargo tree -d -p wgpu`
Expected: `cargo check` compiles empty `src/lib.rs`/`src/main.rs` cleanly; `cargo tree -d -p wgpu` prints no duplicate `wgpu` versions.

- [ ] **Step 2: Write failing config and CLI tests in `tests/config_roundtrip.rs`**

```rust
#[test]
fn defaults_match_openspec_values() {
  let cfg = AppConfig::default();
  assert_eq!(cfg.shell_mode, ShellMode::LayerShell);
  assert!(cfg.overlay_interactive_default);
  assert_eq!(cfg.theme, ThemePreset::DarkTranslucent);
  assert!((cfg.background_opacity - 0.78).abs() < 1e-4);
  assert!((cfg.reading_line_ratio - 0.28).abs() < 1e-4);
  assert_eq!(cfg.playback.manual_wpm, 140);
  assert_eq!(cfg.playback.countdown_seconds, 3);
}

#[test]
fn partial_toml_fills_missing_fields_from_defaults() {
  let res = AppConfig::load_from_str("pinned_output = \"DP-2\"\n[playback]\nmanual_wpm = 165\n");
  assert!(res.warning.is_none());
  assert_eq!(res.config.pinned_output.as_deref(), Some("DP-2"));
  assert_eq!(res.config.playback.manual_wpm, 165);
  assert_eq!(res.config.shell_mode, ShellMode::LayerShell);
}

#[test]
fn malformed_toml_returns_defaults_with_warning() {
  let res = AppConfig::load_from_str("shell_mode = [broken");
  assert!(res.warning.is_some());
  assert_eq!(res.config, AppConfig::default());
}

#[test]
fn toml_roundtrip_preserves_all_fields() {
  let dir = std::env::temp_dir().join("kprompter_cfg_test");
  let path = dir.join("config.toml");
  let mut cfg = AppConfig::default();
  cfg.shell_mode = ShellMode::XdgToplevel;
  cfg.pinned_output = Some("HDMI-A-1".into());
  cfg.geometry = OverlayGeometry { width: 920, height: 300, top_margin: 12, horizontal_offset: -40 };
  cfg.save(&path).unwrap();
  let loaded = AppConfig::load_or_default(&path);
  assert!(loaded.warning.is_none());
  assert_eq!(loaded.config, cfg);
  let _ = std::fs::remove_dir_all(&dir);
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test --test config_roundtrip`
Expected: FAIL (missing `config` module / types).

- [ ] **Step 4: Implement `src/config.rs`, `src/lib.rs`, and CLI parsing in `src/main.rs`**

Implement `AppConfig` (with `#[serde(default)]` on every struct), `ShellMode::{LayerShell, XdgToplevel}`, `ThemePreset::{DarkTranslucent, Light, ChromaGreen, ChromaBlue}`, `OverlayGeometry` (default `780×260`, `top_margin: 8`, `horizontal_offset: 0`), `FontConfig` (default family `"Sans"`, `base_size_px: 34.0`, `line_height: 1.45`, `padding_x: 32.0`), `PlaybackConfig` (`manual_wpm: 140`, `countdown_enabled: true`, `countdown_seconds: 3`, `show_progress_eta: true`). In `src/main.rs`, handle `read_stdin_script(reader: impl Read) -> Result<String, ScriptInputError>` returning a clean error on invalid UTF-8 or empty stdin.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test --test config_roundtrip`
Expected: PASS (4 passed, 0 failed).

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock src/lib.rs src/config.rs src/main.rs tests/config_roundtrip.rs
git commit -m "feat: scaffold kprompter crate, XDG TOML config, and CLI parser"
```

---

### Task 2: Markdown Script Engine, Stage Cues & Anchor-Preserving Live-Reload

**Files:**
- Create: `src/script/mod.rs`
- Create: `src/script/markdown.rs`
- Create: `src/script/watcher.rs`
- Modify: `src/lib.rs` (export `pub mod script;`)
- Test: `tests/markdown_tokens.rs`

**Interfaces:**
- Consumes: none
- Produces:
  - `ScriptDocument { blocks: Vec<ScriptBlock>, tokens: Vec<ScriptToken>, spoken_word_count: usize }`
  - `ScriptBlock { kind: BlockKind, spans: Vec<StyledSpan> }` (`BlockKind::{Heading(u8), Paragraph, ListItem { ordered: Option<u64>, depth: u8 }, BlockQuote, HorizontalRule}`)
  - `StyledSpan { text: String, style: StyleFlags, token_range: Range<u32> }` (`StyleFlags`: `bold`, `italic`, `is_cue`, `is_heading`)
  - `ScriptToken { token_id: u32, raw_text: String, normalized: String, is_spoken: bool, y_top: f32, y_bottom: f32 }`
  - `parse_markdown(input: &str, blockquotes_are_cues: bool) -> ScriptDocument`
  - `reanchor_cursor(old_doc: &ScriptDocument, old_cursor: usize, new_doc: &ScriptDocument) -> usize`
  - `ScriptWatcher::start(path: PathBuf, on_change: impl Fn(PathBuf) + Send + 'static) -> notify::Result<ScriptWatcher>`

- [ ] **Step 1: Write failing Markdown, stage-cue, reanchor, and atomic-save watcher tests in `tests/markdown_tokens.rs`**

```rust
#[test]
fn parses_headings_emphasis_lists_hr_and_strips_link_urls() {
  let md = "# Intro\nWelcome to **Kprompter** with *live* [docs](https://example.com/secret).\n\n---\n- Item one\n";
  let doc = parse_markdown(md, false);
  let spoken: Vec<&str> = doc.tokens.iter().filter(|t| t.is_spoken).map(|t| t.normalized.as_str()).collect();
  assert_eq!(spoken, vec!["intro", "welcome", "to", "kprompter", "with", "live", "docs", "item", "one"]);
  assert!(!spoken.iter().any(|w| w.contains("https") || w.contains("example")));
}

#[test]
fn marks_bracket_cues_html_comments_and_optional_blockquotes_non_spoken() {
  let md = "Hello [PAUSE] world <!-- secret note -->\n\n> [SMILE] look at lens\n\nNext line";
  let doc = parse_markdown(md, true);
  let spoken: Vec<&str> = doc.tokens.iter().filter(|t| t.is_spoken).map(|t| t.normalized.as_str()).collect();
  assert_eq!(spoken, vec!["hello", "world", "next", "line"]);
  assert!(doc.tokens.iter().any(|t| !t.is_spoken && t.raw_text.contains("[PAUSE]")));
}

#[test]
fn handles_empty_and_cues_only_scripts_safely() {
  let empty = parse_markdown("   \n\n", false);
  assert_eq!(empty.spoken_word_count, 0);
  assert!(empty.tokens.is_empty());

  let cues_only = parse_markdown("[PAUSE] <!-- note -->", false);
  assert_eq!(cues_only.spoken_word_count, 0);
  assert_eq!(reanchor_cursor(&cues_only, 0, &empty), 0);
}

#[test]
fn reanchor_preserves_reading_position_across_edits_above_cursor() {
  let old_doc = parse_markdown("One two three.\n\nAlpha beta gamma delta epsilon.", false);
  let new_doc = parse_markdown("Inserted intro sentence here.\n\nOne two three.\n\nAlpha beta gamma delta epsilon.", false);
  let old_idx = old_doc.tokens.iter().position(|t| t.normalized == "gamma").unwrap();
  let new_idx = reanchor_cursor(&old_doc, old_idx, &new_doc);
  assert_eq!(new_doc.tokens[new_idx].normalized, "gamma");
}

#[test]
fn watcher_fires_on_atomic_rename_save() {
  let dir = std::env::temp_dir().join("kprompter_watch_test");
  std::fs::create_dir_all(&dir).unwrap();
  let target = dir.join("script.md");
  let tmp = dir.join(".script.md.tmp");
  std::fs::write(&target, "v1").unwrap();
  let (tx, rx) = std::sync::mpsc::channel();
  let _watcher = ScriptWatcher::start(target.clone(), move |p| { let _ = tx.send(p); }).unwrap();
  std::fs::write(&tmp, "v2").unwrap();
  std::fs::rename(&tmp, &target).unwrap();
  let changed = rx.recv_timeout(std::time::Duration::from_secs(2)).expect("atomic save should trigger watcher");
  assert_eq!(changed, target);
  let _ = std::fs::remove_dir_all(&dir);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test markdown_tokens`
Expected: FAIL (missing `script` module).

- [ ] **Step 3: Implement `src/script/markdown.rs`, `src/script/mod.rs`, and `src/script/watcher.rs`**

- `markdown.rs`: Walk `pulldown_cmark::Parser` events; strip HTML comments (`<!-- ... -->`) into non-spoken cue tokens (not rendered), split inline `[...]` cues into `StyleFlags { is_cue: true }` spans (`is_spoken = false`), emit link text only while ignoring link destinations, scale heading levels `1..=6` (`1.6x, 1.35x, 1.15x, 1.05x, 1.0x, 0.95x`), normalize token text (lowercase, strip outer punctuation).
- `reanchor_cursor`: Match a 5-token spoken context window (`[old_cursor - 2 ..= old_cursor + 2]`) against `new_doc.tokens` by best exact-match overlap, preferring the match closest to `old_cursor`, clamping to `0` on empty docs.
- `watcher.rs`: Watch `path.parent()` non-recursively via `notify::recommended_watcher`, filtering events whose affected paths match `path.file_name()`, debouncing bursts (~120ms) so atomic editor saves (`write tmp` + `rename`) trigger a single reload.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --test markdown_tokens`
Expected: PASS (5 passed, 0 failed).

- [ ] **Step 5: Commit**

```bash
git add src/lib.rs src/script/ tests/markdown_tokens.rs
git commit -m "feat: add Markdown parser, stage cues, anchor-preserving reload, and atomic-save watcher"
```

---

### Task 3: Manual WPM Playback Engine, Smooth Kinematics, Countdown & Progress/ETA

**Files:**
- Create: `src/playback/mod.rs`
- Modify: `src/lib.rs` (export `pub mod playback;`)
- Test: `tests/playback_kinematics.rs`

**Interfaces:**
- Consumes: `crate::script::{ScriptDocument, ScriptToken}`
- Produces:
  - `PlaybackMode::{ManualWpm, VoiceSync}` (Phase 1 defaults to `ManualWpm`)
  - `PlaybackState::{Paused, Countdown { remaining_secs: f32 }, Playing}`
  - `ProgressStats { fraction: f32, remaining_seconds: u32, current_word_idx: usize, total_spoken_words: usize }`
  - `PlaybackController`:
    - `new(manual_wpm: u16, countdown_enabled: bool, countdown_seconds: u8) -> Self`
    - `state(&self) -> PlaybackState`, `scroll_y(&self) -> f32`
    - `toggle_play_pause(&mut self)`
    - `start_with_countdown(&mut self)` / `reset_to_top(&mut self, with_countdown: bool)`
    - `adjust_wpm(&mut self, delta: i16)` (clamped `40..=320`)
    - `manual_scroll_delta(&mut self, dy_px: f32, tokens: &[ScriptToken], reading_line_y: f32, max_scroll_y: f32)`
    - `set_target_token(&mut self, token_idx: usize, tokens: &[ScriptToken], reading_line_y: f32)` (hook for Phase 2 ASR & manual jumps)
    - `tick(&mut self, dt_secs: f32, tokens: &[ScriptToken], reading_line_y: f32, content_height: f32) -> f32` (returns current `scroll_y`)
    - `progress(&self, tokens: &[ScriptToken], content_height: f32) -> ProgressStats`

- [ ] **Step 1: Write failing playback tests in `tests/playback_kinematics.rs`**

```rust
fn sample_tokens(count: usize) -> Vec<ScriptToken> {
  (0..count).map(|i| ScriptToken {
    token_id: i as u32,
    raw_text: format!("word{i}"),
    normalized: format!("word{i}"),
    is_spoken: true,
    y_top: (i / 5) as f32 * 48.0,
    y_bottom: (i / 5) as f32 * 48.0 + 40.0,
  }).collect()
}

#[test]
fn countdown_transitions_into_playing_without_scrolling_early() {
  let tokens = sample_tokens(100);
  let mut ctrl = PlaybackController::new(150, true, 3);
  ctrl.start_with_countdown();
  assert!(matches!(ctrl.state(), PlaybackState::Countdown { .. }));
  let y1 = ctrl.tick(1.5, &tokens, 80.0, 960.0);
  assert_eq!(y1, 0.0);
  let _ = ctrl.tick(1.6, &tokens, 80.0, 960.0);
  assert_eq!(ctrl.state(), PlaybackState::Playing);
  let y2 = ctrl.tick(0.5, &tokens, 80.0, 960.0);
  assert!(y2 > 0.0);
}

#[test]
fn manual_wpm_advances_proportionally_and_clamps_bounds() {
  let tokens = sample_tokens(200);
  let mut ctrl = PlaybackController::new(120, false, 0);
  ctrl.toggle_play_pause();
  let y_slow = ctrl.tick(1.0, &tokens, 80.0, 1920.0);
  ctrl.reset_to_top(false);
  ctrl.adjust_wpm(120); // 240 WPM
  ctrl.toggle_play_pause();
  let y_fast = ctrl.tick(1.0, &tokens, 80.0, 1920.0);
  assert!((y_fast / y_slow - 2.0).abs() < 0.05);
}

#[test]
fn critically_damped_spring_converges_without_overshoot() {
  let tokens = sample_tokens(100);
  let mut ctrl = PlaybackController::new(140, false, 0);
  ctrl.set_target_token(40, &tokens, 80.0); // target y_top = 8 * 48 = 384 -> target_y = 304
  let mut max_y = 0.0_f32;
  for _ in 0..120 {
    let y = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 960.0);
    max_y = max_y.max(y);
  }
  assert!(max_y <= 304.5, "spring must not overshoot target_y=304 (got {max_y})");
  assert!((ctrl.scroll_y() - 304.0).abs() < 1.0);
}

#[test]
fn progress_and_eta_handle_empty_or_short_scripts_without_nan() {
  let ctrl = PlaybackController::new(150, false, 0);
  let stats = ctrl.progress(&[], 0.0);
  assert_eq!(stats.fraction, 0.0);
  assert_eq!(stats.remaining_seconds, 0);
  assert_eq!(stats.total_spoken_words, 0);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test playback_kinematics`
Expected: FAIL (missing `playback` module).

- [ ] **Step 3: Implement `src/playback/mod.rs`**

- Derive average vertical pixels-per-word from `tokens` (`content_height / spoken_word_count`, falling back to `8.0 px/word` when zero) so `ManualWpm` advances `target_y` at `(manual_wpm as f32 / 60.0) * px_per_word * dt`.
- Smooth `scroll_y` toward `target_y` using an analytic critically damped spring (`omega = 10.0 rad/s`: `exp = (-omega * dt).exp()`, `x = target + (dx + (v + omega * dx) * dt) * exp`) so sudden target jumps or manual scroll wheel nudges never overshoot or jitter at 60–144Hz.
- Clamp `dt_secs` to `0.1` max (preventing leaps after sleep/tab switch) and clamp `scroll_y` to `0.0..=max_scroll_y`.
- Guard `progress()` against `total_spoken_words == 0` or `content_height <= 0.0`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --test playback_kinematics`
Expected: PASS (4 passed, 0 failed).

- [ ] **Step 5: Commit**

```bash
git add src/lib.rs src/playback/ tests/playback_kinematics.rs
git commit -m "feat: add Manual WPM playback, critically damped scroll kinematics, countdown, and ETA"
```

---

### Task 4: Click-Through Corner Pill, Frame-Throttled Drag/Resize & HiDPI Scaling Math

**Files:**
- Create: `src/wayland/input_region.rs`
- Create: `src/wayland/drag.rs`
- Create: `src/wayland/fractional_scale.rs`
- Create: `src/wayland/mod.rs` (minimal module declaration for now)
- Modify: `src/lib.rs` (export `pub mod wayland;`)
- Test: `tests/input_and_drag.rs`

**Interfaces:**
- Consumes: `crate::config::OverlayGeometry`
- Produces:
  - `RectI32 { x: i32, y: i32, width: i32, height: i32 }` (with `contains(x: f64, y: f64) -> bool`)
  - `InputRegionState`:
    - Constants: `CORNER_PILL_W = 28`, `CORNER_PILL_H = 20`, `HUD_HEIGHT = 44`, `PILL_MARGIN = 6`
    - `new(click_through: bool) -> Self`
    - `is_click_through(&self) -> bool`, `hud_visible(&self) -> bool`
    - `toggle_click_through(&mut self, surface_w: i32, surface_h: i32) -> Vec<RectI32>`
    - `on_pointer_enter(&mut self, x: f64, y: f64, surface_w: i32, surface_h: i32) -> Option<Vec<RectI32>>`
    - `on_pointer_motion(&mut self, x: f64, y: f64, surface_w: i32, surface_h: i32) -> Option<Vec<RectI32>>`
    - `on_pointer_leave(&mut self, surface_w: i32, surface_h: i32) -> Option<Vec<RectI32>>`
    - `active_rects(&self, surface_w: i32, surface_h: i32) -> Vec<RectI32>` (empty `Option<Vec>` when no `wl_region` change needed; `Vec<RectI32>` = full surface when interactive, corner pill only when click-through + collapsed, corner pill + top HUD bar when click-through + expanded)
  - `DragResizeController`:
    - Constants: `MIN_WIDTH = 320`, `MIN_HEIGHT = 160`, `RESIZE_EDGE_PX = 8`
    - `hit_test_edge(&self, x: f64, y: f64, geom: OverlayGeometry) -> DragMode` (`Move`, `ResizeLeft`, `ResizeRight`, `ResizeBottom`, `ResizeBottomLeft`, `ResizeBottomRight`, `None`)
    - `begin(&mut self, mode: DragMode, pointer_xy: (f64, f64), geom: OverlayGeometry)`
    - `on_motion(&mut self, pointer_xy: (f64, f64))` (accumulates incremental delta; never mutates directly until frame gate opens)
    - `flush_on_frame(&mut self, output_size: (u32, u32)) -> Option<OverlayGeometry>`
    - `resolve_configure_size(configured: (u32, u32), fallback: OverlayGeometry) -> (u32, u32)` (resolves `(0, 0)` to `fallback`)
  - `FractionalScale`:
    - `from_scale_120(scale_120: u32) -> Self` (default `120` = 1.0x)
    - `logical_to_physical(&self, logical_w: u32, logical_h: u32) -> (u32, u32)` (rounds cleanly, min `1×1`)
    - `scale_factor(&self) -> f32`

- [ ] **Step 1: Write failing input-region, drag/resize, and fractional-scale tests in `tests/input_and_drag.rs`**

```rust
#[test]
fn click_through_keeps_corner_pill_and_expands_hud_on_pill_hover() {
  let mut state = InputRegionState::new(false); // interactive default
  assert_eq!(state.active_rects(780, 260), vec![RectI32 { x: 0, y: 0, width: 780, height: 260 }]);

  let rects = state.toggle_click_through(780, 260);
  assert!(state.is_click_through());
  assert_eq!(rects.len(), 1);
  let pill = rects[0];
  assert_eq!((pill.width, pill.height), (28, 20));
  assert!(pill.x >= 0 && pill.x + pill.width <= 780);
  assert!(pill.y >= 0 && pill.y + pill.height <= 260);

  // Hovering the pill expands input region to include the HUD bar
  let expanded = state.on_pointer_enter((pill.x + 4) as f64, (pill.y + 4) as f64, 780, 260);
  assert!(expanded.is_some());
  assert!(state.hud_visible());

  // Pointer leave collapses back to the corner pill only
  let collapsed = state.on_pointer_leave(780, 260);
  assert_eq!(collapsed, Some(vec![pill]));
  assert!(!state.hud_visible());
}

#[test]
fn drag_throttles_to_frame_and_clamps_within_output_bounds() {
  let mut drag = DragResizeController::default();
  let start = OverlayGeometry { width: 780, height: 260, top_margin: 8, horizontal_offset: 0 };
  drag.begin(DragMode::Move, (100.0, 50.0), start);
  drag.on_motion((140.0, 75.0));
  drag.on_motion((160.0, 90.0));
  let updated = drag.flush_on_frame((1920, 1080)).expect("pending drag produces update");
  assert_eq!(updated.horizontal_offset, 60);
  assert_eq!(updated.top_margin, 48);
  assert!(drag.flush_on_frame((1920, 1080)).is_none(), "second flush without motion is a no-op");

  // Clamps extreme negative top margin to 0
  drag.on_motion((160.0, -500.0));
  let clamped = drag.flush_on_frame((1920, 1080)).unwrap();
  assert_eq!(clamped.top_margin, 0);
}

#[test]
fn zero_configure_falls_back_to_saved_geometry_and_fractional_scale_rounds_cleanly() {
  let fallback = OverlayGeometry { width: 780, height: 260, top_margin: 8, horizontal_offset: 0 };
  assert_eq!(DragResizeController::resolve_configure_size((0, 0), fallback), (780, 260));
  assert_eq!(DragResizeController::resolve_configure_size((900, 300), fallback), (900, 300));

  let scale = FractionalScale::from_scale_120(150); // 125%
  assert!((scale.scale_factor() - 1.25).abs() < 1e-4);
  assert_eq!(scale.logical_to_physical(780, 260), (975, 325));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test input_and_drag`
Expected: FAIL (missing `wayland` submodules).

- [ ] **Step 3: Implement `input_region.rs`, `drag.rs`, `fractional_scale.rs`, and `wayland/mod.rs` stub**

- `input_region.rs`: Place the 28×20px pill at top-right `(surface_w - 28 - 6).max(0), 6` clamped within `(surface_w, surface_h)`; when expanded in click-through mode, return the top HUD strip `RectI32 { x: 0, y: 0, width: surface_w, height: HUD_HEIGHT.min(surface_h) }`.
- `drag.rs`: Compute incremental deltas from last pointer position (critical on `wlr-layer-shell` because moving margins shifts surface-local coordinates under the cursor), accumulate until `flush_on_frame()`, clamp `top_margin` to `0..=(output_h - height)` and `horizontal_offset` within `±(output_w - width) / 2`, clamp resize to `MIN_WIDTH..=output_w` and `MIN_HEIGHT..=output_h`.
- `fractional_scale.rs`: `((logical as u64 * scale_120 as u64 + 60) / 120).max(1) as u32`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --test input_and_drag`
Expected: PASS (3 passed, 0 failed).

- [ ] **Step 5: Commit**

```bash
git add src/lib.rs src/wayland/ tests/input_and_drag.rs
git commit -m "feat: add click-through corner pill, frame-throttled drag/resize, and HiDPI scaling"
```

---

### Task 5: Shared `wgpu` Context, `glyphon` Markdown Renderer & Edge-Fade Shaders

**Files:**
- Create: `src/render/mod.rs`
- Create: `src/render/overlay.rs`
- Create: `src/render/shaders/overlay.wgsl`
- Modify: `src/lib.rs` (export `pub mod render;`)

**Interfaces:**
- Consumes: `crate::config::{AppConfig, ThemePreset}`, `crate::script::{ScriptDocument, ScriptBlock, BlockKind, StyleFlags}`, `crate::playback::{PlaybackState, ProgressStats}`
- Produces:
  - `WgpuContext { instance: wgpu::Instance, adapter: wgpu::Adapter, device: wgpu::Device, queue: wgpu::Queue }`
    - `WgpuContext::new() -> Result<Self, RenderError>` (Vulkan/GL backends)
    - `create_surface(&self, raw_display: RawDisplayHandle, raw_window: RawWindowHandle, phys_w: u32, phys_h: u32) -> Result<ConfiguredSurface, RenderError>` (explicitly selects `CompositeAlphaMode::PreMultiplied` when available, `PresentMode::Fifo`)
  - `OverlayRenderer`:
    - `new(ctx: &WgpuContext, format: wgpu::TextureFormat) -> Self`
    - `rebuild_layout(&mut self, doc: &mut ScriptDocument, cfg: &AppConfig, logical_w: f32, scale: f32) -> f32` (shapes Markdown blocks into `cosmic_text::Buffer`, populates `token.y_top`/`token.y_bottom` on `doc.tokens`, returns total `content_height`)
    - `render_frame(&mut self, ctx: &WgpuContext, surface: &ConfiguredSurface, params: OverlayFrameParams, hud_pass: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::TextureView, &mut wgpu::RenderPass<'static>)) -> Result<(), RenderError>`

- [ ] **Step 1: Write unit test for shader/theme color math and layout Y-coordinate monotonicity in `src/render/overlay.rs`**

Add `#[cfg(test)]` tests verifying:
1. `theme_palette(ThemePreset::DarkTranslucent, 0.78)` produces premultiplied background RGBA with alpha `0.78`, `#F5F5F5` body text, and `#FFD166` heading accent.
2. `shape_document_layout(&mut font_system, &mut doc, &cfg, 720.0)` populates non-decreasing `y_top <= y_bottom` across all spoken tokens in a multi-paragraph + heading Markdown document and returns `content_height > 0.0` (runs headlessly on CPU via `cosmic_text::FontSystem::new()` without needing a GPU).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test render::overlay::tests`
Expected: FAIL (missing `render` module).

- [ ] **Step 3: Implement `src/render/mod.rs`, `src/render/shaders/overlay.wgsl`, and `src/render/overlay.rs`**

- `overlay.wgsl`:
  - Background scrim pass (premultiplied rounded rect + subtle reading-line horizontal indicator at `reading_line_ratio` and subtle corner-pill indicator when `click_through == true`).
  - Post-text edge fade mask pass (or multiplicative alpha mask) fading top 10% (`0.0..0.10`) and bottom 10% (`0.90..1.0`) smoothly using `smoothstep`.
- `overlay.rs`:
  - `glyphon::{Cache, FontSystem, SwashCache, TextAtlas, TextRenderer, Viewport, TextArea, TextBounds, Resolution}`.
  - Render main scrolling Markdown buffer clipped to viewport, subtle top-right/bottom-right progress & ETA text (`"42% • ~2:15 left"`), empty-script prompt (`"Drop a .md file, paste from clipboard, or open Setup (S)"`), and centered large `3` / `2` / `1` countdown text when `PlaybackState::Countdown`.
  - Allow caller's `hud_pass` closure to draw on-demand `egui-wgpu` hover HUD into the same frame after text + fade mask so HUD controls are never faded out.

- [ ] **Step 4: Run tests and check compilation**

Run: `cargo test render::overlay::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/lib.rs src/render/
git commit -m "feat: add shared wgpu context, glyphon Markdown renderer, and edge-fade shader"
```

---

### Task 6: Wayland Dual-Shell Overlay (`wlr-layer-shell` + `xdg_toplevel`) & Monitor Pinning

**Files:**
- Modify: `src/wayland/mod.rs`
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `crate::config::*`, `crate::script::*`, `crate::playback::*`, `crate::render::*`, `crate::wayland::{input_region::*, drag::*, fractional_scale::*}`
- Produces:
  - `OutputInfo { name: String, description: String, logical_size: (u32, u32) }`
  - `OverlayShell::{Layer(LayerSurface), Xdg(Window)}`
  - `WaylandApp`:
    - `run(config: AppConfig, initial_script: Option<(String, Option<PathBuf>)>, open_setup: bool) -> Result<(), AppError>`
    - `select_output(outputs: &[OutputInfo], pinned_name: Option<&str>) -> Option<usize>` (unit-tested fallback logic)
    - `switch_shell_mode(&mut self, mode: ShellMode)` (recreates overlay surface cleanly on `LayerShell` vs `XdgToplevel` without losing script/scroll state)
    - `apply_input_region(&self, rects: &[RectI32])` (commits `wl_region` to `wl_surface`)
    - `handle_key_shortcut(&mut self, keysym: Keysym)` (`Space` play/pause, `Up`/`Down` WPM ±10, `R`/`Home` reset+countdown, `C` toggle click-through, `S` toggle Setup, `Escape` hide/exit)

- [ ] **Step 1: Write failing unit tests for monitor pinning fallback and keyboard shortcut dispatch in `src/wayland/mod.rs`**

Add `#[cfg(test)]` tests verifying:
1. `select_output(&outputs, Some("DP-2"))` picks `"DP-2"` when present, and falls back to index `0` when `"DP-2"` is disconnected (without modifying `config.pinned_output`).
2. `select_output(&[], Some("DP-2"))` returns `None` cleanly.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test wayland::tests`
Expected: FAIL (`select_output` not defined).

- [ ] **Step 3: Implement `src/wayland/mod.rs` and wire `src/main.rs`**

- Initialize `Connection::connect_to_env()`, `registry_queue_init`, `calloop::EventLoop` + `WaylandSource`.
- Bind `CompositorState`, `OutputState`, `SeatState`, `LayerShell` (optional — graceful fallback to `XdgShell` when absent), `XdgShell`, `DataDeviceManagerState` (drag-and-drop `text/uri-list` `.md` files), `wp_fractional_scale_manager_v1`, and `wp_viewporter`.
- Configure `LayerSurface`: `Layer::Overlay`, namespace `"org.kprompter.Kprompter"`, `Anchor::TOP`, `exclusive_zone(-1)`, `KeyboardInteractivity::OnDemand` (switching to `None` in click-through mode unless HUD expanded), bound to the resolved `wl_output`.
- Configure fallback/privacy `XdgToplevel`: `app_id = "org.kprompter.Kprompter"`, `title = "Kprompter"`, `DecorationMode::Client` (frameless).
- Drive frame-paced rendering via `wl_surface::frame` callbacks (`frame_pending` flag) + `calloop::timer` wakeups for smooth Manual WPM playback and `DragResizeController::flush_on_frame()`.
- Wire `ScriptWatcher` reloads through a `calloop::channel` so external `.md` edits re-parse, re-layout, and `reanchor_cursor()` seamlessly on the main thread.

- [ ] **Step 4: Run tests and verify full binary builds**

Run: `cargo test` and `cargo build`
Expected: All unit/integration tests PASS; `target/debug/kprompter` builds cleanly with zero warnings.

- [ ] **Step 5: Commit**

```bash
git add src/wayland/mod.rs src/main.rs
git commit -m "feat: implement Wayland dual-shell overlay, wl_output pinning, DnD, and frame-paced loop"
```

---

### Task 7: On-Demand `egui-wgpu` Bridge, Hover Control HUD & Setup/Settings Window

**Files:**
- Create: `src/ui/mod.rs`
- Create: `src/render/egui_bridge.rs`
- Create: `src/ui/hud.rs`
- Create: `src/ui/setup.rs`
- Modify: `src/lib.rs` (export `pub mod ui;`)
- Modify: `src/render/mod.rs` (export `pub mod egui_bridge;`)
- Modify: `src/wayland/mod.rs` (integrate HUD pass + lazy Setup `xdg_toplevel` window lifecycle)

**Interfaces:**
- Consumes: `crate::config::*`, `crate::playback::*`, `crate::render::WgpuContext`, `crate::wayland::OutputInfo`
- Produces:
  - `UiAction` enum:
    - `TogglePlayPause`, `Reset { with_countdown: bool }`, `AdjustWpm(i16)`
    - `ToggleClickThrough`, `ToggleOverlayVisible`, `OpenSetup`, `CloseSetup`, `Quit`
    - `OpenFileDialog`, `PasteFromClipboard`, `ApplyScriptEdit { text: String, save_to_disk: bool }`
    - `UpdateConfig(AppConfig)`
  - `EguiSurfaceBridge`:
    - `new(ctx: &WgpuContext, format: wgpu::TextureFormat) -> Self`
    - `push_pointer_motion(&mut self, pos: (f32, f32))` / `push_pointer_button(...)` / `push_scroll(...)` / `push_key(...)`
    - `paint(&mut self, ctx: &WgpuContext, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, phys_size: (u32, u32), ppp: f32, ui_fn: impl FnMut(&egui::Context))`
  - `draw_overlay_hud(egui_ctx: &egui::Context, snapshot: &HudSnapshot) -> Vec<UiAction>`
  - `draw_setup_ui(egui_ctx: &egui::Context, state: &mut SetupUiState, outputs: &[OutputInfo]) -> Vec<UiAction>`
  - `SetupWindow` (owns `xdg_shell::Window` + `ConfiguredSurface` + `EguiSurfaceBridge`; stored as `Option<SetupWindow>` in `WaylandApp` and set to `None` on close so GPU surface & egui textures are immediately freed)

- [ ] **Step 1: Write failing unit tests for `UiAction` HUD/Setup state transitions in `src/ui/mod.rs`**

Add `#[cfg(test)]` tests verifying:
1. Running `draw_overlay_hud` in a headless `egui::Context::default()` renders without panic in both interactive and click-through-expanded states, displaying Play/Pause, Reset, WPM, Click-Through, Setup, and Hide controls.
2. Running `draw_setup_ui` in a headless `egui::Context::default()` renders script quick-edit buffer, monitor dropdown (`outputs`), shell mode radio (`LayerShell` vs `XdgToplevel`), font/opacity/reading-line/countdown/WPM controls without panic.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test ui::tests`
Expected: FAIL (missing `ui` module).

- [ ] **Step 3: Implement `egui_bridge.rs`, `ui/mod.rs`, `ui/hud.rs`, `ui/setup.rs`, and wire into `wayland/mod.rs`**

- `egui_bridge.rs`: Translate SCTK `PointerEvent` and `KeyEvent` + UTF-8 text into `egui::RawInput`; upload via `egui_wgpu::Renderer::update_buffers` and draw via `Renderer::render(&mut rpass.forget_lifetime(), ...)`.
- `hud.rs`: Compact top bar (`height <= 44px`) drawn over the overlay only when `InputRegionState::hud_visible()` is true; emits `UiAction`s on button click.
- `setup.rs`: Standard `xdg_toplevel` window (`title = "Kprompter Setup"`, `app_id = "org.kprompter.Kprompter"`), lazily created on `UiAction::OpenSetup` and dropped (`self.setup_window = None`) on `WindowHandler::request_close` or `UiAction::CloseSetup`. Includes:
  - Load `.md` via `ashpd::desktop::file_chooser::SelectedFiles::open_file()` (spawned on background thread, result returned via `calloop::channel`).
  - Paste from clipboard via `wl-clipboard-rs` (`get_contents`).
  - Multi-line quick-edit `egui::TextEdit` + Apply / Save buttons.
  - Monitor selector (`wl_output` list), Shell mode toggle (`wlr-layer-shell` vs `xdg_toplevel`), Theme/Font/Opacity/Reading-Line/Countdown/Manual WPM controls (persisting to `AppConfig::default_path()`).

- [ ] **Step 4: Run tests and check build**

Run: `cargo test` and `cargo build`
Expected: All tests PASS; binary compiles cleanly.

- [ ] **Step 5: Commit**

```bash
git add src/lib.rs src/render/ src/ui/ src/wayland/mod.rs
git commit -m "feat: add on-demand egui-wgpu Setup window and overlay hover HUD"
```

---

### Task 8: Plasma 6 `StatusNotifierItem` Tray Icon & End-to-End Phase 1 Verification

**Files:**
- Create: `src/tray.rs`
- Modify: `src/lib.rs` (export `pub mod tray;`)
- Modify: `src/wayland/mod.rs` (spawn tray service & subscribe to `calloop::channel<UiAction>`)

**Interfaces:**
- Consumes: `crate::ui::UiAction`
- Produces:
  - `TrayStateSnapshot { overlay_visible: bool, is_playing: bool, click_through: bool }`
  - `TrayHandle`:
    - `spawn(tx: calloop::channel::Sender<UiAction>, initial: TrayStateSnapshot) -> Result<TrayHandle, TrayError>`
    - `update(&self, snapshot: TrayStateSnapshot)` (updates dynamic menu labels/checkmarks via `ksni::Handle::update`)

- [ ] **Step 1: Write failing unit test for tray menu item construction in `src/tray.rs`**

Add `#[cfg(test)]` verifying that `build_tray_menu_labels(&TrayStateSnapshot)` reflects live state: `"Hide Overlay"` vs `"Show Overlay"`, `"Pause"` vs `"Play"`, checkmark state for `"Click-Through Mode"`, `"Open Setup…"`, and `"Quit"`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test tray::tests`
Expected: FAIL (missing `tray` module).

- [ ] **Step 3: Implement `src/tray.rs` and wire into `src/wayland/mod.rs`**

- Implement `ksni::Tray` with `id = "org.kprompter.Kprompter"`, `title = "Kprompter"`, bundled simple monochrome SVG/ARGB icon pixmap (no external icon-theme failure), `activate()` toggling overlay visibility, and menu items sending `UiAction` over the `calloop::channel::Sender`.
- In `src/wayland/mod.rs`, handle `TrayHandle::spawn` failure gracefully (log warning and continue so compositors without SNI still work), and call `tray.update(snapshot)` whenever play/pause, click-through, or overlay visibility changes.

- [ ] **Step 4: Run full automated test suite, linter, and release build**

Run:
```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```
Expected: All commands exit 0 with zero warnings and all tests passing.

- [ ] **Step 5: Run Plasma 6 Wayland manual verification & KWin screencast-exclusion spike**

Launch `./target/release/kprompter teleprompter.openspec.md` on KDE Plasma 6 Wayland and verify:
1. Overlay spawns interactive on pinned monitor (`Layer::Overlay`, crisp fractional scale, top/bottom 10% fade mask, reading line, progress/ETA).
2. Spacebar toggles Manual WPM scroll + 3-2-1 countdown; Up/Down adjusts WPM; mouse wheel scrolls smoothly; pointer drag & edge resize work without flicker.
3. Click-through (`C` or tray) passes clicks to windows underneath while the 28×20px corner pill remains hoverable/clickable to expand the HUD.
4. Setup window opens from HUD/Tray (`S`), supports quick-edit, clipboard paste, `.md` file picker, and monitor/shell switching; closing Setup drops its surface and idle overlay RSS stays `< 40 MB` (`ps -o rss= -p $(pgrep kprompter)`).
5. External save to loaded `.md` file reloads live without losing scroll anchor.
6. **KWin Screencast Spike:** Test Plasma 6 Window Rule ("Exclude from capture" matching `org.kprompter.Kprompter`) in OBS PipeWire screen capture against both `LayerShell` and `XdgToplevel` shell modes, documenting the result in the commit/README.

- [ ] **Step 6: Commit**

```bash
git add src/lib.rs src/tray.rs src/wayland/mod.rs
git commit -m "feat: add Plasma 6 StatusNotifierItem tray icon and complete Phase 1"
```
