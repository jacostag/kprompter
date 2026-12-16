use std::borrow::Cow;

use bytemuck::{Pod, Zeroable};

use crate::config::{PipCorner, PipSide, WebcamConfig, WebcamMode};
use crate::render::WgpuContext;
use crate::video::{VideoFrameSlot, VideoPixelFormat};

const WEBCAM_WGSL: &str = include_str!("shaders/webcam.wgsl");
const OVERLAY_CORNER_RADIUS_LOGICAL_PX: f32 = 14.0;
const PIP_CORNER_RADIUS_LOGICAL_PX: f32 = 10.0;
const PIP_MARGIN_LOGICAL_PX: f32 = 12.0;
const DOCKED_PIP_MARGIN_LOGICAL_PX: f32 = 10.0;
const DOCKED_PIP_GAP_LOGICAL_PX: f32 = 14.0;
const DOCKED_TEXT_MIN_WIDTH_PX: f32 = 64.0;

/// Per-frame parameters controlling webcam underlay, docked PiP, or detached window placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WebcamDrawParams {
  pub mode: WebcamMode,
  pub surface_size_px: (u32, u32),
  pub scale: f32,
  pub mirror_x: bool,
  pub dim_opacity: f32,
  pub blur_strength: f32,
  pub pip_side: PipSide,
  pub pip_corner: PipCorner,
  pub pip_scale: f32,
}

impl WebcamDrawParams {
  /// Builds draw parameters from persistent [`WebcamConfig`] and current surface dimensions.
  pub fn from_config(cfg: &WebcamConfig, surface_size_px: (u32, u32), scale: f32) -> Self {
    Self {
      mode: cfg.mode,
      surface_size_px,
      scale,
      mirror_x: cfg.mirror_self_view,
      dim_opacity: cfg.dim_opacity,
      blur_strength: cfg.blur_strength,
      pip_side: cfg.pip_side,
      pip_corner: cfg.pip_corner,
      pip_scale: cfg.pip_scale,
    }
  }
}

/// Non-overlapping side-by-side layout splitting the overlay into a docked PiP camera panel
/// and a dedicated teleprompter text column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DockedPipLayout {
  /// `[x, y, width, height]` of the docked webcam panel in logical pixels.
  pub pip_rect_logical: [f32; 4],
  /// Logical left X coordinate of the teleprompter text column.
  pub text_left_logical: f32,
  /// Logical wrap width of the teleprompter text column (disjoint from `pip_rect_logical`).
  pub text_wrap_width_logical: f32,
}

/// Computes a non-overlapping side-by-side layout for [`WebcamMode::Pip`] so scrolling script text
/// wraps cleanly beside the camera panel on either [`PipSide::Left`] or [`PipSide::Right`].
pub fn compute_docked_pip_layout(
  logical_w: f32,
  logical_h: f32,
  pip_side: PipSide,
  pip_scale: f32,
  padding_x: f32,
) -> DockedPipLayout {
  let safe_w = if logical_w.is_finite() && logical_w > 0.0 {
    logical_w
  } else {
    780.0
  };
  let safe_h = if logical_h.is_finite() && logical_h > 0.0 {
    logical_h
  } else {
    260.0
  };
  let safe_pad = if padding_x.is_finite() && padding_x >= 0.0 {
    padding_x
  } else {
    0.0
  };
  let safe_scale = if pip_scale.is_finite() {
    pip_scale.clamp(0.18, 0.45)
  } else {
    0.32
  };

  let margin = DOCKED_PIP_MARGIN_LOGICAL_PX
    .min(safe_w * 0.08)
    .min(safe_h * 0.12);
  let gap = DOCKED_PIP_GAP_LOGICAL_PX.min(safe_w * 0.06);
  let max_pip_w = (safe_w - 2.0 * margin - gap - DOCKED_TEXT_MIN_WIDTH_PX).max(1.0);
  let pip_w = (safe_w * safe_scale)
    .clamp(96.0_f32.min(max_pip_w), max_pip_w)
    .max(1.0);
  let pip_h = (safe_h - 2.0 * margin).max(1.0);

  match pip_side {
    PipSide::Left => {
      let pip_rect_logical = [margin, margin, pip_w, pip_h];
      let text_left = margin + pip_w + gap;
      let right_pad = safe_pad.min((safe_w - text_left - DOCKED_TEXT_MIN_WIDTH_PX).max(0.0));
      let text_wrap = (safe_w - text_left - right_pad).max(DOCKED_TEXT_MIN_WIDTH_PX);
      DockedPipLayout {
        pip_rect_logical,
        text_left_logical: text_left,
        text_wrap_width_logical: text_wrap,
      }
    }
    PipSide::Right => {
      let pip_x = (safe_w - margin - pip_w).max(margin);
      let pip_rect_logical = [pip_x, margin, pip_w, pip_h];
      let max_left_pad = (pip_x - gap - DOCKED_TEXT_MIN_WIDTH_PX).max(0.0);
      let text_left = safe_pad.min(max_left_pad);
      let text_wrap = (pip_x - gap - text_left).max(DOCKED_TEXT_MIN_WIDTH_PX);
      DockedPipLayout {
        pip_rect_logical,
        text_left_logical: text_left,
        text_wrap_width_logical: text_wrap,
      }
    }
  }
}

