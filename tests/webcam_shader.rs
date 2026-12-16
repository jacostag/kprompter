use kprompter::config::{AppConfig, PipCorner, PipSide, ThemePreset, WebcamConfig, WebcamMode};
use kprompter::playback::{PlaybackState, ProgressStats};
use kprompter::render::WgpuContext;
use kprompter::render::overlay::{OverlayFrameParams, OverlayRenderer};
use kprompter::render::webcam::{
  WebcamDrawParams, WebcamRenderer, compute_docked_pip_layout, compute_pip_rect_px,
};
use kprompter::script::parse_markdown;
use kprompter::video::{VideoFrameSlot, VideoPixelFormat};
use kprompter::wayland::input_region::RectI32;

const WEBCAM_WGSL: &str = include_str!("../src/render/shaders/webcam.wgsl");

fn make_solid_nv12(width: u32, height: u32, y_val: u8, u_val: u8, v_val: u8) -> (Vec<u8>, Vec<u8>) {
  let y_plane = vec![y_val; (width * height) as usize];
  let uv_row_bytes = width.div_ceil(2) as usize * 2;
  let uv_rows = height.div_ceil(2) as usize;
  let mut uv_plane = vec![0u8; uv_row_bytes * uv_rows];
  let (pairs, _) = uv_plane.as_chunks_mut::<2>();
  for pair in pairs {
    pair[0] = u_val;
    pair[1] = v_val;
  }
  (y_plane, uv_plane)
}

fn make_split_rgba(width: u32, height: u32, left: [u8; 4], right: [u8; 4]) -> Vec<u8> {
  let mut buf = vec![0u8; (width * height * 4) as usize];
  let half_x = width / 2;
  for y in 0..height {
    for x in 0..width {
      let px = if x < half_x { left } else { right };
      let idx = ((y * width + x) * 4) as usize;
      buf[idx..idx + 4].copy_from_slice(&px);
    }
  }
  buf
}

fn read_texture_pixel_bgra(
  ctx: &WgpuContext,
  texture: &wgpu::Texture,
  width: u32,
  height: u32,
  px_x: u32,
  px_y: u32,
) -> [u8; 4] {
  let unpadded_bytes_per_row = width * 4;
  let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
  let padded_bytes_per_row = unpadded_bytes_per_row.div_ceil(align) * align;
  let staging = ctx.device.create_buffer(&wgpu::BufferDescriptor {
    label: Some("test_readback_buffer"),
    size: u64::from(padded_bytes_per_row) * u64::from(height),
    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
    mapped_at_creation: false,
  });

  let mut encoder = ctx
    .device
    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
      label: Some("test_readback_encoder"),
    });
  encoder.copy_texture_to_buffer(
    wgpu::TexelCopyTextureInfo {
      texture,
      mip_level: 0,
      origin: wgpu::Origin3d::ZERO,
      aspect: wgpu::TextureAspect::All,
    },
    wgpu::TexelCopyBufferInfo {
      buffer: &staging,
      layout: wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(padded_bytes_per_row),
        rows_per_image: Some(height),
      },
    },
    wgpu::Extent3d {
      width,
      height,
      depth_or_array_layers: 1,
    },
  );
  ctx.queue.submit(std::iter::once(encoder.finish()));

  let slice = staging.slice(..);
  let (tx, rx) = std::sync::mpsc::channel();
  slice.map_async(wgpu::MapMode::Read, move |res| {
    let _ = tx.send(res);
  });
  let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
  rx.recv().unwrap().unwrap();

  let data = slice.get_mapped_range().unwrap();
  let offset = (px_y * padded_bytes_per_row + px_x * 4) as usize;
  let bgra = [
    data[offset],
    data[offset + 1],
    data[offset + 2],
    data[offset + 3],
  ];
  drop(data);
  staging.unmap();
  bgra
}

#[test]
fn webcam_wgsl_parses_and_validates_with_naga() {
  let module = wgpu::naga::front::wgsl::parse_str(WEBCAM_WGSL)
    .expect("webcam.wgsl must parse cleanly as WGSL");
  let info = wgpu::naga::valid::Validator::new(
    wgpu::naga::valid::ValidationFlags::all(),
    wgpu::naga::valid::Capabilities::empty(),
  )
  .validate(&module)
  .expect("webcam.wgsl must pass Naga shader validation");

  assert!(
    module
      .entry_points
      .iter()
      .any(|ep| ep.name == "vs_fullscreen")
  );
  assert!(module.entry_points.iter().any(|ep| ep.name == "fs_webcam"));
  let _ = info;
}

