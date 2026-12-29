pub mod aligner;
pub mod engine;
pub mod models;
pub mod worker;

pub use aligner::{AlignerConfig, AlignmentUpdate, RecoveryKind, ScriptConstrainedAligner};
pub use engine::{
  PassThroughVad, SherpaOnnxOfflineRecognizer, SherpaOnnxRecognizer, SherpaOnnxVad,
  SpeechEngineError, StreamingAsrBackend, TinyAsrBackend, VadBackend, create_asr_backend,
  create_vad_backend,
};
pub use models::{
  AsrArchitecture, AsrModelFiles, DownloadProgress, DownloadStage, InstalledModelPaths, ModelError,
  ModelKind, ModelManager, ModelSpec, sha256_hex, validate_download_url,
};
pub use worker::{SharedCursorState, SpeechCommand, SpeechWorkerHandle};

/// Snapshot of the speech-aligned reading position and pacing published for playback kinematics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorState {
  pub target_word_index: usize,
  pub speaking_rate_wpm: f32,
  pub is_speaking: bool,
  pub confidence: f32,
  pub timestamp_ms: u64,
}

impl Default for CursorState {
  fn default() -> Self {
    Self {
      target_word_index: 0,
      speaking_rate_wpm: 140.0,
      is_speaking: false,
      confidence: 0.0,
      timestamp_ms: 0,
    }
  }
}
