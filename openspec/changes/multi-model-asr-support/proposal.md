# Proposal

## Why

Kprompter's speech worker already decouples VAD and ASR behind `VadBackend` and `StreamingAsrBackend`, and the pinned `sherpa-onnx` 2.0.4 crate already ships support for multiple online and offline recognizers (Parakeet/NeMo, Moonshine, Whisper, SenseVoice, Paraformer, Zipformer CTC). However, `models.rs`, `engine.rs`, `worker.rs`, and `wayland/mod.rs` hardwire the registry, resolved paths, and worker factory to streaming Zipformer transducer files (`encoder`/`decoder`/`joiner`/`tokens`). Generalizing those three coupling points enables users to download and switch between multiple local offline/streaming `sherpa-onnx` ASR model families without adding new dependencies.

## What Changes

- Introduce an explicit ASR architecture descriptor (`AsrArchitecture`) covering the model layouts supported by `sherpa-onnx` 2.0.4 (starting with existing `OnlineTransducer`, plus `OfflineTransducer` for Parakeet TDT, `OfflineWhisper`, and `OfflineMoonshine`).
- Generalize `InstalledModelPaths` so `ModelManager::resolve_voice_sync_paths` resolves architecture-specific model files instead of assuming `encoder`/`decoder`/`joiner`/`tokens`.
- Add offline/VAD-chunked `StreamingAsrBackend` adapter (`SherpaOnnxOfflineRecognizer`) in `src/speech/engine.rs` that buffers PCM internally and decodes on `on_speech_pause` (and optional bounded windowing during long utterances) so offline models fit the existing worker loop cleanly.
- Extend `MODEL_REGISTRY` with initial alternative model specs (preserving all existing `silero-vad` and `zipformer-*` entries as defaults) and label model family/type in Settings (`Voice Sync & Models`) and CLI model listing.
- Replace the Zipformer-only `spawn_sherpa` wiring with architecture-aware dispatch inside `SpeechWorkerHandle::spawn_sherpa` (keeping the existing method name and `spawn_with_backends` unchanged so callers stay minimal).

## Capabilities

### New Capabilities
- `multi-model-asr`: Download, resolve, configure, and run multiple `sherpa-onnx` ASR model architectures (streaming transducer, offline transducer/Parakeet, Whisper, Moonshine) through the existing `StreamingAsrBackend` and `ModelManager` pipeline.

### Modified Capabilities
<!-- None; no existing speech spec exists under openspec/specs/. -->

## Impact

- **Affected code**:
  - `src/speech/models.rs` (`ModelKind` / `AsrArchitecture`, `ModelSpec`, `InstalledModelPaths`, `MODEL_REGISTRY`, `resolve_voice_sync_paths`)
  - `src/speech/engine.rs` (`SherpaOnnxOfflineRecognizer` implementing `StreamingAsrBackend`, architecture-aware constructor dispatch)
  - `src/speech/worker.rs` (`SpeechWorkerHandle::spawn_sherpa` selecting online vs offline backend)
  - `src/speech/mod.rs` (re-export any new public types)
  - `src/ui/setup.rs` (display model architecture / latency hint alongside existing model cards)
  - `src/main.rs` (display `ModelKind`/architecture in `models list` if applicable)
- **Dependencies**: None — reuses pinned `sherpa-onnx = "2"` (2.0.4).
- **Compatibility**: Existing `SpeechConfig`, `silero-vad`, and `zipformer-*` model IDs remain valid and default.
