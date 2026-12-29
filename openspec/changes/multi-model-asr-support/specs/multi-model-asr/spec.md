# Spec Delta

## Purpose

Lets users discover, download, select, and run multiple local `sherpa-onnx` speech recognition model architectures (streaming transducer, offline transducer/Parakeet, Whisper, and Moonshine) for Voice Sync without changing how audio capture, alignment, or scrolling behave.

## ADDED Requirements

### Requirement: Model registry declares ASR architecture metadata
The system SHALL declare an explicit architecture type on each ASR model entry in the model registry so streaming and offline model families are distinguished without inferring layout from file names.

#### Scenario: Existing streaming Zipformer models keep their IDs and behavior
- **WHEN** a user inspects the model registry or has an existing config referencing `zipformer-en-int8`, `zipformer-es-kroko`, or `zipformer-bilingual-zh-en-int8`
- **THEN** each entry resolves as a streaming transducer model with the same model ID and default behavior

#### Scenario: Alternative offline model families appear in registry
- **WHEN** a user lists available models in Settings or via CLI
- **THEN** offline model entries (such as Parakeet/offline transducer, Whisper, or Moonshine) report their architecture family alongside language and size

### Requirement: Architecture-specific model path resolution
The system SHALL resolve local model file paths according to the selected model's architecture instead of assuming every ASR model provides `encoder`, `decoder`, `joiner`, and `tokens` files.

#### Scenario: Resolving an online transducer model
- **WHEN** resolving paths for a streaming transducer model with all required files present
- **THEN** the resolver returns the VAD path plus encoder, decoder, joiner, and tokens paths

#### Scenario: Resolving an offline Whisper model
- **WHEN** resolving paths for an offline Whisper model with its encoder, decoder, and tokens files present
- **THEN** the resolver succeeds without requiring a joiner file

#### Scenario: Missing required file fails clearly
- **WHEN** any required file for the selected model's architecture is missing or unreadable
- **THEN** path resolution returns an error naming the missing file and model without crashing

### Requirement: Offline ASR models integrate through the existing streaming worker contract
The system SHALL run offline (VAD-chunked) `sherpa-onnx` ASR models behind the existing speech recognition backend trait so the speech worker loop, cursor bus, and script aligner require no architecture-specific branches.

#### Scenario: Speech pause emits decoded hypothesis for offline backend
- **WHEN** an offline ASR backend receives mono 16 kHz speech samples followed by a speech-pause flush
- **THEN** it decodes the buffered utterance and returns the recognized text hypothesis

#### Scenario: Long utterance decodes on bounded window
- **WHEN** an offline ASR backend buffers speech longer than its maximum window duration without a pause
- **THEN** it produces a periodic partial hypothesis and bounds buffered memory

#### Scenario: Reset clears pending audio
- **WHEN** the worker resets the recognizer (for example on manual cursor jump or script reload)
- **THEN** any buffered un-decoded audio and cached hypothesis are discarded

### Requirement: Worker dispatches backend by resolved model architecture
The system SHALL instantiate the matching online or offline recognizer from the resolved model paths and fall back cleanly to Manual WPM with a status message if initialization fails.

#### Scenario: Selecting an installed offline model activates offline recognizer
- **WHEN** Voice Sync starts with an installed offline model selected as `active_model`
- **THEN** the speech worker initializes the corresponding offline recognizer paired with Silero VAD

#### Scenario: Incompatible or corrupt model falls back safely
- **WHEN** recognizer initialization fails for the selected model
- **THEN** Voice Sync reports a readable error and switches back to Manual WPM without terminating the app
