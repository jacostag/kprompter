use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use kprompter::audio::{
  AudioCaptureHandle, AudioDeviceInfo, AudioError, MonoResampler, TARGET_SAMPLE_RATE, VuLevels,
  VuMeterAtomic, compute_rms_peak, create_audio_ring, push_samples_nonblocking,
};
use ringbuf::traits::Consumer as _;

#[test]
fn resampler_downmixes_48khz_stereo_to_16khz_mono_without_allocation() {
  let mut resampler = MonoResampler::new(48_000, 2, TARGET_SAMPLE_RATE);
  let mut stereo_48k = Vec::with_capacity(480 * 2);
  for i in 0..480 {
    let sample = (i as f32 * 0.02).sin();
    stereo_48k.push(sample);
    stereo_48k.push(sample);
  }
  let mut out = Vec::with_capacity(200);
  resampler.process_interleaved(&stereo_48k, |s| out.push(s));
  assert!(
    (out.len() as i32 - 160).abs() <= 2,
    "48kHz->16kHz 10ms should yield ~160 samples, got {}",
    out.len()
  );

  // Verify L/R averaging and fixed-slice output without heap allocations.
  let mut downmix = MonoResampler::new(48_000, 2, TARGET_SAMPLE_RATE);
  let asymmetric = [
    0.8_f32, -0.2, 0.8, -0.2, 0.8, -0.2, 0.8, -0.2, 0.8, -0.2, 0.8, -0.2,
  ];
  let mut fixed = [0.0_f32; 8];
  let written = downmix.process_interleaved_into_slice(&asymmetric, &mut fixed);
  assert_eq!(written, 2);
  for &s in &fixed[..written] {
    assert!(
      (s - 0.3).abs() < 1e-5,
      "expected (0.8 + -0.2)/2 = 0.3, got {s}"
    );
  }
}

#[test]
fn resampler_16khz_mono_passthrough_preserves_samples_exactly() {
  let mut resampler = MonoResampler::new(16_000, 1, TARGET_SAMPLE_RATE);
  let input = [0.1_f32, -0.25, 0.75, -0.9, 0.0, 0.42];
  let mut out = Vec::new();
  resampler.process_interleaved(&input, |s| out.push(s));
  assert_eq!(out.as_slice(), &input);

  // Multi-channel at 16 kHz still downmixes cleanly without resampling distortion.
  let mut stereo_16k = MonoResampler::new(16_000, 2, TARGET_SAMPLE_RATE);
  let mut mono_out = Vec::new();
  stereo_16k.process_interleaved(&[0.8_f32, 0.2, -0.6, 0.2], |s| mono_out.push(s));
  assert_eq!(mono_out.len(), 2);
  assert!((mono_out[0] - 0.5).abs() < 1e-6);
  assert!((mono_out[1] - (-0.2)).abs() < 1e-6);
}

#[test]
fn resampler_streams_44100_across_chunk_boundaries_and_reconfigures_cleanly() {
  let mut resampler = MonoResampler::new(44_100, 2, TARGET_SAMPLE_RATE);
  let mut total_out = 0usize;
  let mut chunk = Vec::with_capacity(441 * 2);
  for chunk_idx in 0..10 {
    chunk.clear();
    for frame in 0..441 {
      let idx = chunk_idx * 441 + frame;
      let s = (idx as f32 * 0.01).sin();
      chunk.push(s);
      chunk.push(s);
    }
    resampler.process_interleaved(&chunk, |s| {
      assert!(s.is_finite());
      total_out += 1;
    });
  }
  assert!(
    (total_out as i32 - 1600).abs() <= 2,
    "100ms at 44.1kHz -> 16kHz should yield ~1600 samples, got {total_out}"
  );

  // Reconfiguring from 44.1kHz stereo to 16kHz mono clears prior phase/prev state cleanly.
  resampler.reconfigure(16_000, 1, TARGET_SAMPLE_RATE);
  let mut after = Vec::new();
  resampler.process_interleaved(&[0.25_f32, -0.75], |s| after.push(s));
  assert_eq!(after, vec![0.25_f32, -0.75]);
}

