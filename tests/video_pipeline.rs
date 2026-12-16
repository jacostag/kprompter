use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use kprompter::config::WebcamConfig;
use kprompter::video::convert::{convert_bgrx_to_rgba, convert_yuyv_to_rgba, decode_mjpeg_to_rgba};
use kprompter::video::{
  MAX_DECODED_VIDEO_DIM, VideoCaptureHandle, VideoDeviceInfo, VideoError, VideoFrameSlot,
  VideoPixelFormat,
};

// Valid 16x8 baseline RGB JPEG (left 8x8 red, right 8x8 blue).
const MINIMAL_BASELINE_JPEG: &[u8] = &[
  0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
  0x00, 0x01, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x02, 0x01, 0x01, 0x01, 0x01, 0x01, 0x02,
  0x01, 0x01, 0x01, 0x02, 0x02, 0x02, 0x02, 0x02, 0x04, 0x03, 0x02, 0x02, 0x02, 0x02, 0x05, 0x04,
  0x04, 0x03, 0x04, 0x06, 0x05, 0x06, 0x06, 0x06, 0x05, 0x06, 0x06, 0x06, 0x07, 0x09, 0x08, 0x06,
  0x07, 0x09, 0x07, 0x06, 0x06, 0x08, 0x0B, 0x08, 0x09, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x06, 0x08,
  0x0B, 0x0C, 0x0B, 0x0A, 0x0C, 0x09, 0x0A, 0x0A, 0x0A, 0xFF, 0xDB, 0x00, 0x43, 0x01, 0x02, 0x02,
  0x02, 0x02, 0x02, 0x02, 0x05, 0x03, 0x03, 0x05, 0x0A, 0x07, 0x06, 0x07, 0x0A, 0x0A, 0x0A, 0x0A,
  0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A,
  0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A,
  0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0x0A, 0xFF, 0xC0,
  0x00, 0x11, 0x08, 0x00, 0x08, 0x00, 0x10, 0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11,
  0x01, 0xFF, 0xC4, 0x00, 0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00,
  0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09,
  0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05,
  0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
  0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23,
  0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17,
  0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A,
  0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A,
  0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A,
  0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
  0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7,
  0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5,
  0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1,
  0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFF, 0xC4, 0x00, 0x1F, 0x01, 0x00, 0x03,
  0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
  0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x11, 0x00,
  0x02, 0x01, 0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00,
  0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13,
  0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15,
  0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26, 0x27,
  0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
  0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
  0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88,
  0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6,
  0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4,
  0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2,
  0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9,
  0xFA, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00, 0xF8,
  0xBE, 0xBF, 0x94, 0xCF, 0xF7, 0xF0, 0xF9, 0x0E, 0xBF, 0xEA, 0xA0, 0xFF, 0x00, 0x9A, 0xF3, 0xFF,
  0xD9,
];