#[test]
fn compute_pip_rect_px_positions_all_corners_with_margins_and_clamps_aspect() {
  let surface = (780, 260);
  let video = (1280, 720);

  let tl = compute_pip_rect_px(surface, video, PipCorner::TopLeft, 0.32, 1.0);
  let tr = compute_pip_rect_px(surface, video, PipCorner::TopRight, 0.32, 1.0);
  let bl = compute_pip_rect_px(surface, video, PipCorner::BottomLeft, 0.32, 1.0);
  let br = compute_pip_rect_px(surface, video, PipCorner::BottomRight, 0.32, 1.0);

  for rect in [tl, tr, bl, br] {
    assert!(rect.iter().all(|v| v.is_finite()));
    assert!(
      rect[0] >= 8.0,
      "expected left margin inset, got {}",
      rect[0]
    );
    assert!(rect[1] >= 8.0, "expected top margin inset, got {}", rect[1]);
    assert!(
      rect[0] + rect[2] <= surface.0 as f32 - 8.0,
      "PiP overflowed right edge: {:?}",
      rect
    );
    assert!(
      rect[1] + rect[3] <= surface.1 as f32 - 8.0,
      "PiP overflowed bottom edge: {:?}",
      rect
    );
    let aspect = rect[2] / rect[3];
    assert!(
      (aspect - 16.0 / 9.0).abs() < 0.05,
      "expected 16:9 PiP aspect, got {aspect}"
    );
  }

  assert!(tl[0] < tr[0]);
  assert!((tl[1] - tr[1]).abs() < 1e-3);
  assert!(bl[0] < br[0]);
  assert!((bl[1] - br[1]).abs() < 1e-3);
  assert!(tl[1] < bl[1]);
  assert!(tr[1] < br[1]);

  // Narrow/tall surface + oversized pip_scale must clamp cleanly without overflow while preserving aspect.
  let narrow = compute_pip_rect_px((200, 400), (1280, 720), PipCorner::BottomRight, 2.5, 1.0);
  assert!(narrow[0] >= 0.0 && narrow[1] >= 0.0);
  assert!(narrow[0] + narrow[2] <= 200.0);
  assert!(narrow[1] + narrow[3] <= 400.0);
  assert!((narrow[2] / narrow[3] - 16.0 / 9.0).abs() < 0.05);

  // Degenerate inputs must never panic or produce NaNs.
  let zero_surf = compute_pip_rect_px((0, 0), (1280, 720), PipCorner::TopLeft, 0.32, 1.0);
  assert_eq!(zero_surf, [0.0, 0.0, 0.0, 0.0]);

  let fallback_aspect =
    compute_pip_rect_px((1560, 520), (0, 0), PipCorner::TopRight, f32::NAN, 2.0);
  assert!(fallback_aspect.iter().all(|v| v.is_finite()));
  assert!(fallback_aspect[2] > 0.0 && fallback_aspect[3] > 0.0);
  assert!(fallback_aspect[0] + fallback_aspect[2] <= 1560.0);
  assert!(fallback_aspect[1] + fallback_aspect[3] <= 520.0);
}

