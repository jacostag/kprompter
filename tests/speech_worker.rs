use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kprompter::audio::{create_audio_ring, push_samples_nonblocking};
use kprompter::config::SpeechConfig;
use kprompter::script::parse_markdown;
use kprompter::speech::models::InstalledModelPaths;
use kprompter::speech::{
  CursorState, SharedCursorState, SherpaOnnxRecognizer, SherpaOnnxVad, SpeechCommand,
  SpeechEngineError, SpeechWorkerHandle, StreamingAsrBackend, VadBackend,
};

struct FakeVad {
  pattern: VecDeque<bool>,
  default_after: bool,
  chunks_seen: Arc<AtomicUsize>,
  reset_count: Arc<AtomicUsize>,
}

impl FakeVad {
  fn speaking_then_silent(speaking_chunks: usize) -> Self {
    Self {
      pattern: VecDeque::from(vec![true; speaking_chunks]),
      default_after: false,
      chunks_seen: Arc::new(AtomicUsize::new(0)),
      reset_count: Arc::new(AtomicUsize::new(0)),
    }
  }

  fn from_sequence(pattern: Vec<bool>, default_after: bool) -> Self {
    Self {
      pattern: VecDeque::from(pattern),
      default_after,
      chunks_seen: Arc::new(AtomicUsize::new(0)),
      reset_count: Arc::new(AtomicUsize::new(0)),
    }
  }

  fn with_counters(mut self, chunks_seen: Arc<AtomicUsize>, reset_count: Arc<AtomicUsize>) -> Self {
    self.chunks_seen = chunks_seen;
    self.reset_count = reset_count;
    self
  }
}

impl VadBackend for FakeVad {
  fn accept_chunk(&mut self, pcm_16k: &[f32]) -> bool {
    assert!(!pcm_16k.is_empty());
    self.chunks_seen.fetch_add(1, Ordering::Relaxed);
    self.pattern.pop_front().unwrap_or(self.default_after)
  }

  fn reset(&mut self) {
    self.reset_count.fetch_add(1, Ordering::Relaxed);
  }
}

struct FakeAsr {
  emissions: VecDeque<Option<String>>,
  on_reset_emissions: Option<VecDeque<Option<String>>>,
  samples_seen: Arc<AtomicUsize>,
  reset_count: Arc<AtomicUsize>,
}

impl FakeAsr {
  fn emitting(partials: &[&str]) -> Self {
    Self {
      emissions: partials.iter().map(|s| Some((*s).to_string())).collect(),
      on_reset_emissions: None,
      samples_seen: Arc::new(AtomicUsize::new(0)),
      reset_count: Arc::new(AtomicUsize::new(0)),
    }
  }

  fn from_steps(steps: Vec<Option<&str>>) -> Self {
    Self {
      emissions: steps
        .into_iter()
        .map(|opt| opt.map(str::to_string))
        .collect(),
      on_reset_emissions: None,
      samples_seen: Arc::new(AtomicUsize::new(0)),
      reset_count: Arc::new(AtomicUsize::new(0)),
    }
  }

  fn with_post_reset_partials(mut self, partials: &[&str]) -> Self {
    self.on_reset_emissions = Some(partials.iter().map(|s| Some((*s).to_string())).collect());
    self
  }

  fn with_counters(
    mut self,
    samples_seen: Arc<AtomicUsize>,
    reset_count: Arc<AtomicUsize>,
  ) -> Self {
    self.samples_seen = samples_seen;
    self.reset_count = reset_count;
    self
  }
}

impl StreamingAsrBackend for FakeAsr {
  fn accept_waveform(&mut self, sample_rate: i32, samples: &[f32]) {
    assert_eq!(sample_rate, 16_000);
    self
      .samples_seen
      .fetch_add(samples.len(), Ordering::Relaxed);
  }

  fn poll_partial_text(&mut self) -> Option<String> {
    self.emissions.pop_front().flatten()
  }

  fn reset(&mut self) {
    self.reset_count.fetch_add(1, Ordering::Relaxed);
    if let Some(next) = self.on_reset_emissions.take() {
      self.emissions = next;
    }
  }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
  let start = Instant::now();
  while start.elapsed() < timeout {
    if pred() {
      return true;
    }
    std::thread::sleep(Duration::from_millis(5));
  }
  pred()
}

#[test]
fn shared_cursor_state_publishes_and_loads_consistently() {
  let bus = SharedCursorState::new();
  assert_eq!(bus.load(), CursorState::default());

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
  assert!((loaded.confidence - 0.92).abs() < 1e-4);
  assert_eq!(loaded.timestamp_ms, 12345);
}

