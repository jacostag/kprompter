use std::collections::HashSet;
use std::fs;
use std::path::Path;

use sherpa_onnx::{
  OfflineModelConfig, OfflineMoonshineModelConfig, OfflineRecognizer, OfflineRecognizerConfig,
  OfflineTransducerModelConfig, OfflineWhisperModelConfig, OnlineModelConfig, OnlineRecognizer,
  OnlineRecognizerConfig, OnlineStream, OnlineTransducerModelConfig, SileroVadModelConfig,
  VadModelConfig, VoiceActivityDetector,
};

use crate::audio::TARGET_SAMPLE_RATE;
use crate::config::{SpeechConfig, SpeechLanguage};
use crate::speech::models::{AsrModelFiles, InstalledModelPaths, ModelManager};

const SILERO_WINDOW_SAMPLES: usize = 512;
const SILERO_THRESHOLD: f32 = 0.5;
const SILERO_MIN_SPEECH_SECS: f32 = 0.06;
const SILERO_MAX_SPEECH_SECS: f32 = 20.0;
const VAD_BUFFER_SECS: f32 = 30.0;
const PAUSE_TAIL_PAD_SAMPLES: usize = 5120; // 320 ms at 16 kHz mono
const OFFLINE_WINDOW_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize) * 3; // 3 s rolling decode
const OFFLINE_MAX_BUFFER_SAMPLES: usize = (TARGET_SAMPLE_RATE as usize) * 15; // 15 s hard cap

const FEATURE_DIM: i32 = 80;
const DEFAULT_MAX_ACTIVE_PATHS: i32 = 4;
const DEFAULT_HOTWORDS_SCORE: f32 = 1.5;
const ENDPOINT_RULE1_SILENCE_SECS: f32 = 2.4;
const ENDPOINT_RULE2_SILENCE_SECS: f32 = 1.2;
const ENDPOINT_RULE3_MAX_UTTERANCE_SECS: f32 = 20.0;
const MAX_HOTWORDS: usize = 32;

/// Errors raised while configuring or initializing local speech inference engines.
#[derive(Debug, thiserror::Error)]
pub enum SpeechEngineError {
  #[error("invalid speech engine configuration: {0}")]
  InvalidConfig(String),
  #[error("failed to initialize Silero VAD from '{0}'")]
  VadInitFailed(String),
  #[error("failed to initialize ASR recognizer from '{0}'")]
  AsrInitFailed(String),
  #[error("I/O error while loading speech engine resources: {0}")]
  Io(#[from] std::io::Error),
}

/// Abstract voice activity detection backend accepting 16 kHz mono PCM chunks.
pub trait VadBackend {
  /// Feeds a slice of 16 kHz mono `f32` PCM samples and returns `true` while speech is active.
  fn accept_chunk(&mut self, pcm_16k: &[f32]) -> bool;

  /// Clears internal detector state and buffered frames.
  fn reset(&mut self);
}

/// Abstract streaming speech recognition backend emitting incremental hypotheses.
pub trait StreamingAsrBackend {
  /// Appends mono PCM samples at `sample_rate` Hz into the active recognition stream.
  fn accept_waveform(&mut self, sample_rate: i32, samples: &[f32]);

  /// Decodes any ready frames and returns updated partial transcript text when available.
  fn poll_partial_text(&mut self) -> Option<String>;

  /// Flushes trailing lookahead context on a `speaking -> silence` transition and returns any
  /// newly decoded hypothesis.
  fn on_speech_pause(&mut self) -> Option<String> {
    None
  }

  /// Resets the streaming decoder state for a fresh segment or cursor jump.
  fn reset(&mut self);
}

/// `sherpa-onnx` Silero VAD wrapper that buffers arbitrary chunk sizes (e.g. 480 samples / 30 ms)
/// into Silero's 512-sample windows and tracks speech state across `min_silence_duration`.
pub struct SherpaOnnxVad {
  detector: VoiceActivityDetector,
  pending: Vec<f32>,
  speech_detected: bool,
}

impl SherpaOnnxVad {
  /// Initializes a Silero VAD detector from `model_path` using `cfg.vad_silence_ms`.
  pub fn new(model_path: &Path, cfg: &SpeechConfig) -> Result<Self, SpeechEngineError> {
    let model = validate_model_file(model_path, "Silero VAD model")?;
    let min_silence_duration = f32::from(cfg.vad_silence_ms) / 1000.0;

    let vad_config = VadModelConfig {
      silero_vad: SileroVadModelConfig {
        model: Some(model),
        threshold: SILERO_THRESHOLD,
        min_silence_duration,
        min_speech_duration: SILERO_MIN_SPEECH_SECS,
        window_size: SILERO_WINDOW_SAMPLES as i32,
        max_speech_duration: SILERO_MAX_SPEECH_SECS,
      },
      sample_rate: TARGET_SAMPLE_RATE as i32,
      num_threads: 1,
      provider: Some("cpu".to_string()),
      debug: false,
      ..Default::default()
    };

    let detector = VoiceActivityDetector::create(&vad_config, VAD_BUFFER_SECS)
      .ok_or_else(|| SpeechEngineError::VadInitFailed(model_path.display().to_string()))?;

    Ok(Self {
      detector,
      pending: Vec::with_capacity(SILERO_WINDOW_SAMPLES * 2),
      speech_detected: false,
    })
  }
}

impl VadBackend for SherpaOnnxVad {
  fn accept_chunk(&mut self, pcm_16k: &[f32]) -> bool {
    if pcm_16k.is_empty() {
      return self.speech_detected;
    }

    self
      .pending
      .extend(pcm_16k.iter().map(|&s| if s.is_finite() { s } else { 0.0 }));

    while self.pending.len() >= SILERO_WINDOW_SAMPLES {
      self
        .detector
        .accept_waveform(&self.pending[..SILERO_WINDOW_SAMPLES]);
      self.pending.drain(..SILERO_WINDOW_SAMPLES);
      while !self.detector.is_empty() {
        self.detector.pop();
      }
      self.speech_detected = self.detector.detected();
    }

    self.speech_detected
  }