/// Computes an inset, aspect-preserving `[x, y, width, height]` rectangle in physical pixels for
/// the Picture-in-Picture preview without ever overflowing `surface_size_px`.
pub fn compute_pip_rect_px(
  surface_size_px: (u32, u32),
  video_size_px: (u32, u32),
  corner: PipCorner,
  pip_scale: f32,
  scale: f32,
) -> [f32; 4] {
  if surface_size_px.0 == 0 || surface_size_px.1 == 0 {
    return [0.0, 0.0, 0.0, 0.0];
  }

  let surf_w = surface_size_px.0 as f32;
  let surf_h = surface_size_px.1 as f32;
  let safe_scale = if scale.is_finite() && scale > 0.0 {
    scale
  } else {
    1.0
  };
  let safe_pip_scale = if pip_scale.is_finite() {
    pip_scale.clamp(0.10, 0.85)
  } else {
    0.32
  };
  let aspect = if video_size_px.0 > 0 && video_size_px.1 > 0 {
    (video_size_px.0 as f32 / video_size_px.1 as f32).clamp(0.25, 4.0)
  } else {
    16.0 / 9.0
  };

  let margin = (PIP_MARGIN_LOGICAL_PX * safe_scale)
    .min(surf_w * 0.15)
    .min(surf_h * 0.15);
  let avail_w = (surf_w - 2.0 * margin).max(1.0);
  let avail_h = (surf_h - 2.0 * margin).max(1.0);

  let mut pip_h = (surf_h * safe_pip_scale).max(1.0);
  let mut pip_w = pip_h * aspect;
  if pip_w > avail_w {
    pip_w = avail_w;
    pip_h = pip_w / aspect;
  }
  if pip_h > avail_h {
    pip_h = avail_h;
    pip_w = pip_h * aspect;
  }
  pip_w = pip_w.clamp(1.0, avail_w);
  pip_h = pip_h.clamp(1.0, avail_h);

  let x = match corner {
    PipCorner::TopLeft | PipCorner::BottomLeft => margin,
    PipCorner::TopRight | PipCorner::BottomRight => (surf_w - margin - pip_w).max(margin),
  };
  let y = match corner {
    PipCorner::TopLeft | PipCorner::TopRight => margin,
    PipCorner::BottomLeft | PipCorner::BottomRight => (surf_h - margin - pip_h).max(margin),
  };

  [x, y, pip_w, pip_h]
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct WebcamUniforms {
  dest_rect_px: [f32; 4],
  surface_size_px: [f32; 2],
  video_size_px: [f32; 2],
  corner_radius_px: f32,
  dim_opacity: f32,
  blur_strength: f32,
  _pad: f32,
  flags: [u32; 4],
}

struct WebcamTextures {
  width: u32,
  height: u32,
  format: VideoPixelFormat,
  y_tex: wgpu::Texture,
  uv_tex: wgpu::Texture,
  rgba_tex: wgpu::Texture,
  bind_group: wgpu::BindGroup,
}

/// GPU renderer for `NV12` (`R8Unorm` + `Rg8Unorm`) and `RGBA8` webcam textures via `Queue::write_texture`.
pub struct WebcamRenderer {
  uniform_buffer: wgpu::Buffer,
  uniform_bind_group: wgpu::BindGroup,
  texture_bgl: wgpu::BindGroupLayout,
  sampler: wgpu::Sampler,
  pipeline: wgpu::RenderPipeline,
  textures: Option<WebcamTextures>,
  last_uploaded_seq: u64,
  video_width: u32,
  video_height: u32,
  active_format: Option<VideoPixelFormat>,
  is_srgb: bool,
}

impl WebcamRenderer {
  /// Builds the webcam shader pipeline targeting `target_format` without pre-allocating frame textures.
  pub fn new(ctx: &WgpuContext, target_format: wgpu::TextureFormat) -> Self {
    let shader = ctx
      .device
      .create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("kprompter_webcam_shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(WEBCAM_WGSL)),
      });

    let uniform_buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
      label: Some("kprompter_webcam_uniforms"),
      size: std::mem::size_of::<WebcamUniforms>() as u64,
      usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
      mapped_at_creation: false,
    });

    let uniform_bgl = ctx
      .device
      .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kprompter_webcam_uniform_bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
          binding: 0,
          visibility: wgpu::ShaderStages::FRAGMENT,
          ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: std::num::NonZeroU64::new(
              std::mem::size_of::<WebcamUniforms>() as u64
            ),
          },
          count: None,
        }],
      });

    let uniform_bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
      label: Some("kprompter_webcam_uniform_bg"),
      layout: &uniform_bgl,
      entries: &[wgpu::BindGroupEntry {
        binding: 0,
        resource: uniform_buffer.as_entire_binding(),
      }],
    });

    let texture_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
      binding,
      visibility: wgpu::ShaderStages::FRAGMENT,
      ty: wgpu::BindingType::Texture {
        sample_type: wgpu::TextureSampleType::Float { filterable: true },
        view_dimension: wgpu::TextureViewDimension::D2,
        multisampled: false,
      },
      count: None,
    };

    let texture_bgl = ctx
      .device
      .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kprompter_webcam_texture_bgl"),
        entries: &[
          texture_entry(0),
          texture_entry(1),
          texture_entry(2),
          wgpu::BindGroupLayoutEntry {
            binding: 3,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
          },
        ],
      });

    let sampler = ctx.device.create_sampler(&wgpu::SamplerDescriptor {
      label: Some("kprompter_webcam_sampler"),
      address_mode_u: wgpu::AddressMode::ClampToEdge,
      address_mode_v: wgpu::AddressMode::ClampToEdge,
      address_mode_w: wgpu::AddressMode::ClampToEdge,
      mag_filter: wgpu::FilterMode::Linear,
      min_filter: wgpu::FilterMode::Linear,
      ..Default::default()
    });

    let pipeline_layout = ctx
      .device
      .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kprompter_webcam_pipeline_layout"),
        bind_group_layouts: &[Some(&uniform_bgl), Some(&texture_bgl)],
        immediate_size: 0,
      });

    let pipeline = ctx
      .device
      .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("kprompter_webcam_pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
          module: &shader,
          entry_point: Some("vs_fullscreen"),
          buffers: &[],
          compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
          module: &shader,
          entry_point: Some("fs_webcam"),
          targets: &[Some(wgpu::ColorTargetState {
            format: target_format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
          })],
          compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
      });

    Self {
      uniform_buffer,
      uniform_bind_group,
      texture_bgl,
      sampler,
      pipeline,
      textures: None,
      last_uploaded_seq: 0,
      video_width: 0,
      video_height: 0,
      active_format: None,
      is_srgb: target_format.is_srgb(),
    }
  }

  /// Uploads the latest frame from `slot` via `Queue::write_texture` only if `latest_seq` changed.
  ///
  /// Returns `true` when a new frame was uploaded to the GPU.
  pub fn upload_if_changed(&mut self, ctx: &WgpuContext, slot: &VideoFrameSlot) -> bool {
    let latest_seq = slot.latest_seq();
    if latest_seq == 0 {
      if self.last_uploaded_seq != 0 {
        self.clear_frame_state();
      }
      return false;
    }
    if latest_seq == self.last_uploaded_seq {
      return false;
    }

    let mut uploaded_meta = None;
    let outcome = slot.with_latest_frame(|frame| {
      if frame.width == 0 || frame.height == 0 || frame.seq == 0 {
        return false;
      }
      if frame.seq == self.last_uploaded_seq {
        return false;
      }

      let w = frame.width;
      let h = frame.height;
      match frame.format {
        VideoPixelFormat::Nv12 => {
          let Some(y_len) = (w as usize).checked_mul(h as usize) else {
            return false;
          };
          let uv_w = w.div_ceil(2);
          let uv_h = h.div_ceil(2);
          let uv_row_bytes = uv_w * 2;
          let Some(uv_len) = (uv_row_bytes as usize).checked_mul(uv_h as usize) else {
            return false;
          };
          if frame.y_plane.len() < y_len || frame.uv_plane.len() < uv_len {
            return false;
          }

          let tex = Self::ensure_textures_inner(
            &mut self.textures,
            &ctx.device,
            &self.texture_bgl,
            &self.sampler,
            w,
            h,
            VideoPixelFormat::Nv12,
          );
          ctx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
              texture: &tex.y_tex,
              mip_level: 0,
              origin: wgpu::Origin3d::ZERO,
              aspect: wgpu::TextureAspect::All,
            },
            &frame.y_plane[..y_len],
            wgpu::TexelCopyBufferLayout {
              offset: 0,
              bytes_per_row: Some(w),
              rows_per_image: Some(h),
            },
            wgpu::Extent3d {
              width: w,
              height: h,
              depth_or_array_layers: 1,
            },
          );
          ctx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
              texture: &tex.uv_tex,
              mip_level: 0,
              origin: wgpu::Origin3d::ZERO,
              aspect: wgpu::TextureAspect::All,
            },
            &frame.uv_plane[..uv_len],
            wgpu::TexelCopyBufferLayout {
              offset: 0,
              bytes_per_row: Some(uv_row_bytes),
              rows_per_image: Some(uv_h),
            },
            wgpu::Extent3d {
              width: uv_w,
              height: uv_h,
              depth_or_array_layers: 1,
            },
          );
          uploaded_meta = Some((frame.seq, w, h, VideoPixelFormat::Nv12));
          true
        }
        VideoPixelFormat::Rgba8 => {
          let Some(row_bytes) = w.checked_mul(4) else {
            return false;
          };
          let Some(rgba_len) = (row_bytes as usize).checked_mul(h as usize) else {
            return false;
          };
          if frame.rgba.len() < rgba_len {
            return false;
          }

          let tex = Self::ensure_textures_inner(
            &mut self.textures,
            &ctx.device,
            &self.texture_bgl,
            &self.sampler,
            w,
            h,
            VideoPixelFormat::Rgba8,
          );
          ctx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
              texture: &tex.rgba_tex,
              mip_level: 0,
              origin: wgpu::Origin3d::ZERO,
              aspect: wgpu::TextureAspect::All,
            },
            &frame.rgba[..rgba_len],
            wgpu::TexelCopyBufferLayout {
              offset: 0,
              bytes_per_row: Some(row_bytes),
              rows_per_image: Some(h),
            },
            wgpu::Extent3d {
              width: w,
              height: h,
              depth_or_array_layers: 1,
            },
          );
          uploaded_meta = Some((frame.seq, w, h, VideoPixelFormat::Rgba8));
          true
        }
      }
    });

    if outcome == Some(true)
      && let Some((seq, w, h, fmt)) = uploaded_meta
    {
      self.last_uploaded_seq = seq;
      self.video_width = w;
      self.video_height = h;
      self.active_format = Some(fmt);
      return true;
    }

    if outcome.is_none() && self.last_uploaded_seq != 0 {
      self.clear_frame_state();
    }
    false
  }

  /// Returns `true` when at least one video frame is currently uploaded on the GPU.
  pub fn has_frame(&self) -> bool {
    self.textures.is_some() && self.last_uploaded_seq > 0
  }

  /// Returns the sequence number of the last uploaded video frame (`0` when empty).
  pub fn last_uploaded_seq(&self) -> u64 {
    self.last_uploaded_seq
  }

  /// Returns the uploaded video frame dimensions `(width, height)`, if a frame is loaded.
  pub fn video_size(&self) -> Option<(u32, u32)> {
    self
      .has_frame()
      .then_some((self.video_width, self.video_height))
  }

  /// Returns the uploaded pixel format, if a frame is loaded.
  pub fn active_format(&self) -> Option<VideoPixelFormat> {
    self.has_frame().then_some(self.active_format).flatten()
  }

  /// Writes updated shader uniforms for the active [`WebcamMode`], surface size, and effects.
  pub fn prepare_uniforms(&self, ctx: &WgpuContext, params: WebcamDrawParams) {
    let safe_scale = if params.scale.is_finite() && params.scale > 0.0 {
      params.scale
    } else {
      1.0
    };
    let surf_w = params.surface_size_px.0.max(1) as f32;
    let surf_h = params.surface_size_px.1.max(1) as f32;
    let has_surface = params.surface_size_px.0 > 0 && params.surface_size_px.1 > 0;

    let video_size_px = if self.video_width > 0 && self.video_height > 0 {
      [self.video_width as f32, self.video_height as f32]
    } else {
      [1.0, 1.0]
    };

    let (dest_rect_px, corner_radius_px, dim_opacity, blur_strength, draw_border) = if !has_surface
    {
      ([0.0, 0.0, 0.0, 0.0], 0.0, 0.0, 0.0, 0u32)
    } else {
      match params.mode {
        WebcamMode::Off => ([0.0, 0.0, 0.0, 0.0], 0.0, 0.0, 0.0, 0u32),
        WebcamMode::Underlay => {
          let rect = if params.surface_size_px.0 > 2 && params.surface_size_px.1 > 2 {
            [1.0, 1.0, surf_w - 2.0, surf_h - 2.0]
          } else {
            [0.0, 0.0, surf_w, surf_h]
          };
          let dim = if params.dim_opacity.is_finite() {
            params.dim_opacity.clamp(0.0, 1.0)
          } else {
            0.35
          };
          let blur = if params.blur_strength.is_finite() {
            params.blur_strength.clamp(0.0, 1.0)
          } else {
            0.0
          };
          (
            rect,
            OVERLAY_CORNER_RADIUS_LOGICAL_PX * safe_scale,
            dim,
            blur,
            0u32,
          )
        }
        WebcamMode::Pip => {
          let logical_w = surf_w / safe_scale;
          let logical_h = surf_h / safe_scale;
          let layout =
            compute_docked_pip_layout(logical_w, logical_h, params.pip_side, params.pip_scale, 0.0);
          let rect = [
            layout.pip_rect_logical[0] * safe_scale,
            layout.pip_rect_logical[1] * safe_scale,
            layout.pip_rect_logical[2] * safe_scale,
            layout.pip_rect_logical[3] * safe_scale,
          ];
          let max_r = rect[2].min(rect[3]) * 0.25;
          let radius = (PIP_CORNER_RADIUS_LOGICAL_PX * safe_scale).min(max_r);
          (rect, radius, 0.0, 0.0, 1u32)
        }
        WebcamMode::Detached => ([0.0, 0.0, surf_w, surf_h], 0.0, 0.0, 0.0, 0u32),
      }
    };

    let format_flag = match self.active_format {
      Some(VideoPixelFormat::Rgba8) => 1u32,
      Some(VideoPixelFormat::Nv12) | None => 0u32,
    };

    let uniforms = WebcamUniforms {
      dest_rect_px,
      surface_size_px: [surf_w, surf_h],
      video_size_px,
      corner_radius_px,
      dim_opacity,
      blur_strength,
      _pad: 0.0,
      flags: [
        format_flag,
        u32::from(params.mirror_x),
        u32::from(self.is_srgb),
        draw_border,
      ],
    };

    ctx
      .queue
      .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
  }

  /// Draws the uploaded webcam frame inside an active render pass (no-op when no frame is loaded).
  pub fn render(&self, rpass: &mut wgpu::RenderPass<'_>) {
    let Some(textures) = &self.textures else {
      return;
    };
    if self.last_uploaded_seq == 0 {
      return;
    }

    rpass.set_pipeline(&self.pipeline);
    rpass.set_bind_group(0, &self.uniform_bind_group, &[]);
    rpass.set_bind_group(1, &textures.bind_group, &[]);
    rpass.draw(0..3, 0..1);
  }

  fn clear_frame_state(&mut self) {
    self.last_uploaded_seq = 0;
    self.video_width = 0;
    self.video_height = 0;
    self.active_format = None;
    self.textures = None;
  }

  fn ensure_textures_inner<'a>(
    textures: &'a mut Option<WebcamTextures>,
    device: &wgpu::Device,
    texture_bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
    format: VideoPixelFormat,
  ) -> &'a WebcamTextures {
    let matches = textures
      .as_ref()
      .is_some_and(|t| t.width == width && t.height == height && t.format == format);
    if !matches {
      let (y_size, uv_size, rgba_size) = match format {
        VideoPixelFormat::Nv12 => (
          (width, height),
          (width.div_ceil(2), height.div_ceil(2)),
          (1, 1),
        ),
        VideoPixelFormat::Rgba8 => ((1, 1), (1, 1), (width, height)),
      };

      let create_tex = |label: &str, (w, h): (u32, u32), tex_format: wgpu::TextureFormat| {
        device.create_texture(&wgpu::TextureDescriptor {
          label: Some(label),
          size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
          },
          mip_level_count: 1,
          sample_count: 1,
          dimension: wgpu::TextureDimension::D2,
          format: tex_format,
          usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
          view_formats: &[],
        })
      };

      let y_tex = create_tex("kprompter_webcam_y", y_size, wgpu::TextureFormat::R8Unorm);
      let uv_tex = create_tex(
        "kprompter_webcam_uv",
        uv_size,
        wgpu::TextureFormat::Rg8Unorm,
      );
      let rgba_tex = create_tex(
        "kprompter_webcam_rgba",
        rgba_size,
        wgpu::TextureFormat::Rgba8Unorm,
      );

      let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
      let uv_view = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
      let rgba_view = rgba_tex.create_view(&wgpu::TextureViewDescriptor::default());

      let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kprompter_webcam_texture_bg"),
        layout: texture_bgl,
        entries: &[
          wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&y_view),
          },
          wgpu::BindGroupEntry {
            binding: 1,
            resource: wgpu::BindingResource::TextureView(&uv_view),
          },
          wgpu::BindGroupEntry {
            binding: 2,
            resource: wgpu::BindingResource::TextureView(&rgba_view),
          },
          wgpu::BindGroupEntry {
            binding: 3,
            resource: wgpu::BindingResource::Sampler(sampler),
          },
        ],
      });

      *textures = Some(WebcamTextures {
        width,
        height,
        format,
        y_tex,
        uv_tex,
        rgba_tex,
        bind_group,
      });
    }

    textures.as_ref().expect("webcam textures initialized")
  }
}
