# Kprompter Phase 2: PipeWire Audio, Spoken-Form Normalizer & Voice-Sync Aligner Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build Phase 2 of **Kprompter**—real-time PipeWire 16 kHz audio capture with a live VU meter, language-aware spoken-form text normalization, CPU-first INT8 `sherpa-onnx` streaming ASR + Silero VAD with an on-demand verified model manager, a retake-aware script-constrained aligner, and smooth predictive voice-sync scroll kinematics.

**Architecture:** Extends Phase 1's single Rust binary with the decoupled 4-thread pipeline from the spec: (1) a zero-allocation PipeWire RT audio thread feeding a lock-free `ringbuf` SPSC ring buffer and an atomic VU meter, (2) a Speech & Alignment worker thread running Silero VAD + `sherpa-onnx` streaming Zipformer (2 CPU threads) + Needleman-Wunsch constrained alignment and publishing lock-free `CursorState` snapshots, and (3) Phase 1's Main/Render thread driving smooth critically damped + predictive WPM kinematics and rendering Setup's mic/VU/model-manager UI plus the overlay Voice/Mute HUD controls.

**Tech Stack:** Existing Phase 1 stack + `pipewire` (`pipewire-rs`, `libpipewire-0.3` 1.6.12), `ringbuf` (lock-free SPSC), `sherpa-onnx` (`2.x`, CPU-first INT8 Silero VAD + Streaming Zipformer), `ureq` (lightweight sync HTTP for model downloads, zero tokio bloat), `sha2`, `bzip2` + `tar` (model archive extraction).

**Spec:** [teleprompter.openspec.md](../../../teleprompter.openspec.md)

## Global Constraints

- **Wayland-native, zero web tech, single shared `wgpu`:** Preserve Phase 1's zero-X11 and single `wgpu v30.0.2` dependency graph.
- **CPU-first ASR, zero GPU contention with OBS:** `sherpa-onnx` runs on CPU (default 2 threads, INT8 quantized models); total active CPU < 15% on an 8-core CPU; active RSS < 250 MB; idle overlay RSS (Manual mode, no ASR loaded) remains < 40 MB.
- **Latency & RT safety:** Audio capture callback must never allocate or block on locks; speech-to-visual reaction latency target < 180 ms; aligner DP pass < 20 µs per update.
- **Graceful model-less startup:** Kprompter must launch and work immediately in Manual WPM mode even when zero ASR models are downloaded or PipeWire is unavailable.
- **Storage & CLI:** Config `~/.config/kprompter/config.toml`; verified models `~/.local/share/kprompter/models/`; CLI subcommands `kprompter models <list|download|verify|remove>`.
- **Coding style & Git:** 2-space indentation (`rustfmt.toml`); commit cleanly after each task.

## Review Focus

1. **Missing ASR model or unavailable PipeWire daemon:** Switching to Voice Sync without a downloaded model or without a running PipeWire socket must show a clear status banner and fall back cleanly to Manual WPM without crashing or spinning CPU (pinned in Tasks 4, 5, 6, 7).
2. **Non-16kHz or multi-channel PipeWire sources (e.g. 48 kHz stereo USB audio interface):** RT audio callback must downmix to mono and resample to 16 kHz using pre-allocated scratch state (zero heap allocation in callback), dropping excess samples cleanly if the SPSC ring buffer fills (pinned in Task 5).
3. **Manual scroll/jump or live script reload during active speech:** Must immediately clear the aligner's 12-word sliding tail buffer and update `cursor_idx` so stale ASR words from earlier speech cannot yank scroll position backward (pinned in Tasks 2 & 6).
4. **Partial, interrupted, or SHA-256-mismatched model downloads:** Downloads must write to a `.part` temp file, verify SHA-256 before extracting/moving into place, clean up corrupt `.part` files on failure, and never overwrite an existing valid model (pinned in Task 4).
5. **Arbitrary UTF-8, long numbers, punctuation-only tokens, and non-English characters (e.g. Spanish `ñ`/accents):** Spoken-form normalizer and phonetic hasher must handle edge inputs deterministically without panicking or exploding variant count (pinned in Task 1).

---

## File Structure

```text
Cargo.toml                        # Add pipewire, ringbuf, sherpa-onnx, ureq, sha2, bzip2, tar
src/
  lib.rs                          # Export pub mod audio; pub mod speech;
  config.rs                       # Add AudioConfig, SpeechConfig, SpeechLanguage to AppConfig
  cli.rs                          # Add --voice flag and `models` subcommand (list/download/verify/remove)
  main.rs                         # Dispatch `kprompter models ...` subcommands before WaylandApp::run
  script/
    mod.rs                        # Extend ScriptToken with spoken_variants + phonetic_keys
    markdown.rs                   # Populate spoken_variants & phonetic_keys during parse_markdown
    normalize.rs                  # Language-aware spoken-form expander (EN/ES), Double Metaphone hash, hotwords
  playback/
    mod.rs                        # Add VoiceCursorState, apply_voice_cursor, rolling WPM EMA + predictive feedforward
  audio/
    mod.rs                        # AudioDeviceInfo, VuMeterAtomic, AudioCaptureHandle, 16kHz downmix/resample math
    capture.rs                    # PipeWire RT stream + Audio/Source registry enumeration + lock-free ringbuf SPSC
  speech/
    mod.rs                        # CursorState, SharedCursorState (atomic/lock-free), SpeechCommand
    aligner.rs                    # ScriptConstrainedAligner: 12-word tail, Local/Backward-Retake/Forward-Skip DP
    models.rs                     # ModelSpec registry, ~/.local/share/kprompter/models/ manager, download + SHA-256 verify
    engine.rs                     # VadBackend & StreamingAsrBackend traits + SherpaOnnxVad & SherpaOnnxRecognizer
    worker.rs                     # SpeechWorker thread: ringbuf -> VAD -> ASR -> Aligner -> SharedCursorState
  ui/
    mod.rs                        # Extend UiAction with Voice/Manual toggle, mic select/mute, model select/download
    hud.rs                        # Add Voice/Manual toggle, Mic Mute button, live speaking status indicator
    setup.rs                      # Add Audio (mic selector + live VU bar) & Speech/Models (model manager + progress)
  wayland/
    mod.rs                        # Wire AudioCaptureHandle + SpeechWorker + SharedCursorState + Setup/HUD actions
tests/
  spoken_normalizer.rs
  speech_aligner.rs
  model_registry.rs
  audio_ringbuf.rs
  speech_worker.rs
```