#[test]
fn shared_cursor_state_remains_coherent_under_concurrent_writers_and_readers() {
  let bus = Arc::new(SharedCursorState::new());
  let stop = Arc::new(AtomicBool::new(false));

  let writer_a = {
    let bus = Arc::clone(&bus);
    std::thread::spawn(move || {
      for i in 1..=2_000usize {
        bus.publish(CursorState {
          target_word_index: i,
          speaking_rate_wpm: 100.0 + (i % 100) as f32,
          is_speaking: i.is_multiple_of(2),
          confidence: (i % 10) as f32 * 0.1,
          timestamp_ms: (i as u64) * 30,
        });
      }
    })
  };

  let writer_b = {
    let bus = Arc::clone(&bus);
    std::thread::spawn(move || {
      for i in 2_001..=4_000usize {
        bus.publish(CursorState {
          target_word_index: i,
          speaking_rate_wpm: 100.0 + (i % 100) as f32,
          is_speaking: i.is_multiple_of(2),
          confidence: (i % 10) as f32 * 0.1,
          timestamp_ms: (i as u64) * 30,
        });
      }
    })
  };

  let reader = {
    let bus = Arc::clone(&bus);
    let stop = Arc::clone(&stop);
    std::thread::spawn(move || {
      let mut reads = 0usize;
      while !stop.load(Ordering::Relaxed) || reads < 500 {
        let s = bus.load();
        if s.target_word_index > 0 {
          let i = s.target_word_index;
          assert_eq!(s.timestamp_ms, (i as u64) * 30, "torn timestamp: {s:?}");
          assert_eq!(
            s.is_speaking,
            i.is_multiple_of(2),
            "torn is_speaking: {s:?}"
          );
          assert!(
            (s.speaking_rate_wpm - (100.0 + (i % 100) as f32)).abs() < 1e-5,
            "torn wpm: {s:?}"
          );
          assert!(
            (s.confidence - (i % 10) as f32 * 0.1).abs() < 1e-5,
            "torn confidence: {s:?}"
          );
        }
        reads += 1;
      }
    })
  };

  writer_a.join().unwrap();
  writer_b.join().unwrap();
  stop.store(true, Ordering::Relaxed);
  reader.join().unwrap();
}

#[test]
fn speech_worker_advances_cursor_on_fake_asr_drops_on_silence_and_honors_manual_jump() {
  let doc = parse_markdown(
    "Hello world this is a real time voice synced teleprompter test.",
    false,
  );
  let (mut prod, cons) = create_audio_ring(16_000);
  let bus = Arc::new(SharedCursorState::new());
  let vad_chunks = Arc::new(AtomicUsize::new(0));
  let vad_resets = Arc::new(AtomicUsize::new(0));
  let asr_samples = Arc::new(AtomicUsize::new(0));
  let asr_resets = Arc::new(AtomicUsize::new(0));

  let worker = SpeechWorkerHandle::spawn_with_backends(
    cons,
    Box::new(
      FakeVad::speaking_then_silent(3)
        .with_counters(Arc::clone(&vad_chunks), Arc::clone(&vad_resets)),
    ),
    Box::new(
      FakeAsr::emitting(&["hello world this is"])
        .with_counters(Arc::clone(&asr_samples), Arc::clone(&asr_resets)),
    ),
    doc,
    0,
    Arc::clone(&bus),
  );

  // Push 3 speaking chunks of 30ms (480 samples each).
  for _ in 0..3 {
    assert_eq!(push_samples_nonblocking(&mut prod, &[0.1_f32; 480]), 480);
  }
  assert!(
    wait_until(Duration::from_secs(1), || {
      let s = bus.load();
      s.target_word_index >= 3 && s.is_speaking
    }),
    "expected cursor >= 3 and is_speaking == true, got {:?}",
    bus.load()
  );

  // Push a 4th silent chunk; VAD drops to silence and ASR must not receive silent audio.
  assert_eq!(push_samples_nonblocking(&mut prod, &[0.0_f32; 480]), 480);
  assert!(
    wait_until(Duration::from_secs(1), || {
      vad_chunks.load(Ordering::Relaxed) >= 4 && !bus.load().is_speaking
    }),
    "expected is_speaking to drop to false on silence, got {:?}",
    bus.load()
  );
  let s1 = bus.load();
  assert!(
    s1.target_word_index >= 3,
    "expected cursor >= 3, got {}",
    s1.target_word_index
  );
  assert!(!s1.is_speaking);
  assert_eq!(asr_samples.load(Ordering::Relaxed), 3 * 480);

  // Manual jump resets aligner, VAD, & ASR stream cleanly and publishes jumped index.
  worker.send(SpeechCommand::ManualJump { token_idx: 0 });
  assert!(
    wait_until(Duration::from_secs(1), || {
      bus.load().target_word_index == 0 && asr_resets.load(Ordering::Relaxed) >= 1
    }),
    "expected manual jump to reset cursor to 0, got {:?}",
    bus.load()
  );
  assert_eq!(bus.load().target_word_index, 0);
  assert!(vad_resets.load(Ordering::Relaxed) >= 1);
  assert!(asr_resets.load(Ordering::Relaxed) >= 1);

  worker.send(SpeechCommand::Shutdown);
  drop(worker);
}

