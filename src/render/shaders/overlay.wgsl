struct OverlayUniforms {
  bg_rgba: vec4<f32>,
  reading_line_rgba: vec4<f32>,
  corner_pill_rgba: vec4<f32>,
  border_rgba: vec4<f32>,
  corner_pill_rect_px: vec4<f32>,
  surface_size_px: vec2<f32>,
  reading_line_y_px: f32,
  corner_radius_px: f32,
  // x: click_through (0/1), y: mirror_h (0/1), z: mirror_v (0/1), w: eyeline_guide (0/1)
  flags: vec4<u32>,
};

struct FullscreenOut {
  @builtin(position) position: vec4<f32>,
  @location(0) uv: vec2<f32>,
};

@group(0) @binding(0)
var<uniform> u: OverlayUniforms;

@group(1) @binding(0)
var text_texture: texture_2d<f32>;

@group(1) @binding(1)
var text_sampler: sampler;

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

fn rounded_rect_dist(px: vec2<f32>) -> f32 {
  let half_size = max(u.surface_size_px * 0.5 - vec2<f32>(1.0, 1.0), vec2<f32>(1.0, 1.0));
  let center = u.surface_size_px * 0.5;
  return sd_rounded_box(px - center, half_size, u.corner_radius_px);
}

fn rounded_rect_mask(px: vec2<f32>) -> f32 {
  let dist = rounded_rect_dist(px);
  return 1.0 - smoothstep(-0.75, 0.75, dist);
}

fn over_premul(src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
  return src + dst * (1.0 - src.a);
}

// Background scrim pass: premultiplied rounded rect, subtle reading-line guide,
// and persistent corner-pill indicator when click-through mode is active.
@fragment
fn fs_scrim(in: FullscreenOut) -> @location(0) vec4<f32> {
  let px = in.uv * u.surface_size_px;
  let dist = rounded_rect_dist(px);
  let mask = 1.0 - smoothstep(-0.75, 0.75, dist);

  var out = u.bg_rgba * mask;

  let border_band = smoothstep(-2.0, -0.75, dist) * (1.0 - smoothstep(-0.75, 0.75, dist));
  out = over_premul(u.border_rgba * border_band, out);

  let dy_line = abs(px.y - u.reading_line_y_px);
  let line_core = 1.0 - smoothstep(1.25, 2.5, dy_line);
  let line_glow = (1.0 - smoothstep(2.0, 6.0, dy_line)) * 0.25;
  let line_alpha = min(1.0, line_core + line_glow) * mask;
  let horiz_env = smoothstep(0.0, 0.02, in.uv.x) * (1.0 - smoothstep(0.98, 1.0, in.uv.x));
  out = over_premul(u.reading_line_rgba * (line_alpha * horiz_env), out);

  if u.flags.x != 0u {
    let pill_pos = u.corner_pill_rect_px.xy;
    let pill_size = u.corner_pill_rect_px.zw;
    if pill_size.x > 0.0 && pill_size.y > 0.0 {
      let pill_center = pill_pos + pill_size * 0.5;
      let pill_dist = sd_rounded_box(px - pill_center, pill_size * 0.5, pill_size.y * 0.45);
      let pill_mask = 1.0 - smoothstep(-0.75, 0.75, pill_dist);
      out = over_premul(u.corner_pill_rgba * pill_mask, out);
    }
  }

  // Optional subtle top-center camera-lens eyeline notch.
  if u.flags.w != 0u {
    let dx = abs(px.x - u.surface_size_px.x * 0.5);
    let dy = px.y;
    let notch_h = max(8.0, u.surface_size_px.y * 0.035);
    let half_w = max(0.0, (notch_h - dy) * 0.9);
    let in_notch = select(0.0, 1.0 - smoothstep(half_w - 1.0, half_w + 0.5, dx), dy >= 0.0 && dy <= notch_h);
    out = over_premul(u.reading_line_rgba * (in_notch * 0.85 * mask), out);
  }

  return out;
}

// Post-text edge fade mask pass: fades top 10% (0.0..0.10) and bottom 10% (0.90..1.0)
// smoothly using smoothstep, and applies optional beam-splitter mirroring.
@fragment
fn fs_fade_composite(in: FullscreenOut) -> @location(0) vec4<f32> {
  var sample_uv = in.uv;
  if u.flags.y != 0u {
    sample_uv.x = 1.0 - sample_uv.x;
  }
  if u.flags.z != 0u {
    sample_uv.y = 1.0 - sample_uv.y;
  }

  let texel = textureSample(text_texture, text_sampler, sample_uv);
  let top_fade = smoothstep(0.0, 0.10, in.uv.y);
  let bottom_fade = 1.0 - smoothstep(0.90, 1.0, in.uv.y);
  let edge_fade = top_fade * bottom_fade;
  let mask = rounded_rect_mask(in.uv * u.surface_size_px);

  return texel * (edge_fade * mask);
}