#[test]
fn triple_buffer_nv12_compacts_strided_rows_is_tear_free_and_releases_on_clear() {
  let slot = Arc::new(VideoFrameSlot::new());
  assert_eq!(slot.latest_seq(), 0);
  assert_eq!(slot.backing_capacity_bytes(), 0);
  assert!(slot.with_latest_frame(|_| ()).is_none());

  let width = 64u32;
  let height = 48u32;
  let y_stride = width as usize + 16;
  let uv_stride = width as usize + 16;
  let uv_rows = (height / 2) as usize;

  // Reject invalid dimensions, undersized strides, and truncated planes cleanly.
  assert!(!slot.write_nv12(0, height, &[], 0, &[], 0));
  assert!(!slot.write_nv12(width, 0, &[], 0, &[], 0));
  assert!(!slot.write_nv12(
    width,
    height,
    &vec![0u8; (width as usize - 1) * height as usize],
    width as usize - 1,
    &vec![0u8; uv_stride * uv_rows],
    uv_stride,
  ));
  assert!(!slot.write_nv12(
    width,
    height,
    &[0u8; 10],
    y_stride,
    &vec![0u8; uv_stride * uv_rows],
    uv_stride,
  ));
  assert!(!slot.write_nv12(
    width,
    height,
    &vec![0u8; y_stride * height as usize],
    y_stride,
    &[0u8; 10],
    uv_stride,
  ));
  assert_eq!(slot.latest_seq(), 0);

  // Build strided NV12 buffer with sentinel padding bytes (0xFE) outside active width.
  let mut y_src = vec![0xFEu8; y_stride * height as usize];
  for row in 0..height as usize {
    for col in 0..width as usize {
      y_src[row * y_stride + col] = ((row * 3 + col) & 0x7F) as u8;
    }
  }
  let mut uv_src = vec![0xFEu8; uv_stride * uv_rows];
  for row in 0..uv_rows {
    for col in 0..width as usize {
      uv_src[row * uv_stride + col] = (0x80 | ((row + col) & 0x3F)) as u8;
    }
  }

  assert!(slot.write_nv12(width, height, &y_src, y_stride, &uv_src, uv_stride));
  assert_eq!(slot.latest_seq(), 1);

  let checked = slot
    .with_latest_frame(|view| {
      assert_eq!(view.seq, 1);
      assert_eq!(view.width, width);
      assert_eq!(view.height, height);
      assert_eq!(view.format, VideoPixelFormat::Nv12);
      assert_eq!(view.y_plane.len(), (width * height) as usize);
      assert_eq!(view.uv_plane.len(), (width * (height / 2)) as usize);
      assert!(view.rgba.is_empty());
      assert!(!view.y_plane.contains(&0xFE));
      assert!(!view.uv_plane.contains(&0xFE));

      for row in 0..height as usize {
        for col in 0..width as usize {
          assert_eq!(
            view.y_plane[row * width as usize + col],
            ((row * 3 + col) & 0x7F) as u8
          );
        }
      }
      for row in 0..uv_rows {
        for col in 0..width as usize {
          assert_eq!(
            view.uv_plane[row * width as usize + col],
            (0x80 | ((row + col) & 0x3F)) as u8
          );
        }
      }
      view.seq
    })
    .expect("published NV12 frame should be readable");
  assert_eq!(checked, 1);

  // Also test strided RGBA8 compaction.
  let rgba_stride = width as usize * 4 + 12;
  let mut rgba_src = vec![0xEEu8; rgba_stride * height as usize];
  for row in 0..height as usize {
    for col in 0..width as usize {
      let idx = row * rgba_stride + col * 4;
      rgba_src[idx] = 10;
      rgba_src[idx + 1] = 20;
      rgba_src[idx + 2] = 30;
      rgba_src[idx + 3] = 255;
    }
  }
  assert!(slot.write_rgba(width, height, &rgba_src, rgba_stride));
  assert_eq!(slot.latest_seq(), 2);
  slot
    .with_latest_frame(|view| {
      assert_eq!(view.format, VideoPixelFormat::Rgba8);
      assert_eq!(view.rgba.len(), (width * height * 4) as usize);
      assert!(view.y_plane.is_empty());
      assert!(view.uv_plane.is_empty());
      assert!(!view.rgba.contains(&0xEE));
      assert_eq!(&view.rgba[0..4], &[10, 20, 30, 255]);
    })
    .expect("published RGBA frame should be readable");

  // Warm all 3 NV12 slots, then verify steady-state writes perform zero extra heap allocations.
  for _ in 0..6 {
    assert!(slot.write_nv12(width, height, &y_src, y_stride, &uv_src, uv_stride));
  }
  let stabilized_cap = slot.backing_capacity_bytes();
  assert!(stabilized_cap > 0);
  for _ in 0..20 {
    assert!(slot.write_nv12(width, height, &y_src, y_stride, &uv_src, uv_stride));
    assert_eq!(slot.backing_capacity_bytes(), stabilized_cap);
  }

  // Concurrent reader/writer test: seed a uniform frame first so the reader never observes
  // the pre-concurrent strided test pattern before the writer thread executes its first write.
  let seed_y = vec![0u8; y_stride * height as usize];
  let seed_uv = vec![17u8; uv_stride * uv_rows];
  assert!(slot.write_nv12(width, height, &seed_y, y_stride, &seed_uv, uv_stride));

  let writer_slot = Arc::clone(&slot);
  let stop_flag = Arc::new(AtomicBool::new(false));
  let reader_stop = Arc::clone(&stop_flag);

  let writer = thread::spawn(move || {
    let mut y_buf = vec![0u8; y_stride * height as usize];
    let mut uv_buf = vec![0u8; uv_stride * uv_rows];
    for iter in 1u32..=600 {
      let tag = (iter % 251) as u8;
      y_buf.fill(tag);
      uv_buf.fill(tag.wrapping_add(17));
      assert!(writer_slot.write_nv12(width, height, &y_buf, y_stride, &uv_buf, uv_stride));
      if iter % 50 == 0 {
        thread::yield_now();
      }
    }
    reader_stop.store(true, Ordering::Release);
  });

  let reader_slot = Arc::clone(&slot);
  let reader = thread::spawn(move || {
    let mut last_seq = 0u64;
    let mut observed = 0usize;
    while !stop_flag.load(Ordering::Acquire) || observed < 5 {
      if let Some(seq) = reader_slot.with_latest_frame(|view| {
        assert_eq!(view.format, VideoPixelFormat::Nv12);
        let expected_y = view.y_plane[0];
        let expected_uv = expected_y.wrapping_add(17);
        assert!(
          view.y_plane.iter().all(|&b| b == expected_y),
          "detected Y-plane tearing on seq {}",
          view.seq
        );
        assert!(
          view.uv_plane.iter().all(|&b| b == expected_uv),
          "detected UV-plane tearing on seq {}",
          view.seq
        );
        // Hold the slot momentarily so the writer wraps around the other two slots.
        thread::sleep(Duration::from_micros(20));
        view.seq
      }) {
        assert!(seq >= last_seq, "frame sequence moved backwards");
        last_seq = seq;
        observed += 1;
      }
      thread::yield_now();
    }
  });

  writer.join().expect("writer thread should succeed");
  reader.join().expect("reader thread should succeed");

  // Clear must invalidate latest_seq / with_latest_frame and release backing memory.
  slot.clear();
  assert_eq!(slot.latest_seq(), 0);
  assert!(slot.with_latest_frame(|_| ()).is_none());
  assert_eq!(slot.backing_capacity_bytes(), 0);

  // Subsequent writes after clear work cleanly.
  assert!(slot.write_nv12(width, height, &y_src, y_stride, &uv_src, uv_stride));
  assert!(slot.latest_seq() > 0);
  assert!(slot.with_latest_frame(|_| ()).is_some());
}

