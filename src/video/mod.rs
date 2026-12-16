pub mod capture;

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, Ordering};

pub use capture::VideoCaptureHandle;

/// Maximum decoded video frame width or height accepted by PipeWire capture and MJPEG decoding.
pub const MAX_DECODED_VIDEO_DIM: u32 = 4096;

/// Errors raised while acquiring, negotiating, decoding, or capturing webcam frames.
#[derive(Debug, thiserror::Error)]
pub enum VideoError {
  #[error("PipeWire is unavailable: {0}")]
  PipeWireUnavailable(String),
  #[error("PipeWire video stream error: {0}")]
  StreamError(String),
  #[error("camera access unavailable via desktop portal: {0}")]
  PortalUnavailable(String),
  #[error("video capture thread error: {0}")]
  ThreadStart(String),
  #[error("invalid video frame or format conversion error: {0}")]
  InvalidFrame(String),
}

/// Pixel storage layout of a frame held inside [`VideoFrameSlot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPixelFormat {
  /// Tight `width * height` Y plane followed by `width.div_ceil(2) * 2 * height.div_ceil(2)` interleaved UV plane.
  Nv12,
  /// Tightly packed `width * height * 4` RGBA8 bytes.
  Rgba8,
}

/// Metadata for an available PipeWire video input source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoDeviceInfo {
  pub node_name: String,
  pub description: String,
  pub is_default: bool,
}

/// Borrowed view of the latest published video frame inside [`VideoFrameSlot`].
#[derive(Debug, Clone, Copy)]
pub struct VideoFrameView<'a> {
  pub seq: u64,
  pub width: u32,
  pub height: u32,
  pub format: VideoPixelFormat,
  pub y_plane: &'a [u8],
  pub uv_plane: &'a [u8],
  pub rgba: &'a [u8],
}

#[derive(Debug, Default)]
struct VideoFrameBuffer {
  seq: u64,
  width: u32,
  height: u32,
  format: Option<VideoPixelFormat>,
  y: Vec<u8>,
  uv: Vec<u8>,
  rgba: Vec<u8>,
}

impl VideoFrameBuffer {
  fn view(&self) -> Option<VideoFrameView<'_>> {
    let format = self.format?;
    if self.width == 0 || self.height == 0 || self.seq == 0 {
      return None;
    }
    Some(match format {
      VideoPixelFormat::Nv12 => VideoFrameView {
        seq: self.seq,
        width: self.width,
        height: self.height,
        format,
        y_plane: &self.y,
        uv_plane: &self.uv,
        rgba: &[],
      },
      VideoPixelFormat::Rgba8 => VideoFrameView {
        seq: self.seq,
        width: self.width,
        height: self.height,
        format,
        y_plane: &[],
        uv_plane: &[],
        rgba: &self.rgba,
      },
    })
  }

  fn clear_and_shrink(&mut self) {
    self.seq = 0;
    self.width = 0;
    self.height = 0;
    self.format = None;
    self.y.clear();
    self.y.shrink_to_fit();
    self.uv.clear();
    self.uv.shrink_to_fit();
    self.rgba.clear();
    self.rgba.shrink_to_fit();
  }

  fn capacity_bytes(&self) -> usize {
    self.y.capacity() + self.uv.capacity() + self.rgba.capacity()
  }
}

const NUM_SLOTS: usize = 3;
const NO_SLOT: u64 = 3;
const LATEST_MASK: u64 = 0b11;
const WRITER_BUSY_BIT: u64 = 1 << 2;
const WRITING_SHIFT: u32 = 3;
const WRITING_MASK: u64 = 0b11 << WRITING_SHIFT;
const READERS_SHIFT: u32 = 8;
const READER_SLOT_MASK: u64 = 0xF;
const MAX_READERS_PER_SLOT: u64 = 15;
const ALL_READERS_MASK: u64 = 0xFFF << READERS_SHIFT;
const SEQ_SHIFT: u32 = 20;
const SEQ_MASK: u64 = (1u64 << (64 - SEQ_SHIFT)) - 1;