#[test]
fn webcam_renderer_upload_deduplicates_seq_reallocates_and_renders_offscreen() {
  let Ok(ctx) = WgpuContext::new() else {
    return;
  };
  let format = wgpu::TextureFormat::Bgra8Unorm;
  let mut renderer = WebcamRenderer::new(&ctx, format);
  let slot = VideoFrameSlot::new();

  assert!(!renderer.has_frame());
  assert_eq!(renderer.last_uploaded_seq(), 0);
  assert!(!renderer.upload_if_changed(&ctx, &slot));
  assert!(!renderer.has_frame());

  // 1. First NV12 frame allocates textures and uploads.
  let (y1, uv1) = make_solid_nv12(64, 48, 173, 42, 26); // bright green in BT.709 / BT.601
  assert!(slot.write_nv12(64, 48, &y1, 64, &uv1, 64));
  assert!(renderer.upload_if_changed(&ctx, &slot));
  assert!(renderer.has_frame());
  assert_eq!(renderer.last_uploaded_seq(), 1);
  assert_eq!(renderer.video_size(), Some((64, 48)));
  assert_eq!(renderer.active_format(), Some(VideoPixelFormat::Nv12));

  // 2. Unchanged seq skips redundant GPU upload.
  assert!(!renderer.upload_if_changed(&ctx, &slot));
  assert_eq!(renderer.last_uploaded_seq(), 1);

  // 3. Resolution change reallocates cleanly.
  let (y2, uv2) = make_solid_nv12(128, 72, 173, 42, 26);
  assert!(slot.write_nv12(128, 72, &y2, 128, &uv2, 128));
  assert!(renderer.upload_if_changed(&ctx, &slot));
  assert_eq!(renderer.last_uploaded_seq(), 2);
  assert_eq!(renderer.video_size(), Some((128, 72)));
  assert_eq!(renderer.active_format(), Some(VideoPixelFormat::Nv12));

  // 4. Pixel format change (NV12 -> RGBA8) at same resolution reallocates cleanly.
  let split_rgba = make_split_rgba(128, 72, [240, 20, 20, 255], [20, 20, 240, 255]);
  assert!(slot.write_rgba(128, 72, &split_rgba, 128 * 4));
  assert!(renderer.upload_if_changed(&ctx, &slot));
  assert_eq!(renderer.last_uploaded_seq(), 3);
  assert_eq!(renderer.video_size(), Some((128, 72)));
  assert_eq!(renderer.active_format(), Some(VideoPixelFormat::Rgba8));

  // 5. Render offscreen with mirror_x=false and verify left=red, right=blue (BGRA readback).
  let surf_w = 160;
  let surf_h = 90;
  let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
    label: Some("test_webcam_offscreen"),
    size: wgpu::Extent3d {
      width: surf_w,
      height: surf_h,
      depth_or_array_layers: 1,
    },
    mip_level_count: 1,
    sample_count: 1,
    dimension: wgpu::TextureDimension::D2,
    format,
    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    view_formats: &[],
  });
  let view = target.create_view(&wgpu::TextureViewDescriptor::default());

  let render_once = |renderer: &WebcamRenderer, params: WebcamDrawParams| {
    renderer.prepare_uniforms(&ctx, params);
    let mut encoder = ctx
      .device
      .create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("test_webcam_render_encoder"),
      });
    {
      let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("test_webcam_render_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
          view: &view,
          depth_slice: None,
          resolve_target: None,
          ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            store: wgpu::StoreOp::Store,
          },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
      });
      renderer.render(&mut rpass);
    }
    ctx.queue.submit(std::iter::once(encoder.finish()));
    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
  };

  render_once(
    &renderer,
    WebcamDrawParams {
      mode: WebcamMode::Underlay,
      surface_size_px: (surf_w, surf_h),
      scale: 1.0,
      mirror_x: false,
      dim_opacity: 0.0,
      blur_strength: 0.0,
      pip_corner: PipCorner::BottomRight,
      pip_side: PipSide::Right,
      pip_scale: 0.32,
    },
  );
  let left_unmirrored = read_texture_pixel_bgra(&ctx, &target, surf_w, surf_h, 30, 45);
  let right_unmirrored = read_texture_pixel_bgra(&ctx, &target, surf_w, surf_h, 130, 45);
  // BGRA: index 2 is R, index 0 is B
  assert!(
    left_unmirrored[2] > 200 && left_unmirrored[0] < 40,
    "expected red left side, got BGRA {:?}",
    left_unmirrored
  );
  assert!(
    right_unmirrored[0] > 200 && right_unmirrored[2] < 40,
    "expected blue right side, got BGRA {:?}",
    right_unmirrored
  );

  // Mirror + dim_opacity + 9-tap blur verification
  render_once(
    &renderer,
    WebcamDrawParams {
      mode: WebcamMode::Underlay,
      surface_size_px: (surf_w, surf_h),
      scale: 1.0,
      mirror_x: true,
      dim_opacity: 0.5,
      blur_strength: 0.0,
      pip_corner: PipCorner::BottomRight,
      pip_side: PipSide::Right,
      pip_scale: 0.32,
    },
  );
  let left_mirrored = read_texture_pixel_bgra(&ctx, &target, surf_w, surf_h, 30, 45);
  assert!(
    left_mirrored[0] > 80 && left_mirrored[0] < 160 && left_mirrored[2] < 30,
    "expected dimmed blue on mirrored left side, got BGRA {:?}",
    left_mirrored
  );
  let seam_sharp = read_texture_pixel_bgra(&ctx, &target, surf_w, surf_h, surf_w / 2 - 2, 45);
  assert!(
    seam_sharp[0] > 80 && seam_sharp[2] < 30,
    "expected sharp blue near center seam without blur, got BGRA {:?}",
    seam_sharp
  );

  render_once(
    &renderer,
    WebcamDrawParams {
      mode: WebcamMode::Underlay,
      surface_size_px: (surf_w, surf_h),
      scale: 1.0,
      mirror_x: true,
      dim_opacity: 0.5,
      blur_strength: 1.0,
      pip_corner: PipCorner::BottomRight,
      pip_side: PipSide::Right,
      pip_scale: 0.32,
    },
  );
  let seam_blurred = read_texture_pixel_bgra(&ctx, &target, surf_w, surf_h, surf_w / 2 - 2, 45);
  assert!(
    seam_blurred[2] > seam_sharp[2] + 10,
    "expected 9-tap blur to bleed red across center seam (sharp {:?} vs blurred {:?})",
    seam_sharp,
    seam_blurred
  );

  // 6. Switch back RGBA8 -> odd-dimension NV12 (65x49) and test PiP rendering.
  let (y3, uv3) = make_solid_nv12(65, 49, 173, 42, 26); // bright green
  assert!(slot.write_nv12(65, 49, &y3, 65, &uv3, 66));
  assert!(renderer.upload_if_changed(&ctx, &slot));
  assert_eq!(renderer.active_format(), Some(VideoPixelFormat::Nv12));
  assert_eq!(renderer.video_size(), Some((65, 49)));

  let pip_params = WebcamDrawParams {
    mode: WebcamMode::Pip,
    surface_size_px: (surf_w, surf_h),
    scale: 1.0,
    mirror_x: true,
    dim_opacity: 0.35,
    blur_strength: 0.0,
    pip_corner: PipCorner::TopLeft,
    pip_side: PipSide::Left,
    pip_scale: 0.40,
  };
  render_once(&renderer, pip_params);
  let docked = compute_docked_pip_layout(surf_w as f32, surf_h as f32, PipSide::Left, 0.40, 24.0);
  let pip_rect = docked.pip_rect_logical;
  assert!(
    pip_rect[0] + pip_rect[2] < docked.text_left_logical,
    "docked left PiP must never overlap script text column: {docked:?}"
  );
  let pip_cx = (pip_rect[0] + pip_rect[2] * 0.5) as u32;
  let pip_cy = (pip_rect[1] + pip_rect[3] * 0.5) as u32;
  let pip_center = read_texture_pixel_bgra(&ctx, &target, surf_w, surf_h, pip_cx, pip_cy);
  let outside_pip =
    read_texture_pixel_bgra(&ctx, &target, surf_w, surf_h, surf_w - 10, surf_h - 10);
  assert!(
    pip_center[1] > 180 && pip_center[3] == 255,
    "expected green NV12 inside Docked PiP, got BGRA {:?}",
    pip_center
  );
  assert_eq!(outside_pip, [0, 0, 0, 0]);

  // Verify Detached mode fills the standalone camera surface edge-to-edge without dimming.
  render_once(
    &renderer,
    WebcamDrawParams {
      mode: WebcamMode::Detached,
      surface_size_px: (surf_w, surf_h),
      scale: 1.0,
      mirror_x: true,
      dim_opacity: 0.85,
      blur_strength: 1.0,
      pip_corner: PipCorner::BottomRight,
      pip_side: PipSide::Right,
      pip_scale: 0.32,
    },
  );
  let detached_corner =
    read_texture_pixel_bgra(&ctx, &target, surf_w, surf_h, surf_w - 2, surf_h - 2);
  assert!(
    detached_corner[1] > 180 && detached_corner[3] == 255,
    "expected full-bleed un-dimmed green frame in Detached mode, got BGRA {:?}",
    detached_corner
  );

  // Verify sRGB target format renders cleanly as well.
  let srgb_format = wgpu::TextureFormat::Bgra8UnormSrgb;
  let mut srgb_renderer = WebcamRenderer::new(&ctx, srgb_format);
  assert!(srgb_renderer.upload_if_changed(&ctx, &slot));
  let srgb_target = ctx.device.create_texture(&wgpu::TextureDescriptor {
    label: Some("test_webcam_srgb_offscreen"),
    size: wgpu::Extent3d {
      width: surf_w,
      height: surf_h,
      depth_or_array_layers: 1,
    },
    mip_level_count: 1,
    sample_count: 1,
    dimension: wgpu::TextureDimension::D2,
    format: srgb_format,
    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    view_formats: &[],
  });
  let srgb_view = srgb_target.create_view(&wgpu::TextureViewDescriptor::default());
  srgb_renderer.prepare_uniforms(&ctx, pip_params);
  let mut encoder = ctx
    .device
    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
      label: Some("test_webcam_srgb_encoder"),
    });
  {
    let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
      label: Some("test_webcam_srgb_pass"),
      color_attachments: &[Some(wgpu::RenderPassColorAttachment {
        view: &srgb_view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
          load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
          store: wgpu::StoreOp::Store,
        },
      })],
      depth_stencil_attachment: None,
      timestamp_writes: None,
      occlusion_query_set: None,
      multiview_mask: None,
    });
    srgb_renderer.render(&mut rpass);
  }
  ctx.queue.submit(std::iter::once(encoder.finish()));
  let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
  let srgb_pip_center = read_texture_pixel_bgra(&ctx, &srgb_target, surf_w, surf_h, pip_cx, pip_cy);
  assert!(
    srgb_pip_center[1] > 180 && srgb_pip_center[3] == 255,
    "expected green NV12 inside sRGB PiP, got BGRA {:?}",
    srgb_pip_center
  );

  // 7. Clearing slot clears renderer state cleanly.
  slot.clear();
  assert!(!renderer.upload_if_changed(&ctx, &slot));
  assert!(!renderer.has_frame());
}