  fn reset(&mut self) {
    self.detector.reset();
    self.detector.clear();
    self.pending.clear();
    self.speech_detected = false;
  }
}

#[derive(Default)]
struct OfflineBuffer {
  samples: Vec<f32>,
  samples_since_decode: usize,
  last_text: String,
}

impl OfflineBuffer {
  fn accept(&mut self, samples: &[f32]) {
    if samples.is_empty() {
      return;
    }
    self.samples.extend_from_slice(samples);
    self.samples_since_decode = self.samples_since_decode.saturating_add(samples.len());
    if self.samples.len() > OFFLINE_MAX_BUFFER_SAMPLES {
      let excess = self.samples.len() - OFFLINE_MAX_BUFFER_SAMPLES;
      self.samples.drain(..excess);
    }
  }

  fn poll_window(&mut self, decode: impl FnOnce(&[f32]) -> Option<String>) -> Option<String> {
    if self.samples_since_decode < OFFLINE_WINDOW_SAMPLES || self.samples.is_empty() {
      return None;
    }
    self.samples_since_decode = 0;
    let text = decode(&self.samples)?;
    if text.is_empty() || text == self.last_text {
      return None;
    }
    self.last_text.clone_from(&text);
    Some(text)
  }

  fn flush_pause(&mut self, decode: impl FnOnce(&[f32]) -> Option<String>) -> Option<String> {
    if self.samples.is_empty() {
      return None;
    }
    let text = decode(&self.samples);
    self.reset();
    text.filter(|t| !t.is_empty())
  }

  fn reset(&mut self) {
    self.samples.clear();
    self.samples_since_decode = 0;
    self.last_text.clear();
  }
}

/// `sherpa-onnx` offline (VAD-chunked) ASR wrapper adapting transducer/Parakeet, Whisper,
/// and Moonshine models to [`StreamingAsrBackend`].
pub struct SherpaOnnxOfflineRecognizer {
  recognizer: OfflineRecognizer,
  buffer: OfflineBuffer,
}

impl SherpaOnnxOfflineRecognizer {
  /// Creates an offline recognizer from architecture-specific `paths` and `cfg`.
  pub fn new(paths: &InstalledModelPaths, cfg: &SpeechConfig) -> Result<Self, SpeechEngineError> {
    let num_threads = i32::from(cfg.asr_threads.clamp(1, 4));
    let mut model_config = OfflineModelConfig {
      num_threads,
      provider: Some("cpu".to_string()),
      debug: false,
      ..Default::default()
    };

    let err_path = match &paths.asr {
      AsrModelFiles::OfflineTransducer {
        encoder_onnx,
        decoder_onnx,
        joiner_onnx,
        tokens_txt,
      } => {
        model_config.transducer = OfflineTransducerModelConfig {
          encoder: Some(validate_model_file(encoder_onnx, "ASR encoder model")?),
          decoder: Some(validate_model_file(decoder_onnx, "ASR decoder model")?),
          joiner: Some(validate_model_file(joiner_onnx, "ASR joiner model")?),
        };
        model_config.tokens = Some(validate_model_file(tokens_txt, "ASR tokens file")?);
        model_config.model_type = Some("nemo_transducer".to_string());
        encoder_onnx
      }
      AsrModelFiles::OfflineWhisper {
        encoder_onnx,
        decoder_onnx,
        tokens_txt,
      } => {
        let language = ModelManager::find_spec(&cfg.active_model).and_then(|s| match s.language {
          SpeechLanguage::English => Some("en".to_string()),
          SpeechLanguage::Spanish => Some("es".to_string()),
          SpeechLanguage::Multilingual => None,
        });
        model_config.whisper = OfflineWhisperModelConfig {
          encoder: Some(validate_model_file(encoder_onnx, "Whisper encoder model")?),
          decoder: Some(validate_model_file(decoder_onnx, "Whisper decoder model")?),
          language,
          task: Some("transcribe".to_string()),
          ..Default::default()
        };
        model_config.tokens = Some(validate_model_file(tokens_txt, "ASR tokens file")?);
        encoder_onnx
      }
      AsrModelFiles::OfflineMoonshine {
        preprocessor_onnx,
        encoder_onnx,
        uncached_decoder_onnx,
        cached_decoder_onnx,
        tokens_txt,
      } => {
        model_config.moonshine = OfflineMoonshineModelConfig {
          preprocessor: Some(validate_model_file(
            preprocessor_onnx,
            "Moonshine preprocessor model",
          )?),
          encoder: Some(validate_model_file(
            encoder_onnx,
            "Moonshine encoder model",
          )?),
          uncached_decoder: Some(validate_model_file(
            uncached_decoder_onnx,
            "Moonshine uncached decoder model",
          )?),
          cached_decoder: Some(validate_model_file(
            cached_decoder_onnx,
            "Moonshine cached decoder model",
          )?),
          merged_decoder: None,
        };
        model_config.tokens = Some(validate_model_file(tokens_txt, "ASR tokens file")?);
        encoder_onnx
      }
      AsrModelFiles::OnlineTransducer { .. } | AsrModelFiles::TinyAsr { .. } => {
        return Err(SpeechEngineError::AsrInitFailed(
          "expected an offline model for SherpaOnnxOfflineRecognizer".to_string(),
        ));
      }
    };

    let mut rec_config = OfflineRecognizerConfig::default();
    rec_config.feat_config.sample_rate = TARGET_SAMPLE_RATE as i32;
    rec_config.feat_config.feature_dim = FEATURE_DIM;
    rec_config.model_config = model_config;
    rec_config.decoding_method = Some("greedy_search".to_string());

    let recognizer = OfflineRecognizer::create(&rec_config)
      .ok_or_else(|| SpeechEngineError::AsrInitFailed(err_path.display().to_string()))?;

    Ok(Self {
      recognizer,
      buffer: OfflineBuffer::default(),
    })
  }
}

fn decode_offline(rec: &OfflineRecognizer, samples: &[f32]) -> Option<String> {
  let stream = rec.create_stream();
  stream.accept_waveform(TARGET_SAMPLE_RATE as i32, samples);
  rec.decode(&stream);
  let text = stream.get_result()?.text.trim().to_string();
  (!text.is_empty()).then_some(text)
}

impl StreamingAsrBackend for SherpaOnnxOfflineRecognizer {
  fn accept_waveform(&mut self, _sample_rate: i32, samples: &[f32]) {
    self.buffer.accept(samples);
  }

