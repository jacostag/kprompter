use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ringbuf::traits::Consumer as _;

use crate::audio::{AudioConsumer, TARGET_SAMPLE_RATE};
use crate::config::SpeechConfig;
use crate::script::{ScriptDocument, extract_hotwords};
use crate::speech::CursorState;
use crate::speech::aligner::{AlignerConfig, AlignmentUpdate, ScriptConstrainedAligner};
use crate::speech::engine::{
  SherpaOnnxRecognizer, SherpaOnnxVad, SpeechEngineError, StreamingAsrBackend, VadBackend,
};
use crate::speech::models::InstalledModelPaths;

const CHUNK_SAMPLES: usize = 480; // 30 ms at 16 kHz mono
const PRE_ROLL_CHUNKS: usize = 7; // ~210 ms pre-roll to avoid onset syllable clipping
const IDLE_WAIT: Duration = Duration::from_millis(10);
const MAX_HOTWORDS: usize = 32;

/// Lock-free atomic seqlock bus publishing [`CursorState`] snapshots to the Wayland render thread.
///
/// `load()` performs zero mutex locks and zero heap allocations so 60–144 Hz frame rendering
/// never stalls on speech inference.
#[derive(Debug)]
pub struct SharedCursorState {
  seq: AtomicU64,
  target_word_index: AtomicUsize,
  speaking_rate_wpm_bits: AtomicU32,
  is_speaking: AtomicBool,
  confidence_bits: AtomicU32,
  timestamp_ms: AtomicU64,
  epoch: AtomicU64,
  is_command_ack: AtomicBool,
}

impl Default for SharedCursorState {
  fn default() -> Self {
    let init = CursorState::default();
    Self {
      seq: AtomicU64::new(0),
      target_word_index: AtomicUsize::new(init.target_word_index),
      speaking_rate_wpm_bits: AtomicU32::new(init.speaking_rate_wpm.to_bits()),
      is_speaking: AtomicBool::new(init.is_speaking),
      confidence_bits: AtomicU32::new(init.confidence.to_bits()),
      timestamp_ms: AtomicU64::new(init.timestamp_ms),
      epoch: AtomicU64::new(0),
      is_command_ack: AtomicBool::new(false),
    }
  }
}

impl SharedCursorState {
  /// Creates a new lock-free snapshot bus initialized to [`CursorState::default`].
  pub fn new() -> Self {
    Self::default()
  }

  fn publish_internal(&self, state: CursorState, epoch: u64, is_command_ack: bool) {
    let mut seq = self.seq.load(Ordering::Relaxed);
    loop {
      if seq & 1 == 1 {
        std::hint::spin_loop();
        seq = self.seq.load(Ordering::Relaxed);
        continue;
      }
      match self.seq.compare_exchange_weak(
        seq,
        seq.wrapping_add(1),
        Ordering::Acquire,
        Ordering::Relaxed,
      ) {
        Ok(_) => break,
        Err(actual) => seq = actual,
      }
    }

    fence(Ordering::Release);
    self
      .target_word_index
      .store(state.target_word_index, Ordering::Relaxed);
    self
      .speaking_rate_wpm_bits
      .store(state.speaking_rate_wpm.to_bits(), Ordering::Relaxed);
    self.is_speaking.store(state.is_speaking, Ordering::Relaxed);
    self
      .confidence_bits
      .store(state.confidence.to_bits(), Ordering::Relaxed);
    self
      .timestamp_ms
      .store(state.timestamp_ms, Ordering::Relaxed);
    self.epoch.store(epoch, Ordering::Relaxed);
    self.is_command_ack.store(is_command_ack, Ordering::Relaxed);
    self.seq.store(seq.wrapping_add(2), Ordering::Release);
  }

  /// Publishes a new [`CursorState`] snapshot atomically across the seqlock.
  pub fn publish(&self, state: CursorState) {
    self.publish_internal(state, 0, false);
  }

  /// Publishes a new [`CursorState`] snapshot tagged with command `epoch`.
  pub fn publish_with_epoch(&self, state: CursorState, epoch: u64) {
    self.publish_internal(state, epoch, false);
  }

  /// Publishes a command acknowledgement [`CursorState`] snapshot tagged with `epoch`.
  pub fn publish_ack_with_epoch(&self, state: CursorState, epoch: u64) {
    self.publish_internal(state, epoch, true);
  }

