pub mod capture;

use std::sync::atomic::{AtomicU32, Ordering};

pub use capture::{AudioCaptureHandle, AudioError};
use ringbuf::traits::{Producer as _, Split as _};

/// Target mono sample rate required by Silero VAD and streaming Zipformer ASR.
pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Metadata for an available PipeWire audio input source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceInfo {
  pub node_name: String,
  pub description: String,
  pub is_default: bool,
}

/// Snapshot of real-time RMS and peak audio levels in linear `[0.0, 1.0+]` amplitude.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VuLevels {
  pub rms: f32,
  pub peak: f32,
}

/// Lock-free atomic bridge publishing RMS and peak VU levels from the PipeWire RT thread.
#[derive(Debug, Default)]
pub struct VuMeterAtomic {
  rms_bits: AtomicU32,
  peak_bits: AtomicU32,
}

impl VuMeterAtomic {
  /// Creates a zeroed atomic VU meter.
  pub fn new() -> Self {
    Self::default()
  }

  /// Stores the latest RMS and peak levels using lock-free `AtomicU32` bit-packing.
  pub fn store(&self, rms: f32, peak: f32) {
    let clean_rms = if rms.is_finite() { rms.max(0.0) } else { 0.0 };
    let clean_peak = if peak.is_finite() { peak.max(0.0) } else { 0.0 };
    self.rms_bits.store(clean_rms.to_bits(), Ordering::Relaxed);
    self
      .peak_bits
      .store(clean_peak.to_bits(), Ordering::Relaxed);
  }

  /// Loads the most recently published RMS and peak levels without blocking.
  pub fn load(&self) -> VuLevels {
    VuLevels {
      rms: f32::from_bits(self.rms_bits.load(Ordering::Relaxed)),
      peak: f32::from_bits(self.peak_bits.load(Ordering::Relaxed)),
    }
  }
}

/// Computes `(rms, peak)` amplitude for a slice of mono or interleaved `f32` PCM samples.
pub fn compute_rms_peak(samples: &[f32]) -> (f32, f32) {
  if samples.is_empty() {
    return (0.0, 0.0);
  }

  let mut sum_sq = 0.0_f64;
  let mut peak = 0.0_f32;
  for &sample in samples {
    let s = sanitize_sample(sample);
    sum_sq += (s as f64) * (s as f64);
    peak = peak.max(s.abs());
  }

  let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
  (rms, peak)
}

/// Lock-free SPSC producer endpoint for 16 kHz mono `f32` audio samples.
pub type AudioProducer = ringbuf::HeapProd<f32>;

/// Lock-free SPSC consumer endpoint for 16 kHz mono `f32` audio samples.
pub type AudioConsumer = ringbuf::HeapCons<f32>;

/// Creates a bounded lock-free SPSC ring buffer holding up to `capacity_samples` `f32` samples.
pub fn create_audio_ring(capacity_samples: usize) -> (AudioProducer, AudioConsumer) {
  ringbuf::HeapRb::<f32>::new(capacity_samples.max(1)).split()
}

/// Pushes as many samples as fit into the SPSC ring buffer without blocking or allocating,
/// cleanly dropping any excess samples if the consumer falls behind.
pub fn push_samples_nonblocking(prod: &mut AudioProducer, samples: &[f32]) -> usize {
  prod.push_slice(samples)
}

/// Zero-allocation streaming multi-channel downmixer and linear resampler.
#[derive(Debug, Clone)]
pub struct MonoResampler {
  src_rate: u32,
  dst_rate: u32,
  channels: u32,
  phase: f64,
  prev_mono: f32,
  has_prev: bool,
}

impl MonoResampler {
  /// Creates a new streaming resampler from `(src_rate, channels)` to `dst_rate`.
  pub fn new(src_rate: u32, channels: u32, dst_rate: u32) -> Self {
    Self {
      src_rate,
      dst_rate,
      channels,
      phase: 0.0,
      prev_mono: 0.0,
      has_prev: false,
    }
  }

  /// Clears streaming interpolation state so subsequent input starts cleanly.
  pub fn reset(&mut self) {
    self.phase = 0.0;
    self.prev_mono = 0.0;
    self.has_prev = false;
  }

  /// Updates the source/destination format, resetting state if the format changed.
  pub fn reconfigure(&mut self, src_rate: u32, channels: u32, dst_rate: u32) {
    if (self.src_rate, self.channels, self.dst_rate) != (src_rate, channels, dst_rate) {
      self.src_rate = src_rate;
      self.channels = channels;
      self.dst_rate = dst_rate;
      self.reset();
    }
  }

  /// Returns the configured source sample rate in Hz.
  pub fn src_rate(&self) -> u32 {
    self.src_rate
  }

  /// Returns the configured destination sample rate in Hz.
  pub fn dst_rate(&self) -> u32 {
    self.dst_rate
  }