  fn poll_partial_text(&mut self) -> Option<String> {
    let rec = &self.recognizer;
    self
      .buffer
      .poll_window(|samples| decode_offline(rec, samples))
  }

  fn on_speech_pause(&mut self) -> Option<String> {
    let rec = &self.recognizer;
    self
      .buffer
      .flush_pause(|samples| decode_offline(rec, samples))
  }

  fn reset(&mut self) {
    self.buffer.reset();
  }
}

/// Pass-through VAD used when the ASR backend (e.g., `tinyasr`) runs Silero VAD internally.
pub struct PassThroughVad;

impl VadBackend for PassThroughVad {
  fn accept_chunk(&mut self, _pcm_16k: &[f32]) -> bool {
    true
  }

  fn reset(&mut self) {}
}

/// Pure-Rust `tinyasr` INT4 Zipformer backend implementing [`StreamingAsrBackend`].
pub struct TinyAsrBackend {
  // Drop session before models so the borrowed `&'static Models` remains valid.
  session: Option<tinyasr::Session<'static>>,
  models: Box<tinyasr::Models>,
  langs: Vec<&'static str>,
  committed_text: String,
  partial_text: String,
  last_emitted: String,
}

// SAFETY: `tinyasr::Options::clock` is always `None` here; all other `Models`/`Session` fields are `Send`.
unsafe impl Send for TinyAsrBackend {}

impl TinyAsrBackend {
  /// Loads `model_tzf` and `vad_onnx` bytes into `tinyasr::Models` and opens a live session.
  pub fn new(paths: &InstalledModelPaths, cfg: &SpeechConfig) -> Result<Self, SpeechEngineError> {
    let model_tzf = match &paths.asr {
      AsrModelFiles::TinyAsr { model_tzf } => model_tzf,
      _ => {
        return Err(SpeechEngineError::AsrInitFailed(
          "expected a TinyASR model for TinyAsrBackend".to_string(),
        ));
      }
    };
    validate_model_file(model_tzf, "TinyASR model")?;
    validate_model_file(&paths.vad_onnx, "Silero VAD model")?;

    let asr_bytes = fs::read(model_tzf)?;
    let vad_bytes = fs::read(&paths.vad_onnx)?;
    let mut models = Box::new(
      tinyasr::Models::load(tinyasr::Files {
        asr: &asr_bytes,
        vad: &vad_bytes,
      })
      .map_err(|err| SpeechEngineError::AsrInitFailed(format!("{}: {err}", model_tzf.display())))?,
    );
    models.set_threads(usize::from(cfg.asr_threads.clamp(1, 4)));

    let langs: Vec<&'static str> =
      match ModelManager::find_spec(&cfg.active_model).map(|s| s.language) {
        Some(SpeechLanguage::English) => vec!["en"],
        Some(SpeechLanguage::Spanish) => vec!["es"],
        _ => Vec::new(),
      };
    let models_ref: &'static tinyasr::Models =
      unsafe { &*(models.as_ref() as *const tinyasr::Models) };
    let session = tinyasr::Session::new(models_ref, &langs, tinyasr::Options::default());

    Ok(Self {
      session: Some(session),
      models,
      langs,
      committed_text: String::new(),
      partial_text: String::new(),
      last_emitted: String::new(),
    })
  }

  fn apply_events(&mut self, events: Vec<tinyasr::Event>) {
    apply_tinyasr_events(events, &mut self.committed_text, &mut self.partial_text);
  }