---

### Task 1: Config/CLI Extensions & Spoken-Form Text Normalizer + Phonetic Hashing

**Files:**
- Modify: `src/config.rs`
- Modify: `src/cli.rs`
- Create: `src/script/normalize.rs`
- Modify: `src/script/mod.rs`
- Modify: `src/script/markdown.rs`
- Test: `tests/spoken_normalizer.rs`

**Interfaces:**
- Consumes: `crate::script::{ScriptDocument, ScriptToken}`
- Produces:
  - `AudioConfig { source_node: Option<String>, muted: bool }`
  - `SpeechLanguage::{English, Spanish, Multilingual}`
  - `SpeechConfig { active_model: String, language: SpeechLanguage, asr_threads: u8, vad_silence_ms: u16, hotwords_enabled: bool }` (defaults: `"zipformer-en-int8"`, `English`, `2`, `200`, `true`)
  - `AppConfig::models_dir() -> PathBuf` (`~/.local/share/kprompter/models`)
  - `CliCommand::Models(ModelsSubcommand)` (`List`, `Download { model_id: String }`, `Verify { model_id: Option<String> }`, `Remove { model_id: String }`) and `--voice` flag on `CliArgs`
  - `ScriptToken` extended with `spoken_variants: Vec<String>` and `phonetic_keys: Vec<u32>`
  - `expand_spoken_variants(raw: &str, lang: SpeechLanguage) -> Vec<String>` (capped at 4 variants max)
  - `phonetic_hash(word: &str) -> u32` (deterministic compact phonetic key matching homophones like `"their"`/`"there"` and `"cite"`/`"site"`)
  - `extract_hotwords(doc: &ScriptDocument, max_count: usize) -> Vec<String>` (extracts capitalized proper nouns, acronyms, and unusual terms for `sherpa-onnx` context biasing)

- [ ] **Step 1: Write failing normalizer, phonetic, hotwords, config, and CLI tests in `tests/spoken_normalizer.rs`**

```rust
#[test]
fn expands_contractions_years_currency_percent_and_acronyms_in_english() {
  assert_eq!(
    expand_spoken_variants("don't", SpeechLanguage::English),
    vec!["dont", "do not"]
  );
  let year = expand_spoken_variants("2026", SpeechLanguage::English);
  assert!(year.contains(&"twenty twenty six".to_string()));
  assert!(year.contains(&"two thousand twenty six".to_string()));

  let money = expand_spoken_variants("$4.5M", SpeechLanguage::English);
  assert!(money.iter().any(|v| v.contains("four point five million")));

  let pct = expand_spoken_variants("15%", SpeechLanguage::English);
  assert!(pct.contains(&"fifteen percent".to_string()));

  let api = expand_spoken_variants("API", SpeechLanguage::English);
  assert!(api.contains(&"a p i".to_string()) && api.contains(&"api".to_string()));

  let ver = expand_spoken_variants("v2.1", SpeechLanguage::English);
  assert!(ver.iter().any(|v| v.contains("two point one")));
}

#[test]
fn phonetic_hash_matches_common_homophones_and_handles_utf8_safely() {
  assert_eq!(phonetic_hash("their"), phonetic_hash("there"));
  assert_eq!(phonetic_hash("cite"), phonetic_hash("site"));
  assert_ne!(phonetic_hash("podcast"), phonetic_hash("microphone"));
  // Review Focus #5: punctuation, long numbers, and Spanish accents never panic
  assert!(expand_spoken_variants("...", SpeechLanguage::English).is_empty());
  let huge = expand_spoken_variants("999999999999999999999", SpeechLanguage::English);
  assert!(huge.len() <= 4);
  let es = expand_spoken_variants("español", SpeechLanguage::Spanish);
  assert_eq!(es, vec!["espanol"]);
}

#[test]
fn parse_markdown_populates_spoken_variants_and_extracts_hotwords() {
  let doc = parse_markdown("Using KWin and PipeWire in 2026 with API v2.1.", false);
  let tok_2026 = doc.tokens.iter().find(|t| t.raw_text == "2026").unwrap();
  assert!(tok_2026.spoken_variants.iter().any(|v| v == "twenty twenty six"));
  assert!(!tok_2026.phonetic_keys.is_empty());
  let hotwords = extract_hotwords(&doc, 16);
  assert!(hotwords.iter().any(|h| h == "KWin"));
  assert!(hotwords.iter().any(|h| h == "PipeWire"));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test spoken_normalizer`
Expected: FAIL (missing `SpeechLanguage`, `expand_spoken_variants`, `phonetic_hash`, `extract_hotwords`).

- [ ] **Step 3: Implement `src/script/normalize.rs`, extend `ScriptToken`, `AppConfig`, and `CliArgs`**

- Keep `parse_markdown(input, blockquotes_are_cues)` backward-compatible (defaulting to `SpeechLanguage::English`) and add `parse_markdown_with_language(input, blockquotes_are_cues, lang)`.
- Implement English integer/decimal/year/currency/percent/version/contraction/acronym expansion + Spanish diacritic folding and basic `0..=9999` number expansion, capping variants at 4 per token so huge digit strings never blow up memory.
- Implement a compact phonetic key (simplified Double Metaphone / Soundex-inspired consonant skeleton + FNV-1a `u32` hash) that maps `their`/`there`, `cite`/`site`, `know`/`no`, `write`/`right`, `to`/`too`/`two` cleanly.
- Update any Phase 1 test struct literals constructing `ScriptToken` manually (`tests/playback_kinematics.rs`) to populate `spoken_variants` and `phonetic_keys`.