#[test]
fn yuyv_and_bgrx_converters_convert_color_bars_with_stride_and_reject_truncated_input() {
  // 5 color bars (2 pixels wide per bar = 10 pixels) x 2 rows:
  // Black, White, Red, Green, Blue in BT.601 studio swing.
  let yuyv_bars: [(u8, u8, u8); 5] = [
    (16, 128, 128),  // Black -> (0, 0, 0)
    (235, 128, 128), // White -> (255, 255, 255)
    (81, 90, 240),   // Red -> (255, 0, 0)
    (145, 54, 34),   // Green -> (0, 255, 0)
    (41, 240, 110),  // Blue -> (0, 0, 255)
  ];
  let expected_rgb: [[u8; 3]; 5] = [
    [0, 0, 0],
    [255, 255, 255],
    [255, 0, 0],
    [0, 255, 0],
    [0, 0, 255],
  ];

  let yuyv_w = 10u32;
  let yuyv_h = 2u32;
  let yuyv_stride = yuyv_w as usize * 2 + 12;
  let mut yuyv_src = vec![0xAAu8; yuyv_stride * yuyv_h as usize];
  for row in 0..yuyv_h as usize {
    for (bar_idx, &(y, u, v)) in yuyv_bars.iter().enumerate() {
      let off = row * yuyv_stride + bar_idx * 4;
      yuyv_src[off] = y;
      yuyv_src[off + 1] = u;
      yuyv_src[off + 2] = y;
      yuyv_src[off + 3] = v;
    }
  }

  let mut rgba = Vec::new();
  convert_yuyv_to_rgba(&yuyv_src, yuyv_w, yuyv_h, yuyv_stride, &mut rgba)
    .expect("strided YUYV color bars should convert");
  assert_eq!(rgba.len(), (yuyv_w * yuyv_h * 4) as usize);

  for row in 0..yuyv_h as usize {
    for (bar_idx, expected) in expected_rgb.iter().enumerate() {
      for sub_px in 0..2 {
        let px_idx = (row * yuyv_w as usize + bar_idx * 2 + sub_px) * 4;
        let actual = &rgba[px_idx..px_idx + 4];
        assert_eq!(actual[3], 255);
        for c in 0..3 {
          let diff = actual[c].abs_diff(expected[c]);
          assert!(
            diff <= 2,
            "YUYV bar {bar_idx} channel {c} mismatch: expected {}, got {} (diff {diff})",
            expected[c],
            actual[c]
          );
        }
      }
    }
  }

  // Reusing scratch buffer does not reallocate.
  let cap = rgba.capacity();
  convert_yuyv_to_rgba(&yuyv_src, yuyv_w, yuyv_h, yuyv_stride, &mut rgba).unwrap();
  assert_eq!(rgba.capacity(), cap);

  // Reject truncated, undersized stride, zero dims, and odd width cleanly.
  assert!(convert_yuyv_to_rgba(&yuyv_src[..8], yuyv_w, yuyv_h, yuyv_stride, &mut rgba).is_err());
  assert!(convert_yuyv_to_rgba(&yuyv_src, yuyv_w, yuyv_h, 4, &mut rgba).is_err());
  assert!(convert_yuyv_to_rgba(&yuyv_src, 0, yuyv_h, yuyv_stride, &mut rgba).is_err());
  assert!(convert_yuyv_to_rgba(&yuyv_src, 3, yuyv_h, yuyv_stride, &mut rgba).is_err());

  // BGRx 5x2 with stride > width * 4 and non-255 X byte (must force alpha = 255).
  let bgrx_w = 5u32;
  let bgrx_h = 2u32;
  let bgrx_stride = bgrx_w as usize * 4 + 8;
  let mut bgrx_src = vec![0x55u8; bgrx_stride * bgrx_h as usize];
  for row in 0..bgrx_h as usize {
    for (col, &[r, g, b]) in expected_rgb.iter().enumerate() {
      let off = row * bgrx_stride + col * 4;
      bgrx_src[off] = b;
      bgrx_src[off + 1] = g;
      bgrx_src[off + 2] = r;
      bgrx_src[off + 3] = 0x12; // undefined padding byte
    }
  }

  convert_bgrx_to_rgba(&bgrx_src, bgrx_w, bgrx_h, bgrx_stride, &mut rgba)
    .expect("strided BGRx color bars should convert");
  assert_eq!(rgba.len(), (bgrx_w * bgrx_h * 4) as usize);
  for row in 0..bgrx_h as usize {
    for (col, &[r, g, b]) in expected_rgb.iter().enumerate() {
      let px_idx = (row * bgrx_w as usize + col) * 4;
      assert_eq!(&rgba[px_idx..px_idx + 4], &[r, g, b, 255]);
    }
  }

  assert!(convert_bgrx_to_rgba(&bgrx_src[..12], bgrx_w, bgrx_h, bgrx_stride, &mut rgba).is_err());
  assert!(convert_bgrx_to_rgba(&bgrx_src, bgrx_w, bgrx_h, 8, &mut rgba).is_err());
  assert!(convert_bgrx_to_rgba(&bgrx_src, 0, bgrx_h, bgrx_stride, &mut rgba).is_err());
}