const INITIAL_STATE: u64 = NO_SLOT | (NO_SLOT << WRITING_SHIFT);

#[inline]
fn state_latest_slot(state: u64) -> Option<usize> {
  let idx = (state & LATEST_MASK) as usize;
  (idx < NUM_SLOTS).then_some(idx)
}

#[inline]
fn state_readers(state: u64, slot: usize) -> u64 {
  (state >> (READERS_SHIFT + (slot as u32) * 4)) & READER_SLOT_MASK
}

#[inline]
fn state_with_latest(state: u64, latest: Option<usize>, seq: u64) -> u64 {
  let latest_bits = latest.map_or(NO_SLOT, |i| i as u64);
  (state & !LATEST_MASK & !(SEQ_MASK << SEQ_SHIFT)) | latest_bits | ((seq & SEQ_MASK) << SEQ_SHIFT)
}

#[inline]
fn state_with_writing(state: u64, writing: Option<usize>, busy: bool) -> u64 {
  let writing_bits = writing.map_or(NO_SLOT, |i| i as u64) << WRITING_SHIFT;
  let busy_bit = if busy { WRITER_BUSY_BIT } else { 0 };
  (state & !WRITER_BUSY_BIT & !WRITING_MASK) | busy_bit | writing_bits
}

#[inline]
fn state_add_reader(state: u64, slot: usize) -> Option<u64> {
  let count = state_readers(state, slot);
  if count >= MAX_READERS_PER_SLOT {
    return None;
  }
  let shift = READERS_SHIFT + (slot as u32) * 4;
  Some((state & !(READER_SLOT_MASK << shift)) | ((count + 1) << shift))
}

#[inline]
fn state_sub_reader(state: u64, slot: usize) -> u64 {
  let count = state_readers(state, slot);
  debug_assert!(count > 0);
  let shift = READERS_SHIFT + (slot as u32) * 4;
  (state & !(READER_SLOT_MASK << shift)) | (count.saturating_sub(1) << shift)
}

/// Lock-free triple-buffered video frame handoff between the PipeWire video capture thread and
/// the Wayland/wgpu render thread.
///
/// Once frame dimensions stabilize, writes reuse existing per-slot `Vec` capacity with zero heap
/// allocations and never hold mutex locks across rendering or frame encoding. Calling [`Self::clear`]
/// invalidates the published frame and shrinks all slot backing buffers to zero capacity.
#[derive(Debug)]
pub struct VideoFrameSlot {
  slots: [UnsafeCell<VideoFrameBuffer>; NUM_SLOTS],
  state: AtomicU64,
  seq_counter: AtomicU64,
}

// SAFETY: `state` coordinates disjoint slot ownership via atomic CAS transitions:
// - `WriterGuard` holds exclusive write ownership of `writing_slot` (`writer_busy == 1`,
//   `writing_slot != latest_slot`, `readers[writing_slot] == 0`), so no reader or other writer
//   can access that slot while `&mut VideoFrameBuffer` exists.
// - `ReaderGuard` pins `readers[slot] > 0` with `Acquire` ordering after the writer published
//   with `Release`, guaranteeing immutable `&VideoFrameBuffer` access until drop.
// - `ClearGuard` acquires `writer_busy == 1`, clears `latest_slot = NONE`, and waits for all
//   active readers (`ALL_READERS_MASK == 0`) before mutating or shrinking buffers.
unsafe impl Send for VideoFrameSlot {}
// SAFETY: Same atomic ownership invariants as `Send` above.
unsafe impl Sync for VideoFrameSlot {}

impl Default for VideoFrameSlot {
  fn default() -> Self {
    Self::new()
  }
}