  fn take_changed_text(&mut self) -> Option<String> {
    let combined = format_tinyasr_hypothesis(&self.committed_text, &self.partial_text);
    if combined.is_empty() || combined == self.last_emitted {
      return None;
    }
    self.last_emitted.clone_from(&combined);
    Some(combined)
  }
}

impl Drop for TinyAsrBackend {
  fn drop(&mut self) {
    self.session = None;
  }
}

fn join_tinyasr_words(words: &[tinyasr::Word]) -> String {
  let mut out = String::new();
  for w in words {
    if !out.is_empty() && !w.join {
      out.push(' ');
    }
    out.push_str(&w.text);
  }
  out
}

fn apply_tinyasr_events(events: Vec<tinyasr::Event>, committed: &mut String, partial: &mut String) {
  for ev in events {
    match ev {
      tinyasr::Event::Commit(words) => {
        let seg = join_tinyasr_words(&words);
        if !seg.is_empty() {
          if !committed.is_empty() {
            committed.push(' ');
          }
          committed.push_str(&seg);
        }
        partial.clear();
      }
      tinyasr::Event::Replace(words) => {
        *committed = join_tinyasr_words(&words);
        partial.clear();
      }
      tinyasr::Event::Partial { open, tail } => {
        let mut combined = open;
        combined.extend(tail);
        *partial = join_tinyasr_words(&combined);
      }
      tinyasr::Event::Language(_) | tinyasr::Event::Eou { .. } => {}
    }
  }
}

fn format_tinyasr_hypothesis(committed: &str, partial: &str) -> String {
  match (committed.is_empty(), partial.is_empty()) {
    (true, true) => String::new(),
    (false, true) => committed.to_string(),
    (true, false) => partial.to_string(),
    (false, false) => format!("{committed} {partial}"),
  }
}

impl StreamingAsrBackend for TinyAsrBackend {
  fn accept_waveform(&mut self, _sample_rate: i32, samples: &[f32]) {
    if samples.is_empty() {
      return;
    }
    if let Some(session) = self.session.as_mut() {
      let events = session.push(samples);
      self.apply_events(events);
    }
  }

  fn poll_partial_text(&mut self) -> Option<String> {
    self.take_changed_text()
  }

  fn on_speech_pause(&mut self) -> Option<String> {
    if let Some(session) = self.session.as_mut() {
      let events = session.finish();
      self.apply_events(events);
    }
    self.take_changed_text()
  }

  fn reset(&mut self) {
    self.session = None;
    self.committed_text.clear();
    self.partial_text.clear();
    self.last_emitted.clear();
    let models_ref: &'static tinyasr::Models =
      unsafe { &*(self.models.as_ref() as *const tinyasr::Models) };
    self.session = Some(tinyasr::Session::new(
      models_ref,
      &self.langs,
      tinyasr::Options::default(),
    ));
  }
}

/// Instantiates the matching VAD backend (`PassThroughVad` for TinyASR, Silero via `sherpa-onnx` otherwise).
pub fn create_vad_backend(
  paths: &InstalledModelPaths,
  cfg: &SpeechConfig,
) -> Result<Box<dyn VadBackend + Send>, SpeechEngineError> {
  match &paths.asr {
    AsrModelFiles::TinyAsr { .. } => Ok(Box::new(PassThroughVad)),
    _ => Ok(Box::new(SherpaOnnxVad::new(&paths.vad_onnx, cfg)?)),
  }
}

/// Instantiates the matching online, offline, or TinyASR backend for `paths`.
pub fn create_asr_backend(
  paths: &InstalledModelPaths,
  cfg: &SpeechConfig,
  hotwords: &[String],
) -> Result<Box<dyn StreamingAsrBackend + Send>, SpeechEngineError> {
  match &paths.asr {
    AsrModelFiles::OnlineTransducer { .. } => {
      Ok(Box::new(SherpaOnnxRecognizer::new(paths, cfg, hotwords)?))
    }
    AsrModelFiles::OfflineTransducer { .. }
    | AsrModelFiles::OfflineWhisper { .. }
    | AsrModelFiles::OfflineMoonshine { .. } => {
      Ok(Box::new(SherpaOnnxOfflineRecognizer::new(paths, cfg)?))
    }
    AsrModelFiles::TinyAsr { .. } => Ok(Box::new(TinyAsrBackend::new(paths, cfg)?)),
  }
}

/// `sherpa-onnx` streaming transducer ASR wrapper using CPU ONNX Runtime with optional
/// `modified_beam_search` hotword context biasing and automatic `greedy_search` fallback.
pub struct SherpaOnnxRecognizer {
  // Drop stream before recognizer so C++ stream destruction observes a live recognizer.
  stream: OnlineStream,
  recognizer: OnlineRecognizer,
  last_text: String,
}

impl SherpaOnnxRecognizer {
  /// Creates a streaming transducer recognizer from `paths`, `cfg`, and optional script `hotwords`.
  pub fn new(
    paths: &InstalledModelPaths,
    cfg: &SpeechConfig,
    hotwords: &[String],
  ) -> Result<Self, SpeechEngineError> {
    let (encoder_onnx, decoder_onnx, joiner_onnx, tokens_txt) = match &paths.asr {
      AsrModelFiles::OnlineTransducer {
        encoder_onnx,
        decoder_onnx,
        joiner_onnx,
        tokens_txt,
      } => (encoder_onnx, decoder_onnx, joiner_onnx, tokens_txt),
      _ => {
        return Err(SpeechEngineError::AsrInitFailed(
          "expected an online transducer model for SherpaOnnxRecognizer".to_string(),
        ));
      }
    };
    let encoder = validate_model_file(encoder_onnx, "ASR encoder model")?;
    let decoder = validate_model_file(decoder_onnx, "ASR decoder model")?;
    let joiner = validate_model_file(joiner_onnx, "ASR joiner model")?;
    let tokens = validate_model_file(tokens_txt, "ASR tokens file")?;

    let num_threads = i32::from(cfg.asr_threads.clamp(1, 4));
    let base_model_config = OnlineModelConfig {
      transducer: OnlineTransducerModelConfig {
        encoder: Some(encoder),
        decoder: Some(decoder),
        joiner: Some(joiner),
      },
      tokens: Some(tokens),
      num_threads,
      provider: Some("cpu".to_string()),
      debug: false,
      ..Default::default()
    };

    let recognizer = if cfg.hotwords_enabled && !hotwords.is_empty() {
      match prepare_hotwords(tokens_txt, hotwords) {
        Ok(Some(prepared)) => {
          let mut beam_model = base_model_config.clone();
          beam_model.modeling_unit = prepared.modeling_unit;
          beam_model.bpe_vocab = prepared.bpe_vocab;

          let mut beam_config = base_recognizer_config(beam_model, "modified_beam_search");
          beam_config.max_active_paths = DEFAULT_MAX_ACTIVE_PATHS;
          beam_config.hotwords_buf = Some(prepared.buf);
          beam_config.hotwords_score = DEFAULT_HOTWORDS_SCORE;

          if let Some(rec) = OnlineRecognizer::create(&beam_config) {
            rec
          } else {
            tracing::warn!(
              "OnlineRecognizer creation with modified_beam_search + hotwords failed; falling back to greedy_search"
            );
            create_greedy_recognizer(base_model_config, encoder_onnx)?
          }
        }
        Ok(None) => create_greedy_recognizer(base_model_config, encoder_onnx)?,
        Err(err) => {
          tracing::warn!(
            "Failed to prepare hotwords from '{}': {err}; falling back to greedy_search",
            tokens_txt.display()
          );
          create_greedy_recognizer(base_model_config, encoder_onnx)?
        }
      }
    } else {
      create_greedy_recognizer(base_model_config, encoder_onnx)?
    };

    let stream = recognizer.create_stream();
    Ok(Self {
      stream,
      recognizer,
      last_text: String::new(),
    })
  }
}

impl StreamingAsrBackend for SherpaOnnxRecognizer {
  fn accept_waveform(&mut self, sample_rate: i32, samples: &[f32]) {
    if !samples.is_empty() {
      self.stream.accept_waveform(sample_rate, samples);
    }
  }