  /// Loads a coherent `(CursorState, sequence, epoch, is_command_ack)` snapshot without blocking.
  pub fn load_snapshot(&self) -> (CursorState, u64, u64, bool) {
    loop {
      let s1 = self.seq.load(Ordering::Acquire);
      if s1 & 1 == 1 {
        std::hint::spin_loop();
        continue;
      }

      let target_word_index = self.target_word_index.load(Ordering::Relaxed);
      let speaking_rate_wpm = f32::from_bits(self.speaking_rate_wpm_bits.load(Ordering::Relaxed));
      let is_speaking = self.is_speaking.load(Ordering::Relaxed);
      let confidence = f32::from_bits(self.confidence_bits.load(Ordering::Relaxed));
      let timestamp_ms = self.timestamp_ms.load(Ordering::Relaxed);
      let epoch = self.epoch.load(Ordering::Relaxed);
      let is_command_ack = self.is_command_ack.load(Ordering::Relaxed);

      fence(Ordering::Acquire);
      let s2 = self.seq.load(Ordering::Relaxed);
      if s1 == s2 {
        return (
          CursorState {
            target_word_index,
            speaking_rate_wpm,
            is_speaking,
            confidence,
            timestamp_ms,
          },
          s1,
          epoch,
          is_command_ack,
        );
      }
      std::hint::spin_loop();
    }
  }

  /// Loads a coherent `(CursorState, sequence, epoch)` snapshot without blocking.
  pub fn load_with_meta(&self) -> (CursorState, u64, u64) {
    let (state, seq, epoch, _) = self.load_snapshot();
    (state, seq, epoch)
  }

  /// Loads a coherent `(sequence, CursorState)` snapshot without blocking on a mutex or allocating.
  pub fn load_with_seq(&self) -> (u64, CursorState) {
    let (state, seq, _) = self.load_with_meta();
    (seq, state)
  }

  /// Loads a coherent [`CursorState`] snapshot without blocking on a mutex or allocating.
  pub fn load(&self) -> CursorState {
    self.load_with_meta().0
  }
}

/// Control messages sent from the UI/Wayland thread to the background speech worker.
#[derive(Debug, Clone)]
pub enum SpeechCommand {
  UpdateScript {
    doc: ScriptDocument,
    anchor_token_idx: usize,
    epoch: u64,
  },
  ManualJump {
    token_idx: usize,
    epoch: u64,
  },
  Reset {
    epoch: u64,
  },
  SetPaused(bool),
  Shutdown,
}

/// Handle owning the background VAD + streaming ASR + alignment worker thread.
pub struct SpeechWorkerHandle {
  cmd_tx: mpsc::Sender<SpeechCommand>,
  thread: Option<JoinHandle<()>>,
}

impl SpeechWorkerHandle {
  /// Spawns the speech alignment worker using arbitrary [`VadBackend`] and
  /// [`StreamingAsrBackend`] implementations (supporting deterministic headless testing).
  pub fn spawn_with_backends(
    consumer: AudioConsumer,
    vad: Box<dyn VadBackend + Send>,
    asr: Box<dyn StreamingAsrBackend + Send>,
    doc: ScriptDocument,
    anchor_idx: usize,
    shared: Arc<SharedCursorState>,
  ) -> Self {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let thread = thread::Builder::new()
      .name("kprompter-speech".to_string())
      .spawn(move || {
        run_worker_loop(consumer, cmd_rx, vad, asr, doc, anchor_idx, shared);
      })
      .expect("failed to spawn speech worker thread");

    Self {
      cmd_tx,
      thread: Some(thread),
    }
  }

  /// Initializes `sherpa-onnx` Silero VAD + streaming Zipformer ASR and spawns the worker thread.
  pub fn spawn_sherpa(
    consumer: AudioConsumer,
    paths: &InstalledModelPaths,
    cfg: &SpeechConfig,
    doc: ScriptDocument,
    anchor_idx: usize,
    shared: Arc<SharedCursorState>,
  ) -> Result<Self, SpeechEngineError> {
    let vad = SherpaOnnxVad::new(&paths.vad_onnx, cfg)?;
    let hotwords = if cfg.hotwords_enabled {
      extract_hotwords(&doc, MAX_HOTWORDS)
    } else {
      Vec::new()
    };
    let asr = SherpaOnnxRecognizer::new(paths, cfg, &hotwords)?;

    Ok(Self::spawn_with_backends(
      consumer,
      Box::new(vad),
      Box::new(asr),
      doc,
      anchor_idx,
      shared,
    ))
  }

  /// Enqueues a [`SpeechCommand`] to the background worker without blocking.
  pub fn send(&self, cmd: SpeechCommand) {
    let _ = self.cmd_tx.send(cmd);
  }
}