  /// Returns the configured interleaved source channel count.
  pub fn channels(&self) -> u32 {
    self.channels
  }

  /// Downmixes and resamples interleaved `f32` PCM frames, invoking `on_sample` per output sample
  /// without allocating on the heap.
  pub fn process_interleaved<F>(&mut self, interleaved: &[f32], mut on_sample: F) -> usize
  where
    F: FnMut(f32),
  {
    if self.src_rate == 0 || self.dst_rate == 0 || self.channels == 0 {
      return 0;
    }

    let ch = self.channels as usize;
    let mut emitted = 0usize;
    for frame in interleaved.chunks_exact(ch) {
      let mono = downmix_frame_f32(frame);
      emitted += self.push_mono_frame(mono, &mut on_sample);
    }
    emitted
  }

  /// Downmixes and resamples interleaved little-endian `f32` PCM bytes without alignment UB or
  /// heap allocation.
  pub fn process_interleaved_f32_le<F>(&mut self, bytes: &[u8], mut on_sample: F) -> usize
  where
    F: FnMut(f32),
  {
    if self.src_rate == 0 || self.dst_rate == 0 || self.channels == 0 {
      return 0;
    }

    let frame_bytes = (self.channels as usize).saturating_mul(std::mem::size_of::<f32>());
    if frame_bytes == 0 {
      return 0;
    }

    let mut emitted = 0usize;
    for frame in bytes.chunks_exact(frame_bytes) {
      let mono = downmix_frame_f32_le(frame);
      emitted += self.push_mono_frame(mono, &mut on_sample);
    }
    emitted
  }

  /// Downmixes and resamples interleaved `f32` frames directly into a caller-provided slice,
  /// returning the number of samples written (stopping cleanly if `out` fills).
  pub fn process_interleaved_into_slice(&mut self, interleaved: &[f32], out: &mut [f32]) -> usize {
    let mut written = 0usize;
    self.process_interleaved(interleaved, |sample| {
      if written < out.len() {
        out[written] = sample;
        written += 1;
      }
    });
    written
  }

  /// Downmixes and resamples interleaved `f32` frames directly into a lock-free SPSC producer
  /// using a fixed stack scratch buffer (zero heap allocations), returning samples pushed.
  pub fn process_interleaved_into_ring(
    &mut self,
    interleaved: &[f32],
    prod: &mut AudioProducer,
  ) -> usize {
    let mut batch = [0.0_f32; 512];
    let mut batch_len = 0usize;
    let mut pushed = 0usize;

    self.process_interleaved(interleaved, |sample| {
      batch[batch_len] = sample;
      batch_len += 1;
      if batch_len == batch.len() {
        pushed += push_samples_nonblocking(prod, &batch[..batch_len]);
        batch_len = 0;
      }
    });

    if batch_len > 0 {
      pushed += push_samples_nonblocking(prod, &batch[..batch_len]);
    }
    pushed
  }

  #[inline]
  fn push_mono_frame<F>(&mut self, mono: f32, on_sample: &mut F) -> usize
  where
    F: FnMut(f32),
  {
    if self.src_rate == self.dst_rate {
      self.prev_mono = mono;
      self.has_prev = true;
      on_sample(mono);
      return 1;
    }

    if !self.has_prev {
      self.prev_mono = mono;
      self.has_prev = true;
    }

    let step = self.src_rate as f64 / self.dst_rate as f64;
    let mut emitted = 0usize;
    while self.phase <= 0.0 {
      let t = (self.phase + 1.0).clamp(0.0, 1.0) as f32;
      let sample = self.prev_mono + (mono - self.prev_mono) * t;
      on_sample(sample);
      emitted += 1;
      self.phase += step;
    }

    self.prev_mono = mono;
    self.phase -= 1.0;
    emitted
  }
}

#[inline]
fn sanitize_sample(sample: f32) -> f32 {
  if sample.is_finite() { sample } else { 0.0 }
}

#[inline]
fn downmix_frame_f32(frame: &[f32]) -> f32 {
  match frame {
    [mono] => sanitize_sample(*mono),
    [left, right] => 0.5 * (sanitize_sample(*left) + sanitize_sample(*right)),
    _ => {
      let mut sum = 0.0_f32;
      for &sample in frame {
        sum += sanitize_sample(sample);
      }
      sum / frame.len() as f32
    }
  }
}

#[inline]
fn downmix_frame_f32_le(frame_bytes: &[u8]) -> f32 {
  let (channels, _) = frame_bytes.as_chunks::<4>();
  if channels.len() == 1 {
    return sanitize_sample(f32::from_le_bytes(channels[0]));
  }

  let mut sum = 0.0_f32;
  for raw in channels {
    sum += sanitize_sample(f32::from_le_bytes(*raw));
  }
  sum / channels.len() as f32
}
