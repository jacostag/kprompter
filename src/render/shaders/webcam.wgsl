struct WebcamUniforms {
  dest_rect_px: vec4<f32>,
  surface_size_px: vec2<f32>,
  video_size_px: vec2<f32>,
  corner_radius_px: f32,
  dim_opacity: f32,
  blur_strength: f32,
  _pad: f32,
  // x: format (0 = NV12, 1 = RGBA8)
  // y: mirror_x (0/1)
  // z: is_srgb (0/1)
  // w: draw_border (0/1)
  flags: vec4<u32>,
};

struct FullscreenOut {
  @builtin(position) position: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@group(0) @binding(0)
var<uniform> u: WebcamUniforms;

@group(1) @binding(0)
var y_tex: texture_2d<f32>;

@group(1) @binding(1)
var uv_tex: texture_2d<f32>;

@group(1) @binding(2)
var rgba_tex: texture_2d<f32>;

@group(1) @binding(3)
var video_sampler: sampler;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> FullscreenOut {
  let uv = vec2<f32>(
    f32((vid << 1u) & 2u),
    f32(vid & 2u),
  );
  var out: FullscreenOut;
  out.position = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
  out.uv = uv;
  return out;
}

fn sd_rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
  let r = min(radius, min(half_size.x, half_size.y));
  let q = abs(p) - half_size + vec2<f32>(r, r);
  return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn srgb_channel_to_linear(c: f32) -> f32 {
  if c <= 0.04045 {
    return c / 12.92;
  }
  return pow((c + 0.055) / 1.055, 2.4);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
  return vec3<f32>(
    srgb_channel_to_linear(clamp(rgb.x, 0.0, 1.0)),
    srgb_channel_to_linear(clamp(rgb.y, 0.0, 1.0)),
    srgb_channel_to_linear(clamp(rgb.z, 0.0, 1.0)),
  );
}

fn cover_uv(local_uv: vec2<f32>, dest_size: vec2<f32>, video_size: vec2<f32>) -> vec2<f32> {
  let safe_dest = max(dest_size, vec2<f32>(1.0, 1.0));
  let safe_video = max(video_size, vec2<f32>(1.0, 1.0));
  let dest_aspect = safe_dest.x / safe_dest.y;
  let video_aspect = safe_video.x / safe_video.y;
  var scale = vec2<f32>(1.0, 1.0);
  if video_aspect > dest_aspect {
    scale.x = dest_aspect / video_aspect;
  } else if dest_aspect > video_aspect {
    scale.y = video_aspect / dest_aspect;
  }
  return clamp(
    (local_uv - vec2<f32>(0.5, 0.5)) * scale + vec2<f32>(0.5, 0.5),
    vec2<f32>(0.0, 0.0),
    vec2<f32>(1.0, 1.0),
  );
}

fn sample_video_srgb(uv: vec2<f32>) -> vec3<f32> {
  if u.flags.x != 0u {
    return textureSampleLevel(rgba_tex, video_sampler, uv, 0.0).rgb;
  }

  let y_raw = textureSampleLevel(y_tex, video_sampler, uv, 0.0).r;
  let uv_raw = textureSampleLevel(uv_tex, video_sampler, uv, 0.0).rg;

  let y = max(y_raw - 16.0 / 255.0, 0.0) * (255.0 / 219.0);
  let cb = (uv_raw.x - 128.0 / 255.0) * (255.0 / 224.0);
  let cr = (uv_raw.y - 128.0 / 255.0) * (255.0 / 224.0);

  if u.video_size_px.y >= 720.0 {
    // BT.709 limited-range YCbCr -> RGB for HD video frames.
    let r = y + 1.5748 * cr;
    let g = y - 0.187324 * cb - 0.468124 * cr;
    let b = y + 1.8556 * cb;
    return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
  }

  // BT.601 limited-range YCbCr -> RGB for SD video frames.
  let r = y + 1.402 * cr;
  let g = y - 0.344136 * cb - 0.714136 * cr;
  let b = y + 1.772 * cb;
  return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_webcam(in: FullscreenOut) -> @location(0) vec4<f32> {
  let rect_pos = u.dest_rect_px.xy;
  let rect_size = u.dest_rect_px.zw;
  let valid_rect = rect_size.x > 0.0 && rect_size.y > 0.0;
  let safe_rect_size = max(rect_size, vec2<f32>(1.0, 1.0));

  let px = in.uv * u.surface_size_px;
  var local_uv = (px - rect_pos) / safe_rect_size;
  if u.flags.y != 0u {
    local_uv.x = 1.0 - local_uv.x;
  }
  let base_uv = cover_uv(local_uv, safe_rect_size, u.video_size_px);

  var rgb = sample_video_srgb(base_uv);
  if u.blur_strength > 0.001 {
    let texel = 1.0 / max(u.video_size_px, vec2<f32>(1.0, 1.0));
    let step_uv = texel * (clamp(u.blur_strength, 0.0, 2.0) * 3.0);
    var acc = vec3<f32>(0.0, 0.0, 0.0);
    for (var dy: i32 = -1; dy <= 1; dy = dy + 1) {
      for (var dx: i32 = -1; dx <= 1; dx = dx + 1) {
        let tap_uv = clamp(
          base_uv + vec2<f32>(f32(dx), f32(dy)) * step_uv,
          vec2<f32>(0.0, 0.0),
          vec2<f32>(1.0, 1.0),
        );
        acc = acc + sample_video_srgb(tap_uv);
      }
    }
    rgb = acc / 9.0;
  }

  let dim = clamp(u.dim_opacity, 0.0, 1.0);
  rgb = rgb * (1.0 - dim);

  if u.flags.z != 0u {
    rgb = srgb_to_linear(rgb);
  }

  let rect_center = rect_pos + safe_rect_size * 0.5;
  let half_size = safe_rect_size * 0.5;
  let dist = sd_rounded_box(px - rect_center, half_size, u.corner_radius_px);
  let mask = select(0.0, 1.0 - smoothstep(-0.75, 0.75, dist), valid_rect);

  var out = vec4<f32>(rgb * mask, mask);

  if valid_rect && u.flags.w != 0u {
    let border_band = smoothstep(-2.0, -0.75, dist) * (1.0 - smoothstep(-0.75, 0.75, dist));
    var border_rgb = vec3<f32>(1.0, 1.0, 1.0);
    if u.flags.z != 0u {
      border_rgb = srgb_to_linear(border_rgb);
    }
    let border_alpha = 0.32 * border_band;
    let border_premul = vec4<f32>(border_rgb * border_alpha, border_alpha);
    out = border_premul + out * (1.0 - border_alpha);
  }

  return out;
}
