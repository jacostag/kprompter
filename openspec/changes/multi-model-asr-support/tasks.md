# Tasks

## 1. Model Registry & Path Resolution

- [x] 1.1 Add `AsrArchitecture` (`OnlineTransducer`, `OfflineTransducer`, `OfflineWhisper`, `OfflineMoonshine`), `ModelKind::OfflineAsr` + `is_asr()`, `architecture: Option<AsrArchitecture>` on `ModelSpec`, and `AsrModelFiles` inside `InstalledModelPaths` in `src/speech/models.rs` (re-export from `src/speech/mod.rs`). Update existing `MODEL_REGISTRY` entries (`silero-vad`, `zipformer-*`) and verify `cargo test --offline -j 4 --lib speech::models` passes.
- [x] 1.2 Update `ModelManager::resolve_voice_sync_paths` in `src/speech/models.rs` to resolve required files per `AsrArchitecture` (no joiner required for Whisper; preprocessor/uncached/cached decoders for Moonshine) and return clear missing-file errors. Add unit tests covering online transducer, offline Whisper, offline Moonshine, and missing-file cases; verify with `cargo test --offline -j 4 --lib speech::models`.

## 2. Offline ASR Backend & Factory Dispatch

- [x] 2.1 Implement `SherpaOnnxOfflineRecognizer` implementing `StreamingAsrBackend` in `src/speech/engine.rs` (buffering 16 kHz mono PCM, decoding on `on_speech_pause` and on a bounded rolling window during continuous speech, clearing state on `reset()`), using `sherpa_onnx::OfflineRecognizer` for `OfflineTransducer`, `OfflineWhisper`, and `OfflineMoonshine`. Add unit tests for buffering, pause flush, bounded-window cap, and `reset()`; verify with `cargo test --offline -j 4 --lib speech::engine`.
- [x] 2.2 Add `create_asr_backend(paths, cfg, hotwords)` in `src/speech/engine.rs` matching on `&paths.asr`, update `SherpaOnnxRecognizer::new` and `SpeechWorkerHandle::spawn_sherpa` in `src/speech/worker.rs` to dispatch through it (keeping `spawn_with_backends` and `wayland/mod.rs` caller signature unchanged). Verify `cargo test --offline -j 4 --lib speech::` passes.

## 3. Model Catalog, Settings UI & CLI

- [x] 3.1 Verify exact upstream `k2-fsa/sherpa-onnx` release tarball URLs and `required_files` for initial offline entries (Parakeet/offline transducer, Whisper, and/or Moonshine) and add them to `MODEL_REGISTRY` in `src/speech/models.rs`. Verify `ModelManager::find_spec` and existing registry tests pass with `cargo test --offline -j 4 --lib speech::models`.
- [x] 3.2 Update `src/ui/setup.rs` (Voice Sync & Models tab) and `src/main.rs` (`models list` / download validation) to recognize `ModelKind::is_asr()` and show each model's architecture label (e.g., Streaming vs Offline). Verify with `cargo test --offline -j 4 --lib ui::` and `cargo build --offline`.

## 4. Integration Check

- [x] 4.1 Run full unit test suite (`cargo test --offline -j 4`), clippy if configured, and confirm `kprompter` builds cleanly with existing default `zipformer-*` configs unchanged.