#[test]
fn overlay_renderer_composites_underlay_before_scrim_and_pip_before_hud() {
  let Ok(ctx) = WgpuContext::new() else {
    return;
  };
  let format = wgpu::TextureFormat::Bgra8Unorm;
  let mut overlay = OverlayRenderer::new(&ctx, format);
  let mut webcam = WebcamRenderer::new(&ctx, format);
  let slot = VideoFrameSlot::new();

  let (y_plane, uv_plane) = make_solid_nv12(128, 72, 173, 42, 26); // bright green
  assert!(slot.write_nv12(128, 72, &y_plane, 128, &uv_plane, 128));
  assert!(webcam.upload_if_changed(&ctx, &slot));

  let cfg = AppConfig {
    theme: ThemePreset::DarkTranslucent,
    background_opacity: 0.78,
    ..AppConfig::default()
  };
  let mut doc = parse_markdown("# Heading\n\nBody text.", false);
  let _ = overlay.rebuild_layout(&mut doc, &cfg, 320.0, 1.0);

  let width = 320;
  let height = 160;
  let target = ctx.device.create_texture(&wgpu::TextureDescriptor {
    label: Some("test_overlay_webcam_target"),
    size: wgpu::Extent3d {
      width,
      height,
      depth_or_array_layers: 1,
    },
    mip_level_count: 1,
    sample_count: 1,
    dimension: wgpu::TextureDimension::D2,
    format,
    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    view_formats: &[],
  });
  let view = target.create_view(&wgpu::TextureViewDescriptor::default());

  let params = OverlayFrameParams::from_config(
    &cfg,
    1.0,
    0.0,
    PlaybackState::Paused,
    ProgressStats::default(),
    true,
    false,
    RectI32 {
      x: 286,
      y: 6,
      width: 28,
      height: 20,
    },
  );

  // Underlay pass: webcam behind scrim (green shows through scrim at center).
  let underlay_cfg = WebcamConfig {
    mode: WebcamMode::Underlay,
    dim_opacity: 0.25,
    blur_strength: 0.0,
    ..WebcamConfig::default()
  };
  let cmds = overlay
    .encode_frame_commands_with_webcam(
      &ctx,
      &view,
      width,
      height,
      params,
      Some((&webcam, &underlay_cfg)),
      |_| Vec::new(),
      |_| {},
    )
    .expect("Underlay encode_frame_commands_with_webcam must succeed");
  ctx.queue.submit(cmds);
  let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());

  let center_underlay = read_texture_pixel_bgra(&ctx, &target, width, height, 160, 100);
  assert!(
    center_underlay[1] > 60 && center_underlay[1] > center_underlay[0] + 40,
    "expected green Underlay webcam visible through blended scrim, got BGRA {:?}",
    center_underlay
  );

  // Docked PiP pass: dark scrim on left text side, bright green docked PiP on Right side, HUD runs on top.
  let pip_cfg = WebcamConfig {
    mode: WebcamMode::Pip,
    pip_side: PipSide::Right,
    pip_scale: 0.35,
    ..WebcamConfig::default()
  };
  let hud_order = std::cell::RefCell::new(Vec::new());
  let cmds = overlay
    .encode_frame_commands_with_webcam(
      &ctx,
      &view,
      width,
      height,
      params,
      Some((&webcam, &pip_cfg)),
      |_| {
        hud_order.borrow_mut().push("prepare");
        Vec::new()
      },
      |_| {
        hud_order.borrow_mut().push("render");
      },
    )
    .expect("PiP encode_frame_commands_with_webcam must succeed");
  assert_eq!(*hud_order.borrow(), vec!["prepare", "render"]);
  ctx.queue.submit(cmds);
  let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());

  let docked_right =
    compute_docked_pip_layout(width as f32, height as f32, PipSide::Right, 0.35, 24.0);
  assert!(
    docked_right.text_left_logical + docked_right.text_wrap_width_logical
      < docked_right.pip_rect_logical[0],
    "docked right PiP must never overlap script text bounds: {docked_right:?}"
  );
  let pip_rect = docked_right.pip_rect_logical;
  let pip_cx = (pip_rect[0] + pip_rect[2] * 0.5) as u32;
  let pip_cy = (pip_rect[1] + pip_rect[3] * 0.5) as u32;
  let text_side_px = read_texture_pixel_bgra(&ctx, &target, width, height, 60, 100);
  let corner_pip = read_texture_pixel_bgra(&ctx, &target, width, height, pip_cx, pip_cy);
  assert!(
    text_side_px[1] < 15 && text_side_px[3] >= 180,
    "expected dark scrim in script column beside Docked PiP, got BGRA {:?}",
    text_side_px
  );
  assert!(
    corner_pip[1] > 180 && corner_pip[3] == 255,
    "expected bright green Docked PiP at Right ({pip_cx},{pip_cy}), got BGRA {:?}",
    corner_pip
  );

  // Detached pass: overlay skips drawing webcam (Detached renders in its own standalone window).
  let detached_cfg = WebcamConfig {
    mode: WebcamMode::Detached,
    ..WebcamConfig::default()
  };
  let cmds = overlay
    .encode_frame_commands_with_webcam(
      &ctx,
      &view,
      width,
      height,
      params,
      Some((&webcam, &detached_cfg)),
      |_| Vec::new(),
      |_| {},
    )
    .expect("Detached encode_frame_commands_with_webcam must succeed");
  ctx.queue.submit(cmds);
  let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());

  let corner_detached = read_texture_pixel_bgra(&ctx, &target, width, height, pip_cx, pip_cy);
  assert!(
    corner_detached[1] < 15 && corner_detached[3] >= 180,
    "expected dark overlay scrim with WebcamMode::Detached, got BGRA {:?}",
    corner_detached
  );

  // Off pass: webcam ignored even when frame is uploaded.
  let off_cfg = WebcamConfig {
    mode: WebcamMode::Off,
    ..WebcamConfig::default()
  };
  let cmds = overlay
    .encode_frame_commands_with_webcam(
      &ctx,
      &view,
      width,
      height,
      params,
      Some((&webcam, &off_cfg)),
      |_| Vec::new(),
      |_| {},
    )
    .expect("Off encode_frame_commands_with_webcam must succeed");
  ctx.queue.submit(cmds);
  let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());

  let corner_off = read_texture_pixel_bgra(&ctx, &target, width, height, pip_cx, pip_cy);
  assert!(
    corner_off[1] < 15 && corner_off[3] >= 180,
    "expected dark scrim with WebcamMode::Off, got BGRA {:?}",
    corner_off
  );
}