impl Drop for SpeechWorkerHandle {
  fn drop(&mut self) {
    let _ = self.cmd_tx.send(SpeechCommand::Shutdown);
    if let Some(handle) = self.thread.take() {
      let _ = handle.join();
    }
  }
}

struct WorkerState {
  consumer: AudioConsumer,
  vad: Box<dyn VadBackend + Send>,
  asr: Box<dyn StreamingAsrBackend + Send>,
  aligner: ScriptConstrainedAligner,
  shared: Arc<SharedCursorState>,
  start_instant: Instant,
  audio_time_ms: u64,
  pcm_buf: [f32; CHUNK_SAMPLES],
  pcm_len: usize,
  pre_roll: VecDeque<[f32; CHUNK_SAMPLES]>,
  epoch: u64,
  paused: bool,
  is_speaking: bool,
  last_confidence: f32,
  words_scratch: Vec<String>,
}

impl WorkerState {
  fn new(
    consumer: AudioConsumer,
    vad: Box<dyn VadBackend + Send>,
    asr: Box<dyn StreamingAsrBackend + Send>,
    doc: &ScriptDocument,
    anchor_idx: usize,
    shared: Arc<SharedCursorState>,
  ) -> Self {
    let mut aligner = ScriptConstrainedAligner::new(doc, AlignerConfig::default());
    aligner.reset_to_token(anchor_idx);
    let state = Self {
      consumer,
      vad,
      asr,
      aligner,
      shared,
      start_instant: Instant::now(),
      audio_time_ms: 0,
      pcm_buf: [0.0; CHUNK_SAMPLES],
      pcm_len: 0,
      pre_roll: VecDeque::with_capacity(PRE_ROLL_CHUNKS),
      epoch: 0,
      paused: false,
      is_speaking: false,
      last_confidence: 0.0,
      words_scratch: Vec::with_capacity(32),
    };
    state.publish_command_ack(0);
    state
  }

  fn now_ms(&self) -> u64 {
    let wall_ms = self.start_instant.elapsed().as_millis() as u64;
    wall_ms.max(self.audio_time_ms)
  }

  fn current_idle_state(&self, now_ms: u64) -> CursorState {
    CursorState {
      target_word_index: self.aligner.cursor_token_idx(),
      speaking_rate_wpm: self.aligner.speaking_rate_wpm(),
      is_speaking: false,
      confidence: 0.0,
      timestamp_ms: now_ms,
    }
  }

  fn publish_idle(&self, now_ms: u64) {
    self
      .shared
      .publish_with_epoch(self.current_idle_state(now_ms), self.epoch);
  }

  fn publish_command_ack(&self, now_ms: u64) {
    self
      .shared
      .publish_ack_with_epoch(self.current_idle_state(now_ms), self.epoch);
  }

  fn drain_audio_consumer(&mut self) {
    let mut sink = [0.0_f32; 512];
    while self.consumer.pop_slice(&mut sink) > 0 {}
  }

  fn reset_pipeline(&mut self) {
    self.vad.reset();
    self.asr.reset();
    self.pcm_len = 0;
    self.pre_roll.clear();
    self.is_speaking = false;
    self.last_confidence = 0.0;
  }

  fn handle_command(&mut self, cmd: SpeechCommand) -> bool {
    match cmd {
      SpeechCommand::UpdateScript {
        doc,
        anchor_token_idx,
        epoch,
      } => {
        self.drain_audio_consumer();
        self.reset_pipeline();
        self.epoch = epoch;
        self.aligner.update_script(&doc, anchor_token_idx);
        self.publish_command_ack(self.now_ms());
        false
      }
      SpeechCommand::ManualJump { token_idx, epoch } => {
        self.drain_audio_consumer();
        self.reset_pipeline();
        self.epoch = epoch;
        self.aligner.reset_to_token(token_idx);
        self.publish_command_ack(self.now_ms());
        false
      }
      SpeechCommand::Reset { epoch } => {
        self.drain_audio_consumer();
        self.reset_pipeline();
        self.epoch = epoch;
        self.aligner.reset_to_token(0);
        self.publish_command_ack(self.now_ms());
        false
      }
      SpeechCommand::SetPaused(paused) => {
        if self.paused != paused {
          self.drain_audio_consumer();
          self.reset_pipeline();
          self.paused = paused;
          self.publish_command_ack(self.now_ms());
        }
        false
      }
      SpeechCommand::Shutdown => true,
    }
  }