#[test]
fn speech_worker_handles_subchunk_buffering_update_script_and_reset() {
  let doc_a = parse_markdown("Alpha bravo charlie delta echo foxtrot.", false);
  let doc_b = parse_markdown("Uniform victor whiskey xray yankee zulu.", false);
  let (mut prod, cons) = create_audio_ring(16_000);
  let bus = Arc::new(SharedCursorState::new());
  let vad_chunks = Arc::new(AtomicUsize::new(0));
  let vad_resets = Arc::new(AtomicUsize::new(0));
  let asr_resets = Arc::new(AtomicUsize::new(0));

  let worker = SpeechWorkerHandle::spawn_with_backends(
    cons,
    Box::new(
      FakeVad::from_sequence(vec![true; 8], false)
        .with_counters(Arc::clone(&vad_chunks), Arc::clone(&vad_resets)),
    ),
    Box::new(
      FakeAsr::from_steps(vec![Some("alpha bravo charlie")])
        .with_post_reset_partials(&["whiskey xray"])
        .with_counters(Arc::new(AtomicUsize::new(0)), Arc::clone(&asr_resets)),
    ),
    doc_a,
    1,
    Arc::clone(&bus),
  );

  // Initial anchor token index is published immediately.
  assert!(
    wait_until(Duration::from_secs(1), || bus.load().target_word_index == 1),
    "expected initial anchor token 1, got {:?}",
    bus.load()
  );

  // Feed 240 + 240 samples = one 480-sample (30ms) chunk.
  assert_eq!(push_samples_nonblocking(&mut prod, &[0.2_f32; 240]), 240);
  std::thread::sleep(Duration::from_millis(25));
  assert_eq!(vad_chunks.load(Ordering::Relaxed), 0);
  assert_eq!(push_samples_nonblocking(&mut prod, &[0.2_f32; 240]), 240);
  assert!(
    wait_until(Duration::from_secs(1), || bus.load().target_word_index >= 2),
    "expected cursor >= 2 after combined 480 samples, got {:?}",
    bus.load()
  );

  // UpdateScript resets VAD/ASR and re-anchors on the new script.
  worker.send(SpeechCommand::UpdateScript {
    doc: doc_b.clone(),
    anchor_token_idx: 1,
  });
  assert!(
    wait_until(Duration::from_secs(1), || {
      asr_resets.load(Ordering::Relaxed) >= 1 && bus.load().target_word_index == 1
    }),
    "expected UpdateScript anchor at 1, got {:?}",
    bus.load()
  );

  // Subsequent speech aligns against doc_b ("whiskey xray" -> token 3: "xray").
  assert_eq!(push_samples_nonblocking(&mut prod, &[0.2_f32; 480]), 480);
  assert!(
    wait_until(Duration::from_secs(1), || bus.load().target_word_index == 3),
    "expected cursor at token 3 ('xray') in doc_b, got {:?}",
    bus.load()
  );

  // Reset returns cursor to 0 and resets backends cleanly.
  let resets_before = asr_resets.load(Ordering::Relaxed);
  worker.send(SpeechCommand::Reset);
  assert!(
    wait_until(Duration::from_secs(1), || {
      asr_resets.load(Ordering::Relaxed) > resets_before && bus.load().target_word_index == 0
    }),
    "expected Reset to move cursor to 0, got {:?}",
    bus.load()
  );
  assert!(!bus.load().is_speaking);
  drop(worker);
}

#[test]
fn sherpa_engine_rejects_missing_model_paths_cleanly() {
  let cfg = SpeechConfig::default();
  let missing = PathBuf::from("/nonexistent/kprompter/models");

  let vad_err = match SherpaOnnxVad::new(&missing.join("silero_vad.onnx"), &cfg) {
    Ok(_) => panic!("expected error for missing VAD model"),
    Err(err) => err,
  };
  assert!(matches!(vad_err, SpeechEngineError::InvalidConfig(_)));

  let paths = InstalledModelPaths {
    vad_onnx: missing.join("silero_vad.onnx"),
    encoder_onnx: missing.join("encoder.onnx"),
    decoder_onnx: missing.join("decoder.onnx"),
    joiner_onnx: missing.join("joiner.onnx"),
    tokens_txt: missing.join("tokens.txt"),
  };

  let asr_err = match SherpaOnnxRecognizer::new(&paths, &cfg, &["Kprompter".to_string()]) {
    Ok(_) => panic!("expected error for missing ASR model"),
    Err(err) => err,
  };
  assert!(matches!(asr_err, SpeechEngineError::InvalidConfig(_)));

  let (_prod, cons) = create_audio_ring(1024);
  let bus = Arc::new(SharedCursorState::new());
  let doc = parse_markdown("Hello world.", false);
  let spawn_err = match SpeechWorkerHandle::spawn_sherpa(cons, &paths, &cfg, doc, 0, bus) {
    Ok(_) => panic!("expected spawn_sherpa error for missing models"),
    Err(err) => err,
  };
  assert!(matches!(spawn_err, SpeechEngineError::InvalidConfig(_)));
}