impl VideoFrameSlot {
  /// Creates an empty triple-buffered [`VideoFrameSlot`] with zero heap allocations.
  pub fn new() -> Self {
    Self {
      slots: [
        UnsafeCell::new(VideoFrameBuffer::default()),
        UnsafeCell::new(VideoFrameBuffer::default()),
        UnsafeCell::new(VideoFrameBuffer::default()),
      ],
      state: AtomicU64::new(INITIAL_STATE),
      seq_counter: AtomicU64::new(0),
    }
  }

  /// Copies a strided `NV12` frame (`y_src` with `y_stride`, `uv_src` with `uv_stride`) into an
  /// unpinned staging slot, strips row padding into tightly packed planes, and publishes it.
  ///
  /// Returns `false` without altering the published frame if dimensions, strides, or slice
  /// lengths are invalid.
  pub fn write_nv12(
    &self,
    width: u32,
    height: u32,
    y_src: &[u8],
    y_stride: usize,
    uv_src: &[u8],
    uv_stride: usize,
  ) -> bool {
    if width == 0 || height == 0 {
      return false;
    }
    let w = width as usize;
    let h = height as usize;
    let Some(y_len) = w.checked_mul(h) else {
      return false;
    };
    let uv_row_bytes = w.div_ceil(2) * 2;
    let uv_rows = h.div_ceil(2);
    let Some(uv_len) = uv_row_bytes.checked_mul(uv_rows) else {
      return false;
    };

    if y_stride < w || uv_stride < uv_row_bytes {
      return false;
    }
    let Some(y_required) = (h - 1).checked_mul(y_stride).and_then(|n| n.checked_add(w)) else {
      return false;
    };
    let Some(uv_required) = (uv_rows - 1)
      .checked_mul(uv_stride)
      .and_then(|n| n.checked_add(uv_row_bytes))
    else {
      return false;
    };
    if y_src.len() < y_required || uv_src.len() < uv_required {
      return false;
    }

    let Some(mut guard) = self.acquire_writer() else {
      return false;
    };
    let seq = self.next_seq();
    let buf = guard.buffer_mut();
    buf.seq = seq;
    buf.width = width;
    buf.height = height;
    buf.format = Some(VideoPixelFormat::Nv12);
    buf.rgba.clear();

    copy_strided_plane(y_src, y_stride, w, h, &mut buf.y, y_len);
    copy_strided_plane(
      uv_src,
      uv_stride,
      uv_row_bytes,
      uv_rows,
      &mut buf.uv,
      uv_len,
    );

    guard.publish(seq);
    true
  }

  /// Copies a strided `RGBA8` frame (`rgba_src` with `stride`) into an unpinned staging slot,
  /// strips row padding into tightly packed RGBA bytes, and publishes it.
  ///
  /// Returns `false` without altering the published frame if dimensions, stride, or slice
  /// length are invalid.
  pub fn write_rgba(&self, width: u32, height: u32, rgba_src: &[u8], stride: usize) -> bool {
    if width == 0 || height == 0 {
      return false;
    }
    let w = width as usize;
    let h = height as usize;
    let Some(row_bytes) = w.checked_mul(4) else {
      return false;
    };
    let Some(total_bytes) = row_bytes.checked_mul(h) else {
      return false;
    };
    if stride < row_bytes {
      return false;
    }
    let Some(required) = (h - 1)
      .checked_mul(stride)
      .and_then(|n| n.checked_add(row_bytes))
    else {
      return false;
    };
    if rgba_src.len() < required {
      return false;
    }

    let Some(mut guard) = self.acquire_writer() else {
      return false;
    };
    let seq = self.next_seq();
    let buf = guard.buffer_mut();
    buf.seq = seq;
    buf.width = width;
    buf.height = height;
    buf.format = Some(VideoPixelFormat::Rgba8);
    buf.y.clear();
    buf.uv.clear();

    copy_strided_plane(rgba_src, stride, row_bytes, h, &mut buf.rgba, total_bytes);

    guard.publish(seq);
    true
  }

