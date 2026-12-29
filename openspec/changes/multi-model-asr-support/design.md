# Design

## Context

See `proposal.md` for motivation. Current state in `src/speech/`:
- `engine.rs` already defines `VadBackend` and `StreamingAsrBackend`. Only `SherpaOnnxVad` and `SherpaOnnxRecognizer` (wrapping `sherpa_onnx::OnlineRecognizer` with `OnlineTransducerModelConfig`) exist.
- `worker.rs` is already generic over `Box<dyn VadBackend + Send>` and `Box<dyn StreamingAsrBackend + Send>` in `SpeechWorkerHandle::spawn_with_backends`. Only `spawn_sherpa` assumes `SherpaOnnxRecognizer`.
- `models.rs` defines `ModelKind::{Vad, StreamingAsr}` and a flat `InstalledModelPaths { vad_onnx, encoder_onnx, decoder_onnx, joiner_onnx, tokens_txt }`.
- `wayland/mod.rs:2406` is the single production call site calling `SpeechWorkerHandle::spawn_sherpa`.
- Pinned `sherpa-onnx = "2"` (2.0.4) already ships `OnlineTransducerModelConfig`, `OnlineParaformerModelConfig`, `OnlineZipformer2CtcModelConfig`, `OnlineNemoCtcModelConfig`, and `OfflineRecognizer` configs for `OfflineTransducerModelConfig`, `OfflineWhisperModelConfig`, `OfflineMoonshineModelConfig`, `OfflineSenseVoiceModelConfig`, `OfflineNemoEncDecCtcModelConfig`, `OfflineParaformerModelConfig`, and `OfflineZipformerCtcModelConfig`.

## Goals / Non-Goals

**Goals:**
- Support multiple `sherpa-onnx` ASR architectures behind the existing `StreamingAsrBackend` trait with zero new crate dependencies.
- Keep `SpeechWorkerHandle::spawn_with_backends`, the lock-free `SharedCursorState` bus, and `ScriptConstrainedAligner` unchanged.
- Keep existing `SpeechConfig` fields, `silero-vad`, and `zipformer-*` model IDs 100% backwards-compatible.
- Keep changes minimal and strictly scoped to `src/speech/` plus light UI/CLI labeling.

**Non-Goals:**
- Adding remote/cloud ASR HTTP APIs (e.g., OpenAI/Deepgram).
- Replacing `sherpa-onnx` with `whisper-rs` or `ort` directly.
- Changing the VAD backend (Silero VAD remains shared across all ASR models).
- Adding custom hotword boosting for offline Whisper/Moonshine models (hotword biasing remains best-effort for transducer models that support it).

## Decisions

1. **Keep `StreamingAsrBackend` as-is (no second trait)**
   - *Rationale*: `accept_waveform`, `poll_partial_text`, `on_speech_pause`, and `reset` already cover both streaming and buffered/VAD-chunked models cleanly. Splitting into `StreamingAsrBackend` + `OfflineAsrBackend` would push branching into `worker.rs` for no benefit.
   - *Alternative considered*: Separate `AsrBackend` trait with a push-vs-pull enum — rejected as unnecessary abstraction.

2. **Add `AsrArchitecture` enum and make `InstalledModelPaths` carry an `AsrModelFiles` enum**
   - *Rationale*:
     ```rust
     pub enum AsrArchitecture {
       OnlineTransducer,
       OfflineTransducer, // e.g., Parakeet TDT
       OfflineWhisper,
       OfflineMoonshine,
     }

     pub enum AsrModelFiles {
       OnlineTransducer {
         encoder_onnx: PathBuf,
         decoder_onnx: PathBuf,
         joiner_onnx: PathBuf,
         tokens_txt: PathBuf,
       },
       OfflineTransducer {
         encoder_onnx: PathBuf,
         decoder_onnx: PathBuf,
         joiner_onnx: PathBuf,
         tokens_txt: PathBuf,
       },
       OfflineWhisper {
         encoder_onnx: PathBuf,
         decoder_onnx: PathBuf,
         tokens_txt: PathBuf,
       },
       OfflineMoonshine {
         preprocessor_onnx: PathBuf,
         encoder_onnx: PathBuf,
         uncached_decoder_onnx: PathBuf,
         cached_decoder_onnx: PathBuf,
         tokens_txt: PathBuf,
       },
     }
     ```
     `InstalledModelPaths { vad_onnx: PathBuf, asr: AsrModelFiles }` makes invalid combinations unrepresentable at compile time and keeps `resolve_voice_sync_paths` simple.
   - *Alternative considered*: Making `joiner_onnx`, `preprocessor_onnx`, etc. `Option<PathBuf>` — rejected because every caller would need ad-hoc runtime checks.

3. **Keep `ModelKind` minimal (`Vad | Asr`) or preserve `StreamingAsr` + add `architecture: Option<AsrArchitecture>` on `ModelSpec`**
   - *Rationale*: Keeping `ModelKind::StreamingAsr` or adding `ModelKind::OfflineAsr`? Adding `ModelKind::OfflineAsr` makes CLI (`kprompter models list`) and UI filtering explicit, while `is_asr()` helper (`matches!(self, ModelKind::StreamingAsr | ModelKind::OfflineAsr)`) avoids scattering match arms. Existing `ModelKind::StreamingAsr` stays untouched.

4. **Offline adapter (`SherpaOnnxOfflineRecognizer`) decodes on `on_speech_pause` and on a bounded rolling interval**
   - *Rationale*:
     - Buffers incoming 16 kHz mono PCM samples inside `Vec<f32>`.
     - On `on_speech_pause`, decodes the full buffer once, clears the buffer, and returns the text if non-empty.
     - During continuous speech (no pause), if buffered duration exceeds a configurable/constant cap (e.g., 2.5–3.0 s), decodes a bounded window (keeping a short tail overlap or resetting after decode up to a max buffer cap) so memory is bounded and the teleprompter still advances mid-sentence.
     - `reset()` clears the buffer and `last_text`.
   - *Trade-off*: Slightly higher latency and CPU bursts than streaming Zipformer; documented in UI model labels ("Offline — higher accuracy, slight lag").

5. **Dispatch inside `SpeechWorkerHandle::spawn_sherpa` via `engine::create_asr_backend(paths, cfg, &hotwords)`**
   - *Rationale*: `wayland/mod.rs:2406` doesn't need any signature change; `spawn_sherpa` calls one small factory helper matching on `&paths.asr`.

## Risks / Trade-offs

- **[Offline decode latency spikes on CPU]** → Cap `asr_threads` (existing `1..=4` clamp) and keep offline buffer bounded (max ~15 s hard cap; periodic window decode during long utterances). Surface a short "Offline" badge in Settings so users know streaming Zipformer is lowest latency.
- **[Whisper/Moonshine archive URLs & filenames vary across sherpa-onnx releases]** → Verify exact tarball URLs and `required_files` against upstream `k2-fsa/sherpa-onnx` release assets before enabling download entries in `MODEL_REGISTRY` (do not guess filenames).
- **[Existing tests constructing `InstalledModelPaths` directly]** → Update struct literal sites in unit tests to use `InstalledModelPaths { vad_onnx, asr: AsrModelFiles::OnlineTransducer { ... } }`.
- **[`OfflineWhisperModelConfig` language field]** → Pass model spec's `SpeechLanguage` (`"en"`, `"es"`, or `""` for auto) into `OfflineWhisperModelConfig.language`.