#[test]
fn mjpeg_decoder_handles_corrupt_bytes_and_decodes_valid_baseline_jpeg() {
  let mut rgba = Vec::new();
  assert!(decode_mjpeg_to_rgba(&[], &mut rgba).is_err());
  assert!(decode_mjpeg_to_rgba(b"not-a-jpeg-payload", &mut rgba).is_err());
  assert!(decode_mjpeg_to_rgba(&MINIMAL_BASELINE_JPEG[..32], &mut rgba).is_err());

  let (w, h) =
    decode_mjpeg_to_rgba(MINIMAL_BASELINE_JPEG, &mut rgba).expect("valid JPEG should decode");
  assert_eq!((w, h), (16, 8));
  assert_eq!(rgba.len(), (w * h * 4) as usize);

  // Left half (x = 2, y = 4) should be red, right half (x = 13, y = 4) should be blue.
  let left_idx = (4 * w as usize + 2) * 4;
  assert!(rgba[left_idx] > 220);
  assert!(rgba[left_idx + 1] < 35);
  assert!(rgba[left_idx + 2] < 35);
  assert_eq!(rgba[left_idx + 3], 255);

  let right_idx = (4 * w as usize + 13) * 4;
  assert!(rgba[right_idx] < 35);
  assert!(rgba[right_idx + 1] < 35);
  assert!(rgba[right_idx + 2] > 220);
  assert_eq!(rgba[right_idx + 3], 255);
}