  fn poll_partial_text(&mut self) -> Option<String> {
    while self.recognizer.is_ready(&self.stream) {
      self.recognizer.decode(&self.stream);
    }

    let text = self
      .recognizer
      .get_result(&self.stream)
      .map(|res| res.text.trim().to_string())
      .filter(|t| !t.is_empty());

    if self.recognizer.is_endpoint(&self.stream) {
      self.recognizer.reset(&self.stream);
      self.last_text.clear();
      return text;
    }

    match text {
      Some(t) if t != self.last_text => {
        self.last_text = t.clone();
        Some(t)
      }
      _ => None,
    }
  }

  fn on_speech_pause(&mut self) -> Option<String> {
    static PAUSE_TAIL_PAD: [f32; PAUSE_TAIL_PAD_SAMPLES] = [0.0; PAUSE_TAIL_PAD_SAMPLES];
    self
      .stream
      .accept_waveform(TARGET_SAMPLE_RATE as i32, &PAUSE_TAIL_PAD);
    self.poll_partial_text()
  }

  fn reset(&mut self) {
    self.recognizer.reset(&self.stream);
    self.last_text.clear();
  }
}

fn base_recognizer_config(
  model_config: OnlineModelConfig,
  decoding_method: &str,
) -> OnlineRecognizerConfig {
  let mut feat_config = OnlineRecognizerConfig::default().feat_config;
  feat_config.sample_rate = TARGET_SAMPLE_RATE as i32;
  feat_config.feature_dim = FEATURE_DIM;

  OnlineRecognizerConfig {
    feat_config,
    model_config,
    decoding_method: Some(decoding_method.to_string()),
    enable_endpoint: true,
    rule1_min_trailing_silence: ENDPOINT_RULE1_SILENCE_SECS,
    rule2_min_trailing_silence: ENDPOINT_RULE2_SILENCE_SECS,
    rule3_min_utterance_length: ENDPOINT_RULE3_MAX_UTTERANCE_SECS,
    ..Default::default()
  }
}

fn create_greedy_recognizer(
  model_config: OnlineModelConfig,
  encoder_path: &Path,
) -> Result<OnlineRecognizer, SpeechEngineError> {
  let greedy_config = base_recognizer_config(model_config, "greedy_search");

  OnlineRecognizer::create(&greedy_config)
    .ok_or_else(|| SpeechEngineError::AsrInitFailed(encoder_path.display().to_string()))
}

fn validate_model_file(path: &Path, label: &str) -> Result<String, SpeechEngineError> {
  if !path.is_file() {
    return Err(SpeechEngineError::InvalidConfig(format!(
      "{label} does not exist: {}",
      path.display()
    )));
  }
  let text = path.to_str().ok_or_else(|| {
    SpeechEngineError::InvalidConfig(format!(
      "{label} path is not valid UTF-8: {}",
      path.display()
    ))
  })?;
  if text.contains('\0') {
    return Err(SpeechEngineError::InvalidConfig(format!(
      "{label} path contains interior NUL byte"
    )));
  }
  Ok(text.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenCaseMode {
  UpperOnly,
  LowerOnly,
  Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedHotwords {
  buf: Vec<u8>,
  modeling_unit: Option<String>,
  bpe_vocab: Option<String>,
}

struct SymbolTableInfo {
  symbols: HashSet<String>,
  max_token_bytes: usize,
  has_sp_prefix: bool,
  has_cjk: bool,
  case_mode: TokenCaseMode,
}

fn load_symbol_table(tokens_path: &Path) -> Result<SymbolTableInfo, SpeechEngineError> {
  let raw = fs::read_to_string(tokens_path)?;
  let mut symbols = HashSet::new();
  let mut max_token_bytes = 0usize;
  let mut has_sp_prefix = false;
  let mut has_upper = false;
  let mut has_lower = false;
  let mut has_cjk = false;

  for line in raw.lines() {
    let trimmed = line.trim();
    if trimmed.is_empty() {
      continue;
    }
    let Some(token) = trimmed.split_whitespace().next() else {
      continue;
    };
    if token.is_empty() {
      continue;
    }

    let is_special = token.starts_with('<') && token.ends_with('>') && token.len() >= 3;
    if !is_special {
      if token.starts_with('\u{2581}') {
        has_sp_prefix = true;
      }
      for ch in token.chars() {
        if ch.is_ascii_uppercase() {
          has_upper = true;
        } else if ch.is_ascii_lowercase() {
          has_lower = true;
        } else if is_cjk_char(ch) {
          has_cjk = true;
        }
      }
    }

    max_token_bytes = max_token_bytes.max(token.len());
    symbols.insert(token.to_string());
  }

  let case_mode = match (has_upper, has_lower) {
    (true, false) => TokenCaseMode::UpperOnly,
    (false, true) => TokenCaseMode::LowerOnly,
    _ => TokenCaseMode::Mixed,
  };

  Ok(SymbolTableInfo {
    symbols,
    max_token_bytes,
    has_sp_prefix,
    has_cjk,
    case_mode,
  })
}

fn prepare_hotwords(
  tokens_path: &Path,
  hotwords: &[String],
) -> Result<Option<PreparedHotwords>, SpeechEngineError> {
  let info = load_symbol_table(tokens_path)?;
  if info.symbols.is_empty() {
    return Ok(None);
  }

  // Prefer SentencePiece pretokenized lines (`▁...` pieces verified in `tokens.txt`) so
  // sherpa-onnx never requires `bpe.vocab` on disk or hits `SHERPA_ONNX_EXIT(-1)`.
  if info.has_sp_prefix {
    let mut lines = Vec::new();
    for hw in hotwords.iter().take(MAX_HOTWORDS) {
      if let Some(line) = format_pretokenized_hotword(hw, &info) {
        lines.push(line);
      }
    }
    if !lines.is_empty() {
      return Ok(Some(PreparedHotwords {
        buf: lines.join("\n").into_bytes(),
        modeling_unit: None,
        bpe_vocab: None,
      }));
    }
  }

  // Fallback when `bpe.vocab` sits beside `tokens.txt`.
  if let Some(bpe_vocab_path) = tokens_path
    .parent()
    .map(|dir| dir.join("bpe.vocab"))
    .filter(|p| p.is_file())
    && let Ok(bpe_vocab_str) = validate_model_file(&bpe_vocab_path, "BPE vocab")
  {
    let lines = collect_plain_hotword_lines(hotwords, info.case_mode);
    if !lines.is_empty() {
      let modeling_unit = if info.has_cjk { "cjkchar+bpe" } else { "bpe" };
      return Ok(Some(PreparedHotwords {
        buf: lines.join("\n").into_bytes(),
        modeling_unit: Some(modeling_unit.to_string()),
        bpe_vocab: Some(bpe_vocab_str),
      }));
    }
  }

  // Pure character-level CJK models without `▁` prefix or `bpe.vocab`.
  if info.has_cjk {
    let mut lines = Vec::new();
    for hw in hotwords.iter().take(MAX_HOTWORDS) {
      let cleaned = sanitize_hotword_phrase(hw);
      if cleaned.is_empty() {
        continue;
      }
      let all_in_table = cleaned.chars().filter(|c| !c.is_whitespace()).all(|c| {
        let mut buf = [0_u8; 4];
        let s = c.encode_utf8(&mut buf);
        info.symbols.contains(s)
      });
      if all_in_table {
        lines.push(cleaned);
      }
    }
    if !lines.is_empty() {
      return Ok(Some(PreparedHotwords {
        buf: lines.join("\n").into_bytes(),
        modeling_unit: Some("cjkchar".to_string()),
        bpe_vocab: None,
      }));
    }
  }

  Ok(None)
}

fn format_pretokenized_hotword(raw: &str, info: &SymbolTableInfo) -> Option<String> {
  let cleaned = sanitize_hotword_phrase(raw);
  if cleaned.is_empty() {
    return None;
  }

  let mut out_pieces = Vec::new();
  for word in cleaned.split_whitespace() {
    if let Some(pieces) = segment_word_with_sp_candidates(word, info) {
      out_pieces.extend(pieces);
    } else if word.contains('-') {
      out_pieces.extend(segment_hyphenated_sp_word(word, info)?);
    } else {
      return None;
    }
  }

  if out_pieces.is_empty() || !out_pieces[0].starts_with('\u{2581}') {
    return None;
  }
  Some(out_pieces.join(" "))
}

fn segment_hyphenated_sp_word(word: &str, info: &SymbolTableInfo) -> Option<Vec<String>> {
  let mut split_pieces = Vec::new();
  let mut has_parts = false;
  let mut all_split = true;

  for sub in word.split('-').filter(|s| !s.is_empty()) {
    has_parts = true;
    if let Some(sub_pieces) = segment_word_with_sp_candidates(sub, info) {
      split_pieces.extend(sub_pieces);
    } else {
      all_split = false;
      break;
    }
  }

  if has_parts && all_split {
    return Some(split_pieces);
  }

  let collapsed = word.replace('-', "");
  segment_word_with_sp_candidates(&collapsed, info)
}

fn segment_word_with_sp_candidates(word: &str, info: &SymbolTableInfo) -> Option<Vec<String>> {
  let candidates: [Option<String>; 3] = match info.case_mode {
    TokenCaseMode::UpperOnly => [Some(word.to_ascii_uppercase()), None, None],
    TokenCaseMode::LowerOnly => [Some(word.to_ascii_lowercase()), None, None],
    TokenCaseMode::Mixed => [
      Some(word.to_string()),
      Some(word.to_ascii_uppercase()),
      Some(word.to_ascii_lowercase()),
    ],
  };

  for cand in candidates.into_iter().flatten() {
    if let Some(pieces) = segment_sp_dp(&cand, &info.symbols, info.max_token_bytes) {
      return Some(pieces);
    }
  }
  None
}

fn segment_sp_dp(
  word: &str,
  symbols: &HashSet<String>,
  max_token_bytes: usize,
) -> Option<Vec<String>> {
  if word.is_empty() || max_token_bytes == 0 {
    return None;
  }

  let prefixed = format!("\u{2581}{word}");
  let n = prefixed.len();
  let mut dp: Vec<Option<(usize, usize)>> = vec![None; n + 1];
  dp[0] = Some((0, 0));

  for i in 0..n {
    if !prefixed.is_char_boundary(i) {
      continue;
    }
    let Some((cur_count, _)) = dp[i] else {
      continue;
    };

    let limit = (i + max_token_bytes).min(n);
    for j in ((i + 1)..=limit).rev() {
      if !prefixed.is_char_boundary(j) {
        continue;
      }
      if symbols.contains(&prefixed[i..j]) {
        let next_count = cur_count + 1;
        let replace = match dp[j] {
          None => true,
          Some((prev_count, _)) => next_count < prev_count,
        };
        if replace {
          dp[j] = Some((next_count, i));
        }
      }
    }
  }

  dp[n]?;
  let mut pieces = Vec::new();
  let mut pos = n;
  while pos > 0 {
    let (_, prev) = dp[pos]?;
    pieces.push(prefixed[prev..pos].to_string());
    pos = prev;
  }
  pieces.reverse();

  if pieces.first().is_some_and(|p| p.starts_with('\u{2581}')) {
    Some(pieces)
  } else {
    None
  }
}

fn collect_plain_hotword_lines(hotwords: &[String], case_mode: TokenCaseMode) -> Vec<String> {
  hotwords
    .iter()
    .take(MAX_HOTWORDS)
    .filter_map(|hw| {
      let cleaned = sanitize_hotword_phrase(hw);
      if cleaned.is_empty() {
        return None;
      }
      Some(match case_mode {
        TokenCaseMode::UpperOnly => cleaned.to_ascii_uppercase(),
        TokenCaseMode::LowerOnly => cleaned.to_ascii_lowercase(),
        TokenCaseMode::Mixed => cleaned,
      })
    })
    .collect()
}

fn sanitize_hotword_phrase(raw: &str) -> String {
  if raw.contains(':') || raw.contains('\0') {
    return String::new();
  }
  raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_cjk_char(ch: char) -> bool {
  matches!(
    ch as u32,
    0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF | 0xF900..=0xFAFF
  )
}

#[cfg(test)]
mod tests {
  use std::time::{SystemTime, UNIX_EPOCH};

  use super::*;

  fn temp_dir(name: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap()
      .as_nanos();
    let dir = std::env::temp_dir().join(format!(
      "kprompter_engine_test_{name}_{}_{nanos}",
      std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
  }

  #[test]
  fn pretokenized_hotwords_segment_uppercase_and_lowercase_bpe_vocabularies() {
    let dir = temp_dir("bpe_tokens");
    let upper_tokens = dir.join("tokens_upper.txt");
    fs::write(
      &upper_tokens,
      "<blk> 0\n<unk> 1\n▁K 2\nPRO 3\nMP 4\nTER 5\n▁WAY 6\nLAND 7\n",
    )
    .unwrap();

    let prepared = prepare_hotwords(
      &upper_tokens,
      &[
        "Kprompter".to_string(),
        "Wayland".to_string(),
        "10:30".to_string(),
        "MissingWord".to_string(),
      ],
    )
    .unwrap()
    .expect("expected pretokenized hotwords");

    assert_eq!(prepared.modeling_unit, None);
    assert_eq!(prepared.bpe_vocab, None);
    assert_eq!(
      String::from_utf8(prepared.buf).unwrap(),
      "▁K PRO MP TER\n▁WAY LAND"
    );

    let lower_tokens = dir.join("tokens_lower.txt");
    fs::write(&lower_tokens, "<blk> 0\n▁rust 1\n▁pipe 2\nwire 3\n").unwrap();
    let prepared_lower = prepare_hotwords(
      &lower_tokens,
      &["Rust".to_string(), "Pipe-Wire".to_string()],
    )
    .unwrap()
    .expect("expected lowercase pretokenized hotwords");
    assert_eq!(
      String::from_utf8(prepared_lower.buf).unwrap(),
      "▁rust\n▁pipe wire"
    );

    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn prepare_hotwords_falls_back_cleanly_when_bpe_vocab_and_sp_prefix_are_absent() {
    let dir = temp_dir("no_bpe");
    let plain_tokens = dir.join("tokens.txt");
    fs::write(&plain_tokens, "<blk> 0\na 1\nb 2\n").unwrap();

    let prepared = prepare_hotwords(&plain_tokens, &["Kprompter".to_string()]).unwrap();
    assert_eq!(prepared, None);

    let _ = fs::remove_dir_all(&dir);
  }

  #[test]
  fn silero_min_speech_budget_and_default_pause_hook_stay_within_bounds() {
    struct DummyAsr;
    impl StreamingAsrBackend for DummyAsr {
      fn accept_waveform(&mut self, _sample_rate: i32, _samples: &[f32]) {}
      fn poll_partial_text(&mut self) -> Option<String> {
        None
      }
      fn reset(&mut self) {}
    }

    const {
      assert!(SILERO_MIN_SPEECH_SECS == 0.06);
      assert!(SILERO_MIN_SPEECH_SECS < 0.18);
      assert!(PAUSE_TAIL_PAD_SAMPLES == 5120);
    }
    let mut asr = DummyAsr;
    assert_eq!(asr.on_speech_pause(), None);
  }

  #[test]
  fn offline_buffer_handles_window_pause_cap_and_reset() {
    let mut buf = OfflineBuffer::default();
    let one_sec = vec![0.25_f32; TARGET_SAMPLE_RATE as usize];

    // Below 3 s window: no decode yet.
    buf.accept(&one_sec);
    buf.accept(&one_sec);
    assert_eq!(buf.poll_window(|_| Some("early".to_string())), None);

    // Reaching 3 s triggers one decode; unchanged text suppressed.
    buf.accept(&one_sec);
    assert_eq!(
      buf.poll_window(|s| Some(format!("len={}", s.len()))),
      Some(format!("len={OFFLINE_WINDOW_SAMPLES}"))
    );
    assert_eq!(buf.poll_window(|_| Some("ignored".to_string())), None);

    // Pause flushes and clears buffer.
    assert_eq!(
      buf.flush_pause(|s| Some(format!("final={}", s.len()))),
      Some(format!("final={OFFLINE_WINDOW_SAMPLES}"))
    );
    assert_eq!(buf.flush_pause(|_| Some("empty".to_string())), None);

    // Hard cap bounds memory at 15 s.
    for _ in 0..20 {
      buf.accept(&one_sec);
    }
    assert_eq!(buf.samples.len(), OFFLINE_MAX_BUFFER_SAMPLES);

    // Reset clears pending audio and counter.
    buf.reset();
    assert!(buf.samples.is_empty());
    assert_eq!(buf.samples_since_decode, 0);
    assert!(buf.last_text.is_empty());
  }

  #[test]
  fn tinyasr_events_and_passthrough_vad_behave_cleanly() {
    let mut vad = PassThroughVad;
    assert!(vad.accept_chunk(&[0.0; 480]));

    let w = |text: &str, join: bool| tinyasr::Word {
      text: text.to_string(),
      start: 0.0,
      end: 0.1,
      join,
    };
    let mut committed = String::new();
    let mut partial = String::new();
    apply_tinyasr_events(
      vec![tinyasr::Event::Partial {
        open: vec![w("hello", false)],
        tail: vec![w("world", false), w(".", true)],
      }],
      &mut committed,
      &mut partial,
    );
    assert_eq!(
      format_tinyasr_hypothesis(&committed, &partial),
      "hello world."
    );

    apply_tinyasr_events(
      vec![tinyasr::Event::Commit(vec![
        w("hello", false),
        w("world.", false),
      ])],
      &mut committed,
      &mut partial,
    );
    assert_eq!(
      format_tinyasr_hypothesis(&committed, &partial),
      "hello world."
    );
    assert!(partial.is_empty());

    apply_tinyasr_events(
      vec![tinyasr::Event::Replace(vec![
        w("Hello", false),
        w("world.", false),
      ])],
      &mut committed,
      &mut partial,
    );
    assert_eq!(
      format_tinyasr_hypothesis(&committed, &partial),
      "Hello world."
    );
  }
}