  /// Returns the sequence number of the latest published frame (`0` when empty or cleared).
  pub fn latest_seq(&self) -> u64 {
    self.state.load(Ordering::Acquire) >> SEQ_SHIFT
  }

  /// Borrows the latest published frame without tearing or holding locks across `f`.
  ///
  /// Returns `None` if no frame has been published yet or after [`Self::clear`].
  pub fn with_latest_frame<R>(&self, f: impl FnOnce(VideoFrameView<'_>) -> R) -> Option<R> {
    let guard = self.acquire_reader()?;
    let view = guard.buffer().view()?;
    Some(f(view))
  }

  /// Invalidates the published frame and shrinks all three slot buffers to zero capacity.
  ///
  /// Must not be called re-entrantly from within a [`Self::with_latest_frame`] callback.
  pub fn clear(&self) {
    let _busy_guard = self.acquire_busy_writer(true);
    while (self.state.load(Ordering::Acquire) & ALL_READERS_MASK) != 0 {
      std::thread::yield_now();
    }

    for cell in &self.slots {
      // SAFETY: `writer_busy == 1`, `latest_slot == NONE`, and `ALL_READERS_MASK == 0`, so no
      // writer or reader can access any slot while `_busy_guard` is held.
      let buf = unsafe { &mut *cell.get() };
      buf.clear_and_shrink();
    }
  }

  /// Returns total heap capacity currently retained across all three frame slots in bytes.
  pub fn backing_capacity_bytes(&self) -> usize {
    let _busy_guard = self.acquire_busy_writer(false);
    let mut total = 0usize;
    for cell in &self.slots {
      // SAFETY: `writer_busy == 1` prevents any concurrent writer or `clear()` from mutating
      // any slot `Vec`, and readers only ever hold shared `&` references.
      let buf = unsafe { &*cell.get() };
      total += buf.capacity_bytes();
    }
    total
  }

  fn acquire_busy_writer(&self, invalidate_latest: bool) -> BusyWriterGuard<'_> {
    let mut state = self.state.load(Ordering::Acquire);
    loop {
      if (state & WRITER_BUSY_BIT) != 0 {
        std::thread::yield_now();
        state = self.state.load(Ordering::Acquire);
        continue;
      }
      let mut next = state_with_writing(state, None, true);
      if invalidate_latest {
        next = state_with_latest(next, None, 0);
      }
      match self
        .state
        .compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Acquire)
      {
        Ok(_) => return BusyWriterGuard { slot: self },
        Err(observed) => state = observed,
      }
    }
  }

  fn next_seq(&self) -> u64 {
    let raw = self.seq_counter.fetch_add(1, Ordering::Relaxed) + 1;
    ((raw - 1) & SEQ_MASK) + 1
  }

  fn acquire_writer(&self) -> Option<WriterGuard<'_>> {
    let mut state = self.state.load(Ordering::Acquire);
    loop {
      if (state & WRITER_BUSY_BIT) != 0 {
        std::thread::yield_now();
        state = self.state.load(Ordering::Acquire);
        continue;
      }
      let latest = state_latest_slot(state);
      let candidate =
        (0..NUM_SLOTS).find(|&idx| Some(idx) != latest && state_readers(state, idx) == 0);
      let slot_idx = candidate?;

      let next = state_with_writing(state, Some(slot_idx), true);
      match self
        .state
        .compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Acquire)
      {
        Ok(_) => {
          return Some(WriterGuard {
            slot: self,
            slot_idx,
          });
        }
        Err(observed) => state = observed,
      }
    }
  }

  fn acquire_reader(&self) -> Option<ReaderGuard<'_>> {
    let mut state = self.state.load(Ordering::Acquire);
    loop {
      let latest = state_latest_slot(state)?;
      let next = state_add_reader(state, latest)?;
      match self
        .state
        .compare_exchange_weak(state, next, Ordering::Acquire, Ordering::Relaxed)
      {
        Ok(_) => {
          return Some(ReaderGuard {
            slot: self,
            slot_idx: latest,
          });
        }
        Err(observed) => state = observed,
      }
    }
  }
}