#[test]
fn resampler_handles_f32_le_bytes_into_ring_upsampling_and_non_finite_samples() {
  // 48kHz stereo LE bytes -> 16kHz mono via byte-stream decoder + ringbuf helper.
  let mut le_bytes = Vec::new();
  for _ in 0..6 {
    le_bytes.extend_from_slice(&0.6_f32.to_le_bytes());
    le_bytes.extend_from_slice(&0.2_f32.to_le_bytes());
  }
  let mut byte_resampler = MonoResampler::new(48_000, 2, TARGET_SAMPLE_RATE);
  let mut byte_out = Vec::new();
  byte_resampler.process_interleaved_f32_le(&le_bytes, |s| byte_out.push(s));
  assert_eq!(byte_out.len(), 2);
  for &s in &byte_out {
    assert!((s - 0.4).abs() < 1e-5);
  }

  // Direct ring push + upsampling 8kHz -> 16kHz.
  let (mut prod, mut cons) = create_audio_ring(64);
  let mut up_resampler = MonoResampler::new(8_000, 1, TARGET_SAMPLE_RATE);
  let pushed = up_resampler.process_interleaved_into_ring(&[0.0_f32, 1.0, 0.0], &mut prod);
  assert_eq!(pushed, 5);
  let mut popped = [0.0_f32; 8];
  let n = cons.pop_slice(&mut popped);
  assert_eq!(n, 5);
  assert!((popped[0] - 0.0).abs() < 1e-6);
  assert!((popped[1] - 0.5).abs() < 1e-6);
  assert!((popped[2] - 1.0).abs() < 1e-6);
  assert!((popped[3] - 0.5).abs() < 1e-6);
  assert!((popped[4] - 0.0).abs() < 1e-6);

  // Non-finite samples sanitize cleanly to 0.0 in VU meter and resampler.
  let (rms, peak) = compute_rms_peak(&[f32::NAN, f32::INFINITY, -0.5, 0.5]);
  assert!((peak - 0.5).abs() < 1e-5);
  assert!((rms - 0.3535).abs() < 1e-3);
  let vu = VuMeterAtomic::new();
  vu.store(f32::NAN, f32::NEG_INFINITY);
  assert_eq!(
    vu.load(),
    VuLevels {
      rms: 0.0,
      peak: 0.0
    }
  );
}

#[test]
fn vu_meter_atomic_tracks_rms_and_peak_and_spsc_drops_cleanly_on_overrun() {
  let vu = VuMeterAtomic::new();
  assert_eq!(
    vu.load(),
    VuLevels {
      rms: 0.0,
      peak: 0.0
    }
  );

  let (rms, peak) = compute_rms_peak(&[0.0, 0.5, -0.5, 0.0]);
  vu.store(rms, peak);
  let read = vu.load();
  assert!((read.peak - 0.5).abs() < 1e-4);
  assert!((read.rms - 0.3535).abs() < 1e-3);
  assert_eq!(compute_rms_peak(&[]), (0.0, 0.0));

  let (mut prod, mut cons) = create_audio_ring(64);
  let mut input = [0.0_f32; 100];
  for (i, sample) in input.iter_mut().enumerate() {
    *sample = i as f32 * 0.01;
  }
  let pushed = push_samples_nonblocking(&mut prod, &input);
  assert_eq!(pushed, 64);
  // Ring buffer is full; additional push drops excess cleanly without blocking.
  assert_eq!(push_samples_nonblocking(&mut prod, &[0.99; 8]), 0);

  let mut drained = [0.0_f32; 64];
  assert_eq!(cons.pop_slice(&mut drained), 64);
  assert!((drained[0] - 0.0).abs() < 1e-6);
  assert!((drained[63] - 0.63).abs() < 1e-6);
}

#[test]
fn spsc_ring_transfers_samples_lock_free_across_threads() {
  let (mut prod, mut cons) = create_audio_ring(1024);
  let total = 16_000usize;

  let producer_thread = std::thread::spawn(move || {
    let mut sent = 0usize;
    let mut batch = [0.0_f32; 160];
    while sent < total {
      let remaining = (total - sent).min(batch.len());
      for (i, slot) in batch[..remaining].iter_mut().enumerate() {
        *slot = (sent + i) as f32;
      }
      let pushed = push_samples_nonblocking(&mut prod, &batch[..remaining]);
      sent += pushed;
      if pushed == 0 {
        std::thread::yield_now();
      }
    }
  });

  let mut received = Vec::with_capacity(total);
  let mut scratch = [0.0_f32; 256];
  while received.len() < total {
    let n = cons.pop_slice(&mut scratch);
    if n == 0 {
      std::thread::yield_now();
      continue;
    }
    received.extend_from_slice(&scratch[..n]);
  }
  producer_thread.join().unwrap();

  assert_eq!(received.len(), total);
  for (idx, &val) in received.iter().enumerate() {
    assert!((val - idx as f32).abs() < 1e-3, "mismatch at {idx}: {val}");
  }
}

#[test]
fn pipewire_unavailable_is_handled_gracefully_without_panicking() {
  // Public AudioDeviceInfo shape check.
  let sample_dev = AudioDeviceInfo {
    node_name: "alsa_input.test".to_string(),
    description: "Test Mic".to_string(),
    is_default: true,
  };
  assert!(sample_dev.is_default);

  // Listing sources must never panic even when PipeWire daemon is unavailable.
  let sources = AudioCaptureHandle::list_audio_sources();
  for src in &sources {
    assert!(!src.node_name.is_empty());
  }

  let muted = Arc::new(AtomicBool::new(false));
  let vu = Arc::new(VuMeterAtomic::new());
  match AudioCaptureHandle::start(None, Arc::clone(&muted), Arc::clone(&vu), 16_000) {
    Ok((handle, _consumer)) => {
      handle.set_muted(true);
      assert!(muted.load(std::sync::atomic::Ordering::Relaxed));
      handle.set_muted(false);
      handle.stop();
    }
    Err(err) => {
      assert!(
        matches!(err, AudioError::PipeWireUnavailable(_)),
        "expected PipeWireUnavailable when daemon is missing, got: {err:?}"
      );
    }
  }
}