  fn drain_commands(&mut self, cmd_rx: &mpsc::Receiver<SpeechCommand>) -> bool {
    loop {
      match cmd_rx.try_recv() {
        Ok(cmd) => {
          if self.handle_command(cmd) {
            return true;
          }
        }
        Err(TryRecvError::Empty) => return false,
        Err(TryRecvError::Disconnected) => return true,
      }
    }
  }

  fn align_partial_text(&mut self, text: &str, now_ms: u64) -> Option<AlignmentUpdate> {
    self.words_scratch.clear();
    self
      .words_scratch
      .extend(text.split_whitespace().map(str::to_string));
    if self.words_scratch.is_empty() {
      return None;
    }
    Some(
      self
        .aligner
        .ingest_partial_words(&self.words_scratch, now_ms),
    )
  }

  fn process_chunk(&mut self) {
    for sample in &mut self.pcm_buf {
      if !sample.is_finite() {
        *sample = 0.0;
      }
    }
    self.pcm_len = 0;
    self.audio_time_ms = self
      .audio_time_ms
      .saturating_add((CHUNK_SAMPLES as u64 * 1000) / u64::from(TARGET_SAMPLE_RATE));
    let now_ms = self.now_ms();

    let chunk_speaking = self.vad.accept_chunk(&self.pcm_buf);
    if chunk_speaking {
      if !self.is_speaking {
        while let Some(pre_chunk) = self.pre_roll.pop_front() {
          self
            .asr
            .accept_waveform(TARGET_SAMPLE_RATE as i32, &pre_chunk);
        }
      }
      self
        .asr
        .accept_waveform(TARGET_SAMPLE_RATE as i32, &self.pcm_buf);

      let mut published = false;
      if let Some(partial) = self.asr.poll_partial_text()
        && let Some(update) = self.align_partial_text(&partial, now_ms)
        && update.matched
      {
        self.last_confidence = update.confidence;
        self.shared.publish_with_epoch(
          CursorState {
            target_word_index: update.cursor_token_idx,
            speaking_rate_wpm: update.speaking_rate_wpm,
            is_speaking: true,
            confidence: update.confidence,
            timestamp_ms: now_ms,
          },
          self.epoch,
        );
        published = true;
      }

      if !published && !self.is_speaking {
        self.shared.publish_with_epoch(
          CursorState {
            target_word_index: self.aligner.cursor_token_idx(),
            speaking_rate_wpm: self.aligner.speaking_rate_wpm(),
            is_speaking: true,
            confidence: self.last_confidence,
            timestamp_ms: now_ms,
          },
          self.epoch,
        );
      }
      self.is_speaking = true;
    } else {
      if self.is_speaking {
        if let Some(final_text) = self.asr.on_speech_pause() {
          let _ = self.align_partial_text(&final_text, now_ms);
        }
        self.last_confidence = 0.0;
        self.publish_idle(now_ms);
      }
      if self.pre_roll.len() >= PRE_ROLL_CHUNKS {
        self.pre_roll.pop_front();
      }
      self.pre_roll.push_back(self.pcm_buf);
      self.is_speaking = false;
    }
  }
}

fn run_worker_loop(
  consumer: AudioConsumer,
  cmd_rx: mpsc::Receiver<SpeechCommand>,
  vad: Box<dyn VadBackend + Send>,
  asr: Box<dyn StreamingAsrBackend + Send>,
  doc: ScriptDocument,
  anchor_idx: usize,
  shared: Arc<SharedCursorState>,
) {
  let mut state = WorkerState::new(consumer, vad, asr, &doc, anchor_idx, shared);

  loop {
    if state.drain_commands(&cmd_rx) {
      break;
    }

    if state.paused {
      state.drain_audio_consumer();
      match cmd_rx.recv_timeout(IDLE_WAIT) {
        Ok(cmd) => {
          if state.handle_command(cmd) {
            break;
          }
        }
        Err(RecvTimeoutError::Timeout) => {}
        Err(RecvTimeoutError::Disconnected) => break,
      }
      continue;
    }

    let read = state
      .consumer
      .pop_slice(&mut state.pcm_buf[state.pcm_len..CHUNK_SAMPLES]);
    state.pcm_len += read;

    if state.pcm_len < CHUNK_SAMPLES {
      match cmd_rx.recv_timeout(IDLE_WAIT) {
        Ok(cmd) => {
          if state.handle_command(cmd) {
            break;
          }
        }
        Err(RecvTimeoutError::Timeout) => {}
        Err(RecvTimeoutError::Disconnected) => break,
      }
      continue;
    }

    state.process_chunk();
  }
}