struct BusyWriterGuard<'a> {
  slot: &'a VideoFrameSlot,
}

impl Drop for BusyWriterGuard<'_> {
  fn drop(&mut self) {
    let mut state = self.slot.state.load(Ordering::Relaxed);
    loop {
      let next = state_with_writing(state, None, false);
      match self
        .slot
        .state
        .compare_exchange_weak(state, next, Ordering::Release, Ordering::Relaxed)
      {
        Ok(_) => break,
        Err(observed) => state = observed,
      }
    }
  }
}

struct WriterGuard<'a> {
  slot: &'a VideoFrameSlot,
  slot_idx: usize,
}

impl WriterGuard<'_> {
  fn buffer_mut(&mut self) -> &mut VideoFrameBuffer {
    // SAFETY: `acquire_writer` selected `slot_idx` with `slot_idx != latest_slot`,
    // `readers[slot_idx] == 0`, and `writer_busy == 1`, guaranteeing exclusive access.
    unsafe { &mut *self.slot.slots[self.slot_idx].get() }
  }

  fn publish(self, seq: u64) {
    let slot_idx = self.slot_idx;
    let slot = self.slot;
    std::mem::forget(self);

    let mut state = slot.state.load(Ordering::Relaxed);
    loop {
      let next = state_with_latest(state_with_writing(state, None, false), Some(slot_idx), seq);
      match slot
        .state
        .compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Relaxed)
      {
        Ok(_) => break,
        Err(observed) => state = observed,
      }
    }
  }
}

impl Drop for WriterGuard<'_> {
  fn drop(&mut self) {
    let mut state = self.slot.state.load(Ordering::Relaxed);
    loop {
      let next = state_with_writing(state, None, false);
      match self
        .slot
        .state
        .compare_exchange_weak(state, next, Ordering::Release, Ordering::Relaxed)
      {
        Ok(_) => break,
        Err(observed) => state = observed,
      }
    }
  }
}

struct ReaderGuard<'a> {
  slot: &'a VideoFrameSlot,
  slot_idx: usize,
}

impl ReaderGuard<'_> {
  fn buffer(&self) -> &VideoFrameBuffer {
    // SAFETY: `acquire_reader` incremented `readers[slot_idx]` before accessing the buffer,
    // preventing any writer or `clear()` from mutating `slot_idx` until drop.
    unsafe { &*self.slot.slots[self.slot_idx].get() }
  }
}

impl Drop for ReaderGuard<'_> {
  fn drop(&mut self) {
    let mut state = self.slot.state.load(Ordering::Relaxed);
    loop {
      let next = state_sub_reader(state, self.slot_idx);
      match self
        .slot
        .state
        .compare_exchange_weak(state, next, Ordering::Release, Ordering::Relaxed)
      {
        Ok(_) => break,
        Err(observed) => state = observed,
      }
    }
  }
}

fn copy_strided_plane(
  src: &[u8],
  src_stride: usize,
  row_bytes: usize,
  rows: usize,
  dst: &mut Vec<u8>,
  total_bytes: usize,
) {
  dst.resize(total_bytes, 0);
  if src_stride == row_bytes {
    dst.copy_from_slice(&src[..total_bytes]);
    return;
  }

  for (row_idx, dst_row) in dst.chunks_exact_mut(row_bytes).enumerate().take(rows) {
    let src_start = row_idx * src_stride;
    dst_row.copy_from_slice(&src[src_start..src_start + row_bytes]);
  }
}

/// CPU pixel-format conversion and MJPEG fallback decoders for PipeWire video frames.
pub mod convert {
  use zune_jpeg::JpegDecoder;
  use zune_jpeg::zune_core::bytestream::ZCursor;
  use zune_jpeg::zune_core::colorspace::ColorSpace;
  use zune_jpeg::zune_core::options::DecoderOptions;

  use super::{MAX_DECODED_VIDEO_DIM, VideoError};