#[test]
fn mjpeg_decoder_rejects_oversized_sof0_dimensions_without_allocating() {
  assert_eq!(MAX_DECODED_VIDEO_DIM, 4096);

  let mut oversized = MINIMAL_BASELINE_JPEG.to_vec();
  let sof0_pos = oversized
    .windows(2)
    .position(|w| w == [0xFF, 0xC0])
    .expect("minimal baseline JPEG must contain SOF0 marker");

  // SOF0 layout: [FF C0] [len_hi len_lo] [precision] [height_hi height_lo] [width_hi width_lo]
  let dim_8192 = 8192u16.to_be_bytes();
  oversized[sof0_pos + 5] = dim_8192[0];
  oversized[sof0_pos + 6] = dim_8192[1];
  oversized[sof0_pos + 7] = dim_8192[0];
  oversized[sof0_pos + 8] = dim_8192[1];

  let mut rgba = Vec::new();
  let err = decode_mjpeg_to_rgba(&oversized, &mut rgba)
    .expect_err("8192x8192 MJPEG header must be rejected");
  assert!(
    matches!(err, VideoError::InvalidFrame(_)),
    "expected VideoError::InvalidFrame, got {err:?}"
  );
  assert_eq!(
    rgba.capacity(),
    0,
    "rejected oversized MJPEG must not allocate output buffer"
  );

  let mut wide_only = MINIMAL_BASELINE_JPEG.to_vec();
  let over_dim = (MAX_DECODED_VIDEO_DIM as u16 + 1).to_be_bytes();
  wide_only[sof0_pos + 7] = over_dim[0];
  wide_only[sof0_pos + 8] = over_dim[1];
  let err_wide = decode_mjpeg_to_rgba(&wide_only, &mut rgba)
    .expect_err("4097-wide MJPEG header must be rejected");
  assert!(matches!(err_wide, VideoError::InvalidFrame(_)));
  assert_eq!(rgba.capacity(), 0);
}

#[test]
fn unavailable_pipewire_remote_fails_cleanly_and_listing_does_not_panic() {
  let sample_dev = VideoDeviceInfo {
    node_name: "v4l2_input.pci-0000".to_string(),
    description: "Test Webcam".to_string(),
    is_default: true,
  };
  assert!(sample_dev.is_default);

  let missing_remote = "kprompter-nonexistent-video-pipewire-socket-test";
  assert!(VideoCaptureHandle::list_video_sources_for_remote(Some(missing_remote)).is_empty());

  // Public list_video_sources() must never panic even when PipeWire daemon is absent.
  let sources = VideoCaptureHandle::list_video_sources();
  for src in &sources {
    assert!(!src.node_name.is_empty());
  }

  let slot = Arc::new(VideoFrameSlot::new());
  let cfg = WebcamConfig::default();
  let err = VideoCaptureHandle::start_with_remote(&cfg, Some(missing_remote.to_string()), slot)
    .err()
    .expect("nonexistent PipeWire remote must return Err");
  assert!(
    matches!(err, VideoError::PipeWireUnavailable(_)),
    "expected VideoError::PipeWireUnavailable, got: {err:?}"
  );
}

#[test]
fn odd_nv12_dimensions_and_tight_last_row_are_handled_without_panic() {
  let slot = VideoFrameSlot::new();
  let w = 5u32;
  let h = 5u32;
  let y_stride = 8usize;
  let uv_stride = 8usize;
  let uv_rows = (h as usize).div_ceil(2); // 3
  let uv_row_bytes = (w as usize).div_ceil(2) * 2; // 6

  // Provide exact minimum bytes with tight last row: (rows - 1) * stride + row_bytes.
  let y_src = vec![0x42u8; (h as usize - 1) * y_stride + w as usize];
  let uv_src = vec![0x99u8; (uv_rows - 1) * uv_stride + uv_row_bytes];
  assert!(slot.write_nv12(w, h, &y_src, y_stride, &uv_src, uv_stride));

  slot
    .with_latest_frame(|view| {
      assert_eq!(view.width, w);
      assert_eq!(view.height, h);
      assert_eq!(view.y_plane.len(), (w * h) as usize);
      assert_eq!(view.uv_plane.len(), uv_row_bytes * uv_rows);
    })
    .expect("odd NV12 frame should publish cleanly");
}