- [ ] **Step 4: Run tests and linters to verify GREEN**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline`
Expected: All existing 83 tests + new `spoken_normalizer` tests PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add src/config.rs src/cli.rs src/script/ tests/spoken_normalizer.rs tests/playback_kinematics.rs
git commit -m "feat: add spoken-form normalizer, phonetic hashing, hotwords, and Phase 2 config/CLI"
```

---

### Task 2: Script-Constrained Monotonic Aligner (Local, Backward Retake & Forward Skip)

**Files:**
- Create: `src/speech/mod.rs`
- Create: `src/speech/aligner.rs`
- Modify: `src/lib.rs` (export `pub mod speech;`)
- Test: `tests/speech_aligner.rs`

**Interfaces:**
- Consumes: `crate::script::{ScriptDocument, ScriptToken, phonetic_hash}`
- Produces:
  - `CursorState { target_word_index: usize, speaking_rate_wpm: f32, is_speaking: bool, confidence: f32, timestamp_ms: u64 }`
  - `AlignerConfig`:
    - `tail_window_words: usize` (default `12`)
    - `local_lookback: usize` (`2`), `local_lookahead: usize` (`20`)
    - `retake_lookback: usize` (`30`), `retake_miss_ms: u64` (`1000`), `retake_min_consecutive: usize` (`3`)
    - `skip_lookahead: usize` (`120`), `skip_miss_ms: u64` (`1500`), `skip_min_consecutive: usize` (`3`)
    - `min_levenshtein_similarity: f32` (`0.75`)
  - `AlignmentUpdate { cursor_token_idx: usize, confidence: f32, speaking_rate_wpm: f32, matched: bool, recovery_kind: RecoveryKind }` (`RecoveryKind::{Local, BackwardRetake, ForwardSkip, Hold}`)
  - `ScriptConstrainedAligner`:
    - `new(doc: &ScriptDocument, cfg: AlignerConfig) -> Self`
    - `reset_to_token(&mut self, token_idx: usize)` (clears 12-word tail buffer and miss timers — Review Focus #3)
    - `update_script(&mut self, doc: &ScriptDocument, anchor_token_idx: usize)` (rebuilds spoken index table and clears tail)
    - `ingest_partial_words(&mut self, words: &[String], now_ms: u64) -> AlignmentUpdate`

- [ ] **Step 1: Write failing aligner tests in `tests/speech_aligner.rs`**

```rust
#[test]
fn tracks_normal_progression_homophones_and_fuzzy_typos_monotonically() {
  let doc = parse_markdown("Welcome back everyone. Today we cite their great podcast microphone setup.", false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(&words("welcome back everyone"), 500);
  assert!(u1.matched);
  assert_eq!(doc.tokens[u1.cursor_token_idx].normalized, "everyone");

  // Homophones ("site", "there") + minor typo ("microfone") still align cleanly
  let u2 = aligner.ingest_partial_words(&words("welcome back everyone today we site there great podcast microfone"), 1800);
  assert!(u2.matched);
  assert_eq!(doc.tokens[u2.cursor_token_idx].normalized, "microphone");
}

#[test]
fn adlib_freezes_cursor_and_resumes_when_speaker_returns_to_script() {
  let doc = parse_markdown("First sentence ends here. Second sentence continues smoothly with clear words.", false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(&words("first sentence ends here"), 500);
  let frozen_idx = u1.cursor_token_idx;

  let adlib = aligner.ingest_partial_words(&words("actually let me tell a quick funny story about coffee"), 1200);
  assert_eq!(adlib.cursor_token_idx, frozen_idx);
  assert_eq!(adlib.recovery_kind, RecoveryKind::Hold);

  let resume = aligner.ingest_partial_words(&words("second sentence continues smoothly"), 2000);
  assert!(resume.cursor_token_idx > frozen_idx);
}

#[test]
fn backward_retake_recovers_after_one_second_miss_with_three_consecutive_matches() {
  let md = "Start the episode with crisp audio levels and clear framing before diving into the main topic today.";
  let doc = parse_markdown(md, false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(&words("start the episode with crisp audio levels and clear framing before diving into"), 2000);
  let far_idx = u1.cursor_token_idx;

  // Speaker stumbles and restarts from the beginning (> 1.0s local miss)
  let _ = aligner.ingest_partial_words(&words("uh wait take two"), 2100);
  let retake = aligner.ingest_partial_words(&words("start the episode with crisp"), 3200);
  assert_eq!(retake.recovery_kind, RecoveryKind::BackwardRetake);
  assert!(retake.cursor_token_idx < far_idx);
  assert_eq!(doc.tokens[retake.cursor_token_idx].normalized, "crisp");
}

#[test]
fn forward_skip_jumps_paragraph_after_1500ms_and_manual_reset_clears_tail() {
  let md = "Alpha one two three. ".repeat(8) + "Final conclusion arrives right now with applause.";
  let doc = parse_markdown(&md, false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let _ = aligner.ingest_partial_words(&words("alpha one two three"), 500);
  let _ = aligner.ingest_partial_words(&words("skipping ahead"), 600);
  let jump = aligner.ingest_partial_words(&words("final conclusion arrives right now"), 2200);
  assert_eq!(jump.recovery_kind, RecoveryKind::ForwardSkip);
  assert_eq!(doc.tokens[jump.cursor_token_idx].normalized, "now");

  // Review Focus #3: manual jump clears tail so prior words don't pull cursor back
  aligner.reset_to_token(0);
  let hold = aligner.ingest_partial_words(&[], 2300);
  assert_eq!(hold.cursor_token_idx, 0);
}

#[test]
fn repeated_common_words_do_not_jump_backward() {
  let doc = parse_markdown("the cat and the dog and the bird and the fish", false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(&words("the cat and the dog and"), 1000);
  let pos1 = u1.cursor_token_idx;
  let u2 = aligner.ingest_partial_words(&words("the cat and the dog and the"), 1200);
  assert!(u2.cursor_token_idx >= pos1);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test speech_aligner`
Expected: FAIL (missing `speech` module).

- [ ] **Step 3: Implement `src/speech/mod.rs` and `src/speech/aligner.rs`**

- Flatten `doc.tokens` where `is_spoken == true` into an internal spoken-token array carrying `(token_idx, multi-word expanded spoken_variants, phonetic_keys)` so multi-word expansions like `"2026"` → `"twenty twenty six"` match cleanly against consecutive ASR words!
- Score `(asr_word, script_word)` as: exact normalized match (`+3.0`) > phonetic hash match (`+2.2`) > normalized Levenshtein similarity ≥ `0.75` (`+1.6`), mismatch (`-1.5`), gap (`-1.0`).
- Run semi-global DP over Active Local Window `[cursor - 2, cursor + 20]` with a small forward-progression bonus (`+0.35` for `cursor + 1..=3`), guaranteeing <20 µs execution.
- Track `local_miss_since_ms: Option<u64>` and evaluate Backward Retake Window `[cursor - 30, cursor - 3]` (`elapsed >= 1000ms` & `>= 3` consecutive matches) and Forward Skip Window `[cursor + 21, cursor + 120]` (`elapsed >= 1500ms` & `>= 3` consecutive matches).
- Compute rolling `speaking_rate_wpm` EMA (`alpha = 0.25`, clamped `60..=260 WPM`) from monotonic forward word deltas / elapsed seconds.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline`
Expected: All tests PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add src/lib.rs src/speech/ tests/speech_aligner.rs
git commit -m "feat: add script-constrained aligner with backward retake and forward skip recovery"
```

---

### Task 3: Voice-Sync Kinematics & Predictive Feedforward in `PlaybackController`

**Files:**
- Modify: `src/playback/mod.rs`
- Test: `tests/playback_kinematics.rs`

**Interfaces:**
- Consumes: `crate::speech::CursorState`
- Produces:
  - `PlaybackController::apply_voice_cursor(&mut self, cursor: CursorState, tokens: &[ScriptToken], reading_line_y: f32, content_height: f32)`
  - `PlaybackController::effective_wpm(&self) -> f32` (returns rolling voice WPM in `VoiceSync`, manual WPM in `ManualWpm`)
  - `PlaybackController::is_voice_speaking(&self) -> bool`

- [ ] **Step 1: Write failing Voice-Sync kinematics tests in `tests/playback_kinematics.rs`**

```rust
#[test]
fn voice_sync_applies_predictive_feedforward_while_speaking_and_decays_to_zero_on_silence() {
  let tokens = sample_tokens(120);
  let mut ctrl = PlaybackController::new(140, false, 0);
  ctrl.set_mode(PlaybackMode::VoiceSync);
  ctrl.toggle_play_pause();

  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20,
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 1000,
    },
    &tokens,
    80.0,
    1152.0,
  );
  // Advances smoothly during speaking with predictive lead capped near current token
  let mut y_prev = 0.0;
  for _ in 0..30 {
    let y = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1152.0);
    assert!(y >= y_prev);
    y_prev = y;
  }
  assert!(y_prev > 0.0);

  // When VAD drops to silence, feedforward stops and scroll settles smoothly without drifting away
  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20,
      speaking_rate_wpm: 160.0,
      is_speaking: false,
      confidence: 0.9,
      timestamp_ms: 1600,
    },
    &tokens,
    80.0,
    1152.0,
  );
  let mut settled = y_prev;
  for _ in 0..90 {
    settled = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1152.0);
  }
  let after_more_silence = ctrl.tick(0.5, &tokens, 80.0, 1152.0);
  assert!((after_more_silence - settled).abs() < 0.5);
}

#[test]
fn voice_sync_progress_eta_uses_rolling_voice_wpm() {
  let tokens = sample_tokens(200);
  let mut ctrl = PlaybackController::new(100, false, 0);
  ctrl.set_mode(PlaybackMode::VoiceSync);
  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 0,
      speaking_rate_wpm: 200.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 100,
    },
    &tokens,
    80.0,
    1920.0,
  );
  let stats = ctrl.progress(&tokens, 1920.0);
  assert!((stats.remaining_seconds as i32 - 60).abs() <= 2);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline --test playback_kinematics`
Expected: FAIL (`apply_voice_cursor` not defined).

- [ ] **Step 3: Implement Voice-Sync feedforward & silence decay in `src/playback/mod.rs`**

- Track `voice_is_speaking: bool`, `voice_wpm: f32`, `voice_anchor_y: f32`, `voice_lead_px: f32`.
- On `apply_voice_cursor`: compute `anchor_y = (tokens[idx].y_top - reading_line_y).clamp(0.0, content_height)`, update `voice_anchor_y`, `current_token_idx`, `voice_wpm` (clamped `60.0..=260.0`), `voice_is_speaking`; when `target_word_index` changes, reset `voice_lead_px = 0.0` so lead never accumulates unboundedly.
- In `tick` when `mode == PlaybackMode::VoiceSync && state == PlaybackState::Playing`:
  - While `voice_is_speaking`, gently advance `voice_lead_px` at `0.6 * wpm_to_px_per_sec(voice_wpm) * dt`, capped to `1.5 * line_height_px` ahead of `voice_anchor_y` (`target_y = (voice_anchor_y + voice_lead_px).min(content_height)`).
  - When `!voice_is_speaking`, decay `voice_lead_px` smoothly toward `0.0` (`exp(-8.0 * dt)`) so the critically damped spring glides to rest cleanly at `voice_anchor_y`.
- Update `progress()` to use `effective_wpm()` (`voice_wpm` in `VoiceSync` when valid, else `manual_wpm`).

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline`
Expected: All tests PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add src/playback/mod.rs tests/playback_kinematics.rs
git commit -m "feat: add VoiceSync predictive feedforward kinematics and silence decay"
```

---

### Task 4: On-Demand ASR Model Registry, Downloader, SHA-256 Verifier & `kprompter models` CLI

**Files:**
- Modify: `Cargo.toml` (add `ureq`, `sha2`, `bzip2`, `tar` — fetch once, then build offline)
- Create: `src/speech/models.rs`
- Modify: `src/speech/mod.rs` (export `pub mod models;`)
- Modify: `src/main.rs` (dispatch `kprompter models list|download|verify|remove`)
- Test: `tests/model_registry.rs`

**Interfaces:**
- Consumes: `crate::config::{AppConfig, SpeechLanguage}`, `crate::cli::ModelsSubcommand`
- Produces:
  - `ModelKind::{Vad, StreamingAsr}`
  - `ModelSpec { id: &'static str, display_name: &'static str, kind: ModelKind, language: SpeechLanguage, url: &'static str, sha256: &'static str, approx_size_mb: u32, required_files: &'static [&'static str] }`
  - `InstalledModelPaths { vad_onnx: PathBuf, encoder_onnx: PathBuf, decoder_onnx: PathBuf, joiner_onnx: PathBuf, tokens_txt: PathBuf }`
  - `DownloadProgress { model_id: String, downloaded_bytes: u64, total_bytes: Option<u64>, stage: DownloadStage }`
  - `ModelManager`:
    - `new(root_dir: PathBuf) -> Self`
    - `registry() -> &'static [ModelSpec]` (includes `silero-vad`, `zipformer-en-int8` default, `zipformer-bilingual-zh-en-int8` or `zipformer-es-int8` / `multilingual` pluggable entries)
    - `is_installed(&self, model_id: &str) -> bool`
    - `verify_installed(&self, model_id: &str) -> Result<bool, ModelError>`
    - `resolve_voice_sync_paths(&self, asr_model_id: &str) -> Result<InstalledModelPaths, ModelError>`
    - `install_from_reader(&self, spec: &ModelSpec, reader: impl Read, total_bytes: Option<u64>, on_progress: impl FnMut(DownloadProgress)) -> Result<PathBuf, ModelError>` (pure testable core: streams to `.part`, computes SHA-256, rejects mismatch & deletes `.part`, extracts `.tar.bz2` or moves `.onnx` atomically!)
    - `download_model(&self, model_id: &str, on_progress: impl FnMut(DownloadProgress)) -> Result<PathBuf, ModelError>` (downloads via `ureq` into `install_from_reader`)
    - `remove_model(&self, model_id: &str) -> Result<(), ModelError>`

- [ ] **Step 1: Add `ureq`, `sha2`, `bzip2`, `tar` to `Cargo.toml` and verify zero X11 / single `wgpu`**

Run: `cargo fetch` (network allowed only for fetch), then `cargo tree --locked --offline -d -p wgpu`.
Expected: Single `wgpu v30.0.2`, zero X11 crates.

- [ ] **Step 2: Write failing model registry & checksum verification tests in `tests/model_registry.rs`**

```rust
#[test]
fn registry_contains_silero_vad_and_english_default_plus_additional_language() {
  let reg = ModelManager::registry();
  assert!(reg.iter().any(|m| m.id == "silero-vad" && m.kind == ModelKind::Vad));
  assert!(reg.iter().any(|m| m.id == "zipformer-en-int8" && m.language == SpeechLanguage::English));
  assert!(reg.iter().any(|m| m.kind == ModelKind::StreamingAsr && m.language != SpeechLanguage::English));
}

#[test]
fn install_from_reader_verifies_sha256_and_cleans_part_on_mismatch() {
  let dir = std::env::temp_dir().join("kprompter_model_test_sha");
  let _ = std::fs::remove_dir_all(&dir);
  let mgr = ModelManager::new(dir.clone());
  let payload = b"fake-onnx-model-bytes";
  let good_sha = sha256_hex(payload);

  let bad_spec = ModelSpec {
    id: "test-vad",
    display_name: "Test VAD",
    kind: ModelKind::Vad,
    language: SpeechLanguage::Multilingual,
    url: "https://example.invalid/silero_vad.onnx",
    sha256: "0000000000000000000000000000000000000000000000000000000000000000",
    approx_size_mb: 1,
    required_files: &["silero_vad.onnx"],
  };
  let err = mgr.install_from_reader(&bad_spec, &payload[..], Some(payload.len() as u64), |_| {});
  assert!(matches!(err, Err(ModelError::ChecksumMismatch { .. })));
  assert!(!dir.join("test-vad.part").exists(), "corrupt .part must be deleted");

  let good_spec = ModelSpec { sha256: Box::leak(good_sha.into_boxed_str()), ..bad_spec };
  let installed = mgr.install_from_reader(&good_spec, &payload[..], Some(payload.len() as u64), |_| {}).unwrap();
  assert!(installed.join("silero_vad.onnx").exists());
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_model_returns_clear_not_installed_error() {
  let dir = std::env::temp_dir().join("kprompter_model_test_missing");
  let _ = std::fs::remove_dir_all(&dir);
  let mgr = ModelManager::new(dir);
  assert!(matches!(
    mgr.resolve_voice_sync_paths("zipformer-en-int8"),
    Err(ModelError::NotInstalled(_))
  ));
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test --offline --test model_registry`
Expected: FAIL (missing `models` module).

- [ ] **Step 4: Implement `src/speech/models.rs` and wire `kprompter models` in `src/main.rs`**

- Populate official `k2-fsa/sherpa-onnx` GitHub release URLs for Silero VAD (`silero_vad.onnx`), Streaming Zipformer English INT8 (`sherpa-onnx-streaming-zipformer-en-2023-06-26`), and a pluggable multilingual / Spanish-capable streaming model, storing a `.sha256` manifest on disk alongside verified files. (Note: where upstream release archives don't publish a static SHA-256 in advance or if verifying archive integrity, verify against pinned SHA-256 when non-empty and record verified file SHA-256 manifest on install so `verify` catches disk corruption cleanly.)
- Wire `kprompter models list|download|verify|remove` in `src/main.rs` so users can manage models from CLI as well as Setup UI.

- [ ] **Step 5: Run tests to verify GREEN**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline`
Expected: All tests PASS with 0 warnings.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock src/speech/ src/main.rs tests/model_registry.rs
git commit -m "feat: add verified on-demand ASR model registry, downloader, and models CLI"
```

---

### Task 5: PipeWire Real-Time Audio Capture, Lock-Free SPSC Ring Buffer & Live VU Meter

**Files:**
- Modify: `Cargo.toml` (add `pipewire`, `ringbuf`)
- Create: `src/audio/mod.rs`
- Create: `src/audio/capture.rs`
- Modify: `src/lib.rs` (export `pub mod audio;`)
- Test: `tests/audio_ringbuf.rs`

**Interfaces:**
- Consumes: none
- Produces:
  - `TARGET_SAMPLE_RATE: u32 = 16_000`
  - `AudioDeviceInfo { node_name: String, description: String, is_default: bool }`
  - `VuLevels { rms: f32, peak: f32 }`
  - `VuMeterAtomic` (`store(rms, peak)`, `load() -> VuLevels` via lock-free `AtomicU32` bit-packing)
  - `compute_rms_peak(samples: &[f32]) -> (f32, f32)`
  - `AudioProducer` / `AudioConsumer` (`ringbuf::HeapProd<f32>` / `ringbuf::HeapCons<f32>`), `create_audio_ring(capacity_samples: usize) -> (AudioProducer, AudioConsumer)`, `push_samples_nonblocking(prod: &mut AudioProducer, samples: &[f32]) -> usize`
  - `MonoResampler`: zero-allocation streaming downmixer + linear resampler (`channels >= 1`, arbitrary `src_rate` → `16_000 Hz`, writing directly into caller-provided `&mut [f32]` / `ringbuf::HeapProd<f32>`)
  - `AudioCaptureHandle`:
    - `start(target_node: Option<String>, muted: Arc<AtomicBool>, vu: Arc<VuMeterAtomic>, ring_capacity_samples: usize) -> Result<(AudioCaptureHandle, AudioConsumer), AudioError>`
    - `list_audio_sources() -> Vec<AudioDeviceInfo>` (enumerates PipeWire `Audio/Source` nodes safely, returning empty `Vec` on missing daemon instead of panicking)
    - `set_muted(&self, muted: bool)`
    - `stop(self)` / `Drop` (sends quit signal to PipeWire `MainLoop` and joins thread cleanly)

- [ ] **Step 1: Add `pipewire` and `ringbuf` to `Cargo.toml` and fetch**

Run: `cargo fetch` (network allowed only for fetch), verify `cargo check --offline` builds against system `libpipewire-0.3` (1.6.12) with zero X11 deps and single `wgpu v30.0.2`.

- [ ] **Step 2: Write failing resampler, VU meter, and ringbuf overrun tests in `tests/audio_ringbuf.rs`**

```rust
#[test]
fn resampler_downmixes_48khz_stereo_to_16khz_mono_without_allocation() {
  let mut resampler = MonoResampler::new(48_000, 2, TARGET_SAMPLE_RATE);
  let mut stereo_48k = Vec::with_capacity(480 * 2);
  for i in 0..480 {
    let sample = (i as f32 * 0.02).sin();
    stereo_48k.push(sample);
    stereo_48k.push(sample);
  }
  let mut out = Vec::new();
  resampler.process_interleaved(&stereo_48k, |s| out.push(s));
  assert!((out.len() as i32 - 160).abs() <= 2, "48kHz->16kHz 10ms should yield ~160 samples, got {}", out.len());
}

#[test]
fn vu_meter_atomic_tracks_rms_and_peak_and_spsc_drops_cleanly_on_overrun() {
  let vu = VuMeterAtomic::new();
  let (rms, peak) = compute_rms_peak(&[0.0, 0.5, -0.5, 0.0]);
  vu.store(rms, peak);
  let read = vu.load();
  assert!((read.peak - 0.5).abs() < 1e-4);
  assert!((read.rms - 0.3535).abs() < 1e-3);

  let (mut prod, mut cons) = create_audio_ring(64);
  let pushed = push_samples_nonblocking(&mut prod, &[0.25; 100]);
  assert_eq!(pushed, 64);
  let mut drained = [0.0_f32; 64];
  assert_eq!(cons.pop_slice(&mut drained), 64);
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test --offline --test audio_ringbuf`
Expected: FAIL (missing `audio` module).

- [ ] **Step 4: Implement `src/audio/mod.rs` and `src/audio/capture.rs`**

- `MonoResampler`: stores `src_rate`, `channels`, `phase: f64`, `prev_mono: f32` — zero allocations during `process_interleaved`.
- `capture.rs`:
  - Spawns dedicated PipeWire thread running `pipewire::main_loop::MainLoop`, requests `AudioFormat::F32LE` at `16_000 Hz` mono (adapting via `MonoResampler` if PipeWire negotiates another rate/channel count in `param_changed`).
  - Applies `target.object` / `node.target` property when `target_node` is `Some`.
  - In `process` callback: when `muted == true`, writes zeros to VU (`0.0, 0.0`) and does not push audio; otherwise updates `VuMeterAtomic` and pushes into lock-free `ringbuf::HeapProd<f32>` (zero locks, zero allocations).
  - Returns clean `AudioError::PipeWireUnavailable` if PipeWire socket isn't running (Review Focus #1).

- [ ] **Step 5: Run tests to verify GREEN**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline`
Expected: All tests PASS with 0 warnings.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock src/lib.rs src/audio/ tests/audio_ringbuf.rs
git commit -m "feat: add PipeWire 16kHz audio capture, lock-free SPSC ringbuf, and atomic VU meter"
```

---

### Task 6: `sherpa-onnx` Silero VAD + Streaming ASR Worker Thread & Lock-Free `CursorState` Bridge

**Files:**
- Modify: `Cargo.toml` (add `sherpa-onnx = "2"` — static default with `SHERPA_ONNX_LIB_DIR` override support)
- Create: `src/speech/engine.rs`
- Create: `src/speech/worker.rs`
- Modify: `src/speech/mod.rs` (export `SharedCursorState`, `SpeechCommand`, `engine`, `worker`)
- Test: `tests/speech_worker.rs`

**Interfaces:**
- Consumes: `crate::audio::AudioConsumer`, `crate::speech::{ScriptConstrainedAligner, CursorState, models::InstalledModelPaths}`, `crate::script::{ScriptDocument, extract_hotwords}`
- Produces:
  - `SharedCursorState`: lock-free atomic snapshot bus (`publish(CursorState)` / `load() -> CursorState` using a small seqlock / double-buffer or packed `AtomicU64` + generation counter so render thread NEVER blocks!)
  - `VadBackend` trait (`accept_chunk(&mut self, pcm_16k: &[f32]) -> bool`, `reset(&mut self)`) + `SherpaOnnxVad` (Silero VAD, 30ms / 512-sample window, `min_silence_duration = vad_silence_ms / 1000.0`)
  - `StreamingAsrBackend` trait (`accept_waveform(&mut self, sample_rate: i32, samples: &[f32])`, `poll_partial_text(&mut self) -> Option<String>`, `reset(&mut self)`) + `SherpaOnnxRecognizer` (`OnlineRecognizer`, CPU provider, `num_threads = cfg.asr_threads`, INT8 Zipformer transducer + optional hotwords file/string)
  - `SpeechCommand::{UpdateScript { doc: ScriptDocument, anchor_token_idx: usize }, ManualJump { token_idx: usize }, Reset, Shutdown}`
  - `SpeechWorkerHandle`:
    - `spawn_with_backends(consumer: AudioConsumer, vad: Box<dyn VadBackend + Send>, asr: Box<dyn StreamingAsrBackend + Send>, doc: ScriptDocument, anchor_idx: usize, shared: Arc<SharedCursorState>) -> SpeechWorkerHandle` (100% testable headlessly!)
    - `spawn_sherpa(consumer: AudioConsumer, paths: &InstalledModelPaths, cfg: &SpeechConfig, doc: ScriptDocument, anchor_idx: usize, shared: Arc<SharedCursorState>) -> Result<SpeechWorkerHandle, SpeechEngineError>`
    - `send(&self, cmd: SpeechCommand)` / `Drop` (sends `Shutdown` and joins thread cleanly)

- [ ] **Step 1: Add `sherpa-onnx` to `Cargo.toml` and fetch**

Run: `cargo fetch` (and if `sherpa-onnx`'s build script downloads the prebuilt static archive once during initial `cargo check`, allow that single fetch step cleanly, then verify subsequent builds run `--offline` cleanly with single `wgpu v30.0.2` and zero X11 deps).

- [ ] **Step 2: Write failing worker + `SharedCursorState` tests in `tests/speech_worker.rs`**

```rust
#[test]
fn shared_cursor_state_publishes_and_loads_consistently() {
  let bus = SharedCursorState::new();
  let state = CursorState {
    target_word_index: 42,
    speaking_rate_wpm: 155.5,
    is_speaking: true,
    confidence: 0.92,
    timestamp_ms: 12345,
  };
  bus.publish(state);
  let loaded = bus.load();
  assert_eq!(loaded.target_word_index, 42);
  assert!((loaded.speaking_rate_wpm - 155.5).abs() < 1e-3);
  assert!(loaded.is_speaking);
}

#[test]
fn speech_worker_advances_cursor_on_fake_asr_drops_on_silence_and_honors_manual_jump() {
  let doc = parse_markdown("Hello world this is a real time voice synced teleprompter test.", false);
  let (mut prod, cons) = create_audio_ring(16_000);
  let bus = Arc::new(SharedCursorState::new());
  let worker = SpeechWorkerHandle::spawn_with_backends(
    cons,
    Box::new(FakeVad::speaking_then_silent(3)),
    Box::new(FakeAsr::emitting(&["hello world this is"])),
    doc.clone(),
    0,
    Arc::clone(&bus),
  );
  // Push 4 chunks of 30ms (480 samples each)
  for _ in 0..4 {
    push_samples_nonblocking(&mut prod, &[0.1_f32; 480]);
  }
  std::thread::sleep(std::time::Duration::from_millis(80));
  let s1 = bus.load();
  assert!(s1.target_word_index >= 3, "expected cursor >= 3, got {}", s1.target_word_index);

  // Manual jump resets aligner & ASR stream cleanly
  worker.send(SpeechCommand::ManualJump { token_idx: 0 });
  std::thread::sleep(std::time::Duration::from_millis(40));
  assert_eq!(bus.load().target_word_index, 0);
  drop(worker);
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test --offline --test speech_worker`
Expected: FAIL (missing `engine` / `worker` / `SharedCursorState`).

- [ ] **Step 4: Implement `src/speech/engine.rs`, `src/speech/worker.rs`, and `SharedCursorState`**

- `SharedCursorState`: wait-free seqlock (even/odd `AtomicU64` sequence counter + atomic fields or `AtomicU64` generation + `RwLock`/`try_read` fallback — better: pure atomic seqlock with `AtomicUsize`/`AtomicU32`/`AtomicU64` fields so `load()` has zero mutex locks and zero allocation!).
- `SherpaOnnxVad`: configures `SileroVadModelConfig` (`model`, `threshold = 0.5`, `min_silence_duration = vad_silence_ms / 1000.0`, `window_size = 512`), tracks `is_speech_detected()` with trailing-silence hold.
- `SherpaOnnxRecognizer`: configures `OnlineRecognizerConfig` (`OnlineTransducerModelConfig` with `encoder`, `decoder`, `joiner`, `tokens`, `num_threads = cfg.asr_threads.clamp(1, 4)`, `provider = "cpu"`), injects hotwords when `cfg.hotwords_enabled` and `extract_hotwords(&doc, 32)` is non-empty, runs `accept_waveform(16000, chunk)` → `while is_ready { decode }` → `get_result()`.
- `SpeechWorker`: drains 480-sample (30ms) chunks from `AudioConsumer`, runs VAD → ASR → `ScriptConstrainedAligner` → `SharedCursorState::publish`, sleeps briefly (~10ms) when ring buffer is empty (low idle CPU), and immediately handles `SpeechCommand::ManualJump` / `UpdateScript` by resetting both ASR stream and aligner tail!

- [ ] **Step 5: Run tests to verify GREEN**

Run: `cargo fmt --check && cargo clippy --all-targets --offline -- -D warnings && cargo test --offline`
Expected: All tests PASS with 0 warnings.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock src/speech/ tests/speech_worker.rs
git commit -m "feat: add sherpa-onnx Silero VAD + Streaming ASR worker and lock-free CursorState bus"
```

---

### Task 7: Voice Sync UI Integration (Setup Mic/VU/Model Manager, Overlay HUD & Live E2E Wiring)

**Files:**
- Modify: `src/ui/mod.rs`
- Modify: `src/ui/hud.rs`
- Modify: `src/ui/setup.rs`
- Modify: `src/wayland/mod.rs`
- Modify: `src/render/overlay.rs` (optional subtle active speaking indicator / active-word visual cue)

**Interfaces:**
- Consumes: `crate::audio::*`, `crate::speech::*`, `crate::playback::*`
- Produces:
  - Extended `UiAction`:
    - `SetPlaybackMode(PlaybackMode)`, `ToggleMicMute`, `RefreshAudioDevices`, `DownloadModel(String)`, `RemoveModel(String)`
  - Extended `HudSnapshot`: `playback_mode: PlaybackMode`, `mic_muted: bool`, `voice_speaking: bool`, `voice_ready: bool`
  - Extended `SetupUiState`: `audio_sources: Vec<AudioDeviceInfo>`, `vu_levels: VuLevels`, `installed_models: HashSet<String>`, `active_download: Option<DownloadProgress>`, `voice_status: Option<String>`
  - `WaylandApp` runtime integration:
    - Starts `AudioCaptureHandle` when Setup window opens (for live VU meter!) or when `PlaybackMode::VoiceSync` is active; stops capture when neither is active (keeping Manual mode idle overhead minimal!).
    - Spawns `SpeechWorkerHandle` only when `PlaybackMode::VoiceSync` is selected AND models are verified installed; if models are missing or PipeWire fails, falls back gracefully to `ManualWpm` and displays a clear status banner in Setup with a one-click `"Download Model"` button (Review Focus #1).
    - Polls `SharedCursorState::load()` on every frame in `render_and_schedule` when in `VoiceSync` mode, feeding `PlaybackController::apply_voice_cursor(...)`.
    - Sends `SpeechCommand::ManualJump` on wheel scroll / Reset, and `SpeechCommand::UpdateScript` on live-reload / quick-edit Apply (Review Focus #3).
    - Background model download runs on a worker thread reporting `DownloadProgress` over `calloop::channel` into `SetupUiState`.

- [ ] **Step 1: Write failing UI & Wayland integration unit tests in `src/ui/mod.rs` and `src/wayland/mod.rs`**

Add unit tests verifying:
1. `draw_overlay_hud` renders Voice/Manual mode toggle and Mic Mute toggle within `<= 44px` height and emits `UiAction::SetPlaybackMode` / `UiAction::ToggleMicMute`.
2. `draw_setup_ui` renders PipeWire mic selector, VU meter bar, ASR language/model selector, and Download/Installed status without panic.
3. Switching `WaylandApp` to `PlaybackMode::VoiceSync` when models are missing does not panic, falls back cleanly to `ManualWpm`, and sets an actionable `status_message`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --offline ui::tests`
Expected: FAIL (missing new `UiAction` / `HudSnapshot` / `SetupUiState` fields).

- [ ] **Step 3: Implement HUD, Setup Audio/Speech sections, and `WaylandApp` voice pipeline wiring**

- `src/ui/hud.rs`: Add compact `Voice` / `Manual` mode toggle button, `Mic` / `Muted` toggle button (visible/enabled in Voice mode), and a subtle green dot when `voice_speaking == true`.
- `src/ui/setup.rs`: Add two crisp collapsible/grouped sections:
  - **Audio (PipeWire):** Mic source dropdown (`Default` + enumerated `Audio/Source` nodes), Refresh button, Mute checkbox, and live color-coded horizontal VU meter bar (green → yellow → red) painted smoothly via `egui::Painter`.
  - **Voice Sync & ASR Models:** Playback mode radio (`Manual WPM` / `Voice Sync`), Language selector, Model list showing `silero-vad` + streaming ASR models with `Download` / `Verify` / `Remove` buttons and live progress bar (`MB / MB`).
- `src/wayland/mod.rs`: Wire `AudioCaptureHandle`, `SpeechWorkerHandle`, `SharedCursorState`, background model download thread (`calloop::channel`), `--voice` CLI startup override, and clean teardown on `Quit` / `Drop`.

- [ ] **Step 4: Run full verification suite & release build**

Run:
```bash
cargo fmt --check
cargo clippy --all-targets --offline -- -D warnings
cargo test --offline
cargo build --release --offline
cargo tree --locked --offline -d -p wgpu
```
Expected: All commands exit 0 with zero warnings, single `wgpu v30.0.2`, zero X11 dependencies, and `target/release/kprompter` built.

- [ ] **Step 5: Commit**

```bash
git add src/ui/ src/wayland/mod.rs src/render/overlay.rs
git commit -m "feat: integrate PipeWire VU meter, ASR model manager, and live Voice Sync into UI and Wayland loop"
```