  /// Converts a strided `YUYV` (`YUY2`, packed 4:2:2 `[Y0, U, Y1, V]`) buffer into tightly
  /// packed `RGBA8` inside `dst`, reusing existing capacity when large enough.
  pub fn convert_yuyv_to_rgba(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    dst: &mut Vec<u8>,
  ) -> Result<(), VideoError> {
    if width == 0 || height == 0 {
      return Err(VideoError::InvalidFrame(
        "YUYV frame has zero width or height".to_string(),
      ));
    }
    if !width.is_multiple_of(2) {
      return Err(VideoError::InvalidFrame(format!(
        "YUYV frame width {width} must be even"
      )));
    }
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w
      .checked_mul(2)
      .ok_or_else(|| VideoError::InvalidFrame("YUYV row byte size overflow".to_string()))?;
    if stride < row_bytes {
      return Err(VideoError::InvalidFrame(format!(
        "YUYV stride {stride} is smaller than row byte width {row_bytes}"
      )));
    }
    let required = (h - 1)
      .checked_mul(stride)
      .and_then(|n| n.checked_add(row_bytes))
      .ok_or_else(|| VideoError::InvalidFrame("YUYV buffer size overflow".to_string()))?;
    if src.len() < required {
      return Err(VideoError::InvalidFrame(format!(
        "truncated YUYV buffer: expected at least {required} bytes, got {}",
        src.len()
      )));
    }
    let dst_len = w
      .checked_mul(h)
      .and_then(|px| px.checked_mul(4))
      .ok_or_else(|| VideoError::InvalidFrame("RGBA output size overflow".to_string()))?;

    dst.resize(dst_len, 0);
    let dst_row_bytes = w * 4;
    for (row_idx, dst_row) in dst.chunks_exact_mut(dst_row_bytes).enumerate() {
      let src_start = row_idx * stride;
      let src_row = &src[src_start..src_start + row_bytes];
      let (src_pairs, _) = src_row.as_chunks::<4>();
      let (dst_pairs, _) = dst_row.as_chunks_mut::<8>();
      for (pair_src, pair_dst) in src_pairs.iter().zip(dst_pairs.iter_mut()) {
        let [r0, g0, b0] = yuv_to_rgb_bt601(pair_src[0], pair_src[1], pair_src[3]);
        let [r1, g1, b1] = yuv_to_rgb_bt601(pair_src[2], pair_src[1], pair_src[3]);
        pair_dst[0] = r0;
        pair_dst[1] = g0;
        pair_dst[2] = b0;
        pair_dst[3] = 255;
        pair_dst[4] = r1;
        pair_dst[5] = g1;
        pair_dst[6] = b1;
        pair_dst[7] = 255;
      }
    }

    Ok(())
  }

  /// Converts a strided `BGRx` (`[B, G, R, X]`) buffer into tightly packed `RGBA8` (`[R, G, B, 255]`)
  /// inside `dst`, reusing existing capacity when large enough.
  pub fn convert_bgrx_to_rgba(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    dst: &mut Vec<u8>,
  ) -> Result<(), VideoError> {
    if width == 0 || height == 0 {
      return Err(VideoError::InvalidFrame(
        "BGRx frame has zero width or height".to_string(),
      ));
    }
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w
      .checked_mul(4)
      .ok_or_else(|| VideoError::InvalidFrame("BGRx row byte size overflow".to_string()))?;
    if stride < row_bytes {
      return Err(VideoError::InvalidFrame(format!(
        "BGRx stride {stride} is smaller than row byte width {row_bytes}"
      )));
    }
    let required = (h - 1)
      .checked_mul(stride)
      .and_then(|n| n.checked_add(row_bytes))
      .ok_or_else(|| VideoError::InvalidFrame("BGRx buffer size overflow".to_string()))?;
    if src.len() < required {
      return Err(VideoError::InvalidFrame(format!(
        "truncated BGRx buffer: expected at least {required} bytes, got {}",
        src.len()
      )));
    }
    let dst_len = row_bytes
      .checked_mul(h)
      .ok_or_else(|| VideoError::InvalidFrame("RGBA output size overflow".to_string()))?;

    dst.resize(dst_len, 0);
    for (row_idx, dst_row) in dst.chunks_exact_mut(row_bytes).enumerate() {
      let src_start = row_idx * stride;
      let src_row = &src[src_start..src_start + row_bytes];
      let (src_px, _) = src_row.as_chunks::<4>();
      let (dst_px, _) = dst_row.as_chunks_mut::<4>();
      for (px_src, px_dst) in src_px.iter().zip(dst_px.iter_mut()) {
        px_dst[0] = px_src[2];
        px_dst[1] = px_src[1];
        px_dst[2] = px_src[0];
        px_dst[3] = 255;
      }
    }

    Ok(())
  }

  /// Decodes an `MJPEG` / baseline JPEG payload into tightly packed `RGBA8` inside `dst`,
  /// returning the decoded `(width, height)`.
  pub fn decode_mjpeg_to_rgba(src: &[u8], dst: &mut Vec<u8>) -> Result<(u32, u32), VideoError> {
    if src.is_empty() {
      return Err(VideoError::InvalidFrame("empty MJPEG payload".to_string()));
    }

    let options = DecoderOptions::default()
      .jpeg_set_out_colorspace(ColorSpace::RGBA)
      .set_max_width(MAX_DECODED_VIDEO_DIM as usize)
      .set_max_height(MAX_DECODED_VIDEO_DIM as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(src), options);
    decoder
      .decode_headers()
      .map_err(|err| VideoError::InvalidFrame(format!("invalid MJPEG headers: {err}")))?;

    let (w, h) = decoder
      .dimensions()
      .ok_or_else(|| VideoError::InvalidFrame("MJPEG missing image dimensions".to_string()))?;
    if w == 0 || h == 0 {
      return Err(VideoError::InvalidFrame(
        "MJPEG frame has zero dimensions".to_string(),
      ));
    }

    let width = u32::try_from(w)
      .map_err(|_| VideoError::InvalidFrame("MJPEG width exceeds u32".to_string()))?;
    let height = u32::try_from(h)
      .map_err(|_| VideoError::InvalidFrame("MJPEG height exceeds u32".to_string()))?;
    if width > MAX_DECODED_VIDEO_DIM || height > MAX_DECODED_VIDEO_DIM {
      return Err(VideoError::InvalidFrame(format!(
        "MJPEG dimensions {width}x{height} exceed maximum {MAX_DECODED_VIDEO_DIM}x{MAX_DECODED_VIDEO_DIM}"
      )));
    }

    let expected_len = w
      .checked_mul(h)
      .and_then(|px| px.checked_mul(4))
      .ok_or_else(|| VideoError::InvalidFrame("MJPEG RGBA buffer overflow".to_string()))?;
    if decoder.output_buffer_size() != Some(expected_len) {
      return Err(VideoError::InvalidFrame(
        "unexpected MJPEG output colorspace size".to_string(),
      ));
    }

    dst.resize(expected_len, 0);
    if let Err(err) = decoder.decode_into(dst) {
      dst.clear();
      return Err(VideoError::InvalidFrame(format!(
        "MJPEG decode failed: {err}"
      )));
    }

    Ok((width, height))
  }

  #[inline]
  fn yuv_to_rgb_bt601(y: u8, u: u8, v: u8) -> [u8; 3] {
    let c = y as i32 - 16;
    let d = u as i32 - 128;
    let e = v as i32 - 128;
    let r = (298 * c + 409 * e + 128) >> 8;
    let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
    let b = (298 * c + 516 * d + 128) >> 8;
    [
      r.clamp(0, 255) as u8,
      g.clamp(0, 255) as u8,
      b.clamp(0, 255) as u8,
    ]
  }
}
