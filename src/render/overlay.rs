use std::borrow::Cow;

use bytemuck::{Pod, Zeroable};
use glyphon::{
  Attrs, Buffer, Cache, Color, ColorMode, Family, FontSystem, Metrics, Resolution, Shaping, Style,
  SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport, Weight, Wrap,
};

use crate::config::{AppConfig, PipSide, ThemePreset, WebcamConfig, WebcamMode};
use crate::playback::{PlaybackState, ProgressStats};
use crate::render::webcam::{WebcamDrawParams, WebcamRenderer, compute_docked_pip_layout};
use crate::render::{ConfiguredSurface, RenderError, WgpuContext};
use crate::script::{BlockKind, ScriptDocument, StyleFlags, heading_scale};
use crate::wayland::input_region::RectI32;

/// Prompt displayed when no script content is currently loaded.
pub const EMPTY_SCRIPT_PROMPT: &str = "Drop a .md file, paste from clipboard, or open Settings (S)";

const OVERLAY_WGSL: &str = include_str!("shaders/overlay.wgsl");
const CORNER_RADIUS_LOGICAL_PX: f32 = 14.0;
const MIN_TEXT_WRAP_WIDTH: f32 = 64.0;

/// Premultiplied surface colors and straight sRGB text palette derived from [`ThemePreset`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemePalette {
  /// Premultiplied background RGBA `[r * a, g * a, b * a, a]`.
  pub bg_rgba: [f32; 4],
  /// Body text color in straight `[r, g, b, a]` bytes.
  pub text_rgba: [u8; 4],
  /// Primary heading (`H1`) color in straight `[r, g, b, a]` bytes.
  pub heading_rgba: [u8; 4],
  /// Subheading (`H2`–`H6`) color in straight `[r, g, b, a]` bytes.
  pub subheading_rgba: [u8; 4],
  /// Body bold (`**text**`) color in straight `[r, g, b, a]` bytes.
  pub bold_rgba: [u8; 4],
  /// Body italic (`*text*`) color in straight `[r, g, b, a]` bytes.
  pub italic_rgba: [u8; 4],
  /// Body bold-italic (`***text***`) color in straight `[r, g, b, a]` bytes.
  pub bold_italic_rgba: [u8; 4],
  /// Stage cue (`[...]`, cue blockquotes) color in straight `[r, g, b, a]` bytes.
  pub cue_rgba: [u8; 4],
  /// Muted UI text (progress/ETA, empty prompt, rules) in straight `[r, g, b, a]` bytes.
  pub muted_rgba: [u8; 4],
  /// Countdown timer digit color in straight `[r, g, b, a]` bytes.
  pub countdown_rgba: [u8; 4],
  /// Premultiplied reading-line horizontal marker RGBA.
  pub reading_line_rgba: [f32; 4],
  /// Premultiplied click-through corner pill RGBA.
  pub corner_pill_rgba: [f32; 4],
  /// Premultiplied subtle outer border RGBA.
  pub border_rgba: [f32; 4],
}

/// Computes theme colors and premultiplied background RGBA for `preset`, `opacity`, and optional custom `text_color`.
pub fn theme_palette_with_text_color(
  preset: ThemePreset,
  opacity: f32,
  text_color: Option<[u8; 3]>,
) -> ThemePalette {
  let mut palette = theme_palette(preset, opacity);
  if let Some([r, g, b]) = text_color {
    let rgba = [r, g, b, 0xFF];
    palette.text_rgba = rgba;
    palette.bold_rgba = rgba;
    palette.italic_rgba = rgba;
    palette.bold_italic_rgba = rgba;
  }
  palette
}

/// Computes the full text and Markdown style palette from [`AppConfig`].
pub fn theme_palette_for_config(cfg: &AppConfig) -> ThemePalette {
  let mut palette =
    theme_palette_with_text_color(cfg.theme, cfg.background_opacity, cfg.text_color);
  if let Some([r, g, b]) = cfg.heading_color {
    palette.heading_rgba = [r, g, b, 0xFF];
  }
  if let Some([r, g, b]) = cfg.subheading_color {
    palette.subheading_rgba = [r, g, b, 0xFF];
  }
  if let Some([r, g, b]) = cfg.bold_color {
    palette.bold_rgba = [r, g, b, 0xFF];
  }
  if let Some([r, g, b]) = cfg.italic_color {
    palette.italic_rgba = [r, g, b, 0xFF];
  }
  if let Some([r, g, b]) = cfg.bold_italic_color {
    palette.bold_italic_rgba = [r, g, b, 0xFF];
  }
  palette
}

/// Computes theme colors and premultiplied background RGBA for `preset` and `opacity` (`0.0..=1.0`).
pub fn theme_palette(preset: ThemePreset, opacity: f32) -> ThemePalette {
  let alpha = if opacity.is_finite() {
    opacity.clamp(0.0, 1.0)
  } else {
    0.78
  };

  match preset {
    ThemePreset::DarkTranslucent => ThemePalette {
      bg_rgba: premul([0.0, 0.0, 0.0], alpha),
      text_rgba: [0xF5, 0xF5, 0xF5, 0xFF],
      heading_rgba: [0xFF, 0xD1, 0x66, 0xFF],
      subheading_rgba: [0xFF, 0xD1, 0x66, 0xFF],
      bold_rgba: [0xF5, 0xF5, 0xF5, 0xFF],
      italic_rgba: [0xF5, 0xF5, 0xF5, 0xFF],
      bold_italic_rgba: [0xF5, 0xF5, 0xF5, 0xFF],
      cue_rgba: [0x7D, 0xD3, 0xFC, 0xEE],
      muted_rgba: [0xB8, 0xC0, 0xCC, 0xD8],
      countdown_rgba: [0xEF, 0x44, 0x44, 0xFF],
      reading_line_rgba: premul([1.0, 0.8196, 0.40], 0.78),
      corner_pill_rgba: premul([0.96, 0.96, 0.96], 0.55),
      border_rgba: premul([1.0, 1.0, 1.0], 0.14),
    },
    ThemePreset::Light => ThemePalette {
      bg_rgba: premul([0.9725, 0.9804, 0.9882], alpha),
      text_rgba: [0x11, 0x18, 0x27, 0xFF],
      heading_rgba: [0xB4, 0x53, 0x09, 0xFF],
      subheading_rgba: [0xB4, 0x53, 0x09, 0xFF],
      bold_rgba: [0x11, 0x18, 0x27, 0xFF],
      italic_rgba: [0x11, 0x18, 0x27, 0xFF],
      bold_italic_rgba: [0x11, 0x18, 0x27, 0xFF],
      cue_rgba: [0x03, 0x69, 0xA1, 0xFF],
      muted_rgba: [0x4B, 0x55, 0x63, 0xE0],
      countdown_rgba: [0xDC, 0x26, 0x26, 0xFF],
      reading_line_rgba: premul([0.8510, 0.4667, 0.0235], 0.72),
      corner_pill_rgba: premul([0.0667, 0.0941, 0.1529], 0.45),
      border_rgba: premul([0.0667, 0.0941, 0.1529], 0.16),
    },
    ThemePreset::ChromaGreen => ThemePalette {
      bg_rgba: premul([0.0, 0.6941, 0.2510], alpha),
      text_rgba: [0xFF, 0xFF, 0xFF, 0xFF],
      heading_rgba: [0xFF, 0xD1, 0x66, 0xFF],
      subheading_rgba: [0xFF, 0xD1, 0x66, 0xFF],
      bold_rgba: [0xFF, 0xFF, 0xFF, 0xFF],
      italic_rgba: [0xFF, 0xFF, 0xFF, 0xFF],
      bold_italic_rgba: [0xFF, 0xFF, 0xFF, 0xFF],
      cue_rgba: [0xBA, 0xE6, 0xFD, 0xFF],
      muted_rgba: [0xF1, 0xF5, 0xF9, 0xE6],
      countdown_rgba: [0xEF, 0x44, 0x44, 0xFF],
      reading_line_rgba: premul([1.0, 0.85, 0.30], 0.78),
      corner_pill_rgba: premul([1.0, 1.0, 1.0], 0.50),
      border_rgba: premul([1.0, 1.0, 1.0], 0.18),
    },
    ThemePreset::ChromaBlue => ThemePalette {
      bg_rgba: premul([0.0, 0.2784, 0.7333], alpha),
      text_rgba: [0xFF, 0xFF, 0xFF, 0xFF],
      heading_rgba: [0xFF, 0xD1, 0x66, 0xFF],
      subheading_rgba: [0xFF, 0xD1, 0x66, 0xFF],
      bold_rgba: [0xFF, 0xFF, 0xFF, 0xFF],
      italic_rgba: [0xFF, 0xFF, 0xFF, 0xFF],
      bold_italic_rgba: [0xFF, 0xFF, 0xFF, 0xFF],
      cue_rgba: [0x99, 0xF6, 0xE4, 0xFF],
      muted_rgba: [0xE2, 0xE8, 0xF0, 0xE6],
      countdown_rgba: [0xEF, 0x44, 0x44, 0xFF],
      reading_line_rgba: premul([1.0, 0.85, 0.30], 0.78),
      corner_pill_rgba: premul([1.0, 1.0, 1.0], 0.50),
      border_rgba: premul([1.0, 1.0, 1.0], 0.18),
    },
  }
}

fn premul(rgb: [f32; 3], alpha: f32) -> [f32; 4] {
  [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha]
}

/// Computes the logical font size for the centered red countdown digit.
pub(crate) fn countdown_font_size(logical_h: f32) -> f32 {
  let safe_h = if logical_h.is_finite() {
    logical_h.max(0.0)
  } else {
    260.0
  };
  (safe_h * 0.68).clamp(72.0, 220.0)
}

fn srgb_channel_to_linear(c: f32) -> f32 {
  if c <= 0.04045 {
    c / 12.92
  } else {
    ((c + 0.055) / 1.055).powf(2.4)
  }
}

fn premul_srgb_to_linear(rgba: [f32; 4]) -> [f32; 4] {
  let a = rgba[3];
  if a <= 0.0 {
    return [0.0, 0.0, 0.0, 0.0];
  }
  let r = srgb_channel_to_linear((rgba[0] / a).clamp(0.0, 1.0)) * a;
  let g = srgb_channel_to_linear((rgba[1] / a).clamp(0.0, 1.0)) * a;
  let b = srgb_channel_to_linear((rgba[2] / a).clamp(0.0, 1.0)) * a;
  [r, g, b, a]
}

fn to_glyphon_color(rgba: [u8; 4]) -> Color {
  Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3])
}

fn resolve_family(name: &str) -> Family<'_> {
  let trimmed = name.trim();
  if trimmed.is_empty()
    || trimmed.eq_ignore_ascii_case("sans")
    || trimmed.eq_ignore_ascii_case("sans-serif")
  {
    Family::SansSerif
  } else if trimmed.eq_ignore_ascii_case("serif") {
    Family::Serif
  } else if trimmed.eq_ignore_ascii_case("monospace") || trimmed.eq_ignore_ascii_case("mono") {
    Family::Monospace
  } else {
    Family::Name(trimmed)
  }
}

/// Formats progress percentage and estimated remaining time (e.g. `"42% • ~2:15 left"`).
pub fn format_progress_eta(stats: ProgressStats) -> String {
  let pct = if stats.fraction.is_finite() {
    (stats.fraction.clamp(0.0, 1.0) * 100.0).round() as u32
  } else {
    0
  };
  let mins = stats.remaining_seconds / 60;
  let secs = stats.remaining_seconds % 60;
  format!("{pct}% \u{2022} ~{mins}:{secs:02} left")
}

/// Formats the bottom-right overlay footer status text (Voice Sync state + completion/ETA).
pub fn format_overlay_footer_status(params: &OverlayFrameParams) -> String {
  let eta_text = format_progress_eta(params.progress);
  if !params.voice_sync_active {
    return eta_text;
  }
  let prefix = if params.mic_muted {
    "Voice (Muted)"
  } else if params.playback_state == PlaybackState::Paused {
    "Voice (Paused)"
  } else if params.playback_state == PlaybackState::Playing && params.voice_speaking {
    "Voice (Live)"
  } else {
    "Voice"
  };
  format!("{prefix} \u{2022} {eta_text}")
}

#[cfg(test)]
pub(crate) fn test_fonts_available() -> bool {
  !FontSystem::new().db().is_empty()
}

/// Shapes `doc` into a temporary [`Buffer`], populates `token.y_top`/`token.y_bottom`, and returns total `content_height`.
#[cfg(test)]
pub(crate) fn shape_document_layout(
  font_system: &mut FontSystem,
  doc: &mut ScriptDocument,
  cfg: &AppConfig,
  logical_w: f32,
) -> f32 {
  let base_size = sanitized_font_size(cfg.font.base_size_px);
  let line_height = base_size * sanitized_line_height(cfg.font.line_height);
  let mut buffer = Buffer::new(font_system, Metrics::new(base_size, line_height));
  shape_document_into_buffer(font_system, &mut buffer, doc, cfg, logical_w)
}

fn shape_document_into_buffer(
  font_system: &mut FontSystem,
  buffer: &mut Buffer,
  doc: &mut ScriptDocument,
  cfg: &AppConfig,
  logical_w: f32,
) -> f32 {
  for tok in &mut doc.tokens {
    tok.y_top = 0.0;
    tok.y_bottom = 0.0;
  }

  let base_size = sanitized_font_size(cfg.font.base_size_px);
  let line_height_mult = sanitized_line_height(cfg.font.line_height);
  let base_line_height = base_size * line_height_mult;
  let safe_w = if logical_w.is_finite() && logical_w > 0.0 {
    logical_w
  } else {
    720.0
  };
  let padding_x = if cfg.font.padding_x.is_finite() && cfg.font.padding_x >= 0.0 {
    cfg.font.padding_x
  } else {
    0.0
  };
  let wrap_width = if cfg.webcam.mode == WebcamMode::Pip {
    let layout = compute_docked_pip_layout(
      safe_w,
      cfg.geometry.height.max(120) as f32,
      cfg.webcam.pip_side,
      cfg.webcam.pip_scale,
      padding_x,
    );
    layout.text_wrap_width_logical.max(MIN_TEXT_WRAP_WIDTH)
  } else {
    (safe_w - 2.0 * padding_x).max(MIN_TEXT_WRAP_WIDTH)
  };

  let family = resolve_family(&cfg.font.family);
  let default_attrs = Attrs::new().family(family).metadata(usize::MAX);

  buffer.set_wrap(Wrap::WordOrGlyph);
  buffer.set_metrics_and_size(
    Metrics::new(base_size, base_line_height),
    Some(wrap_width),
    None,
  );

  if doc.blocks.is_empty() {
    buffer.set_text("", &default_attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(font_system, false);
    return 0.0;
  }

  let palette = theme_palette_for_config(cfg);
  let mut rich_spans: Vec<(String, Attrs<'_>)> = Vec::new();

  // Leading spacer keeps line 0 clear of the top 10% fade zone at scroll_y = 0.0
  // while keeping token.y_top consistent with PlaybackController::set_target_token.
  let top_spacer_h = (base_size * 0.85).max(16.0);
  rich_spans.push((
    " \n".to_string(),
    default_attrs
      .clone()
      .metrics(Metrics::new(1.0, top_spacer_h)),
  ));

  let mut prev_kind: Option<BlockKind> = None;
  for block in &doc.blocks {
    if let Some(prev) = prev_kind {
      let sep = if matches!(prev, BlockKind::ListItem { .. })
        && matches!(block.kind, BlockKind::ListItem { .. })
      {
        "\n"
      } else {
        "\n\n"
      };
      rich_spans.push((sep.to_string(), default_attrs.clone()));
    }
    prev_kind = Some(block.kind);

    match block.kind {
      BlockKind::Heading(level) => {
        let h_size = (base_size * heading_scale(level)).max(10.0);
        let h_metrics = Metrics::new(h_size, h_size * line_height_mult);
        for span in &block.spans {
          let attrs = build_span_attrs(
            &default_attrs,
            span.style,
            Some(level),
            &palette,
            Some(h_metrics),
          );
          push_token_split_spans(&mut rich_spans, &span.text, &span.token_range, doc, &attrs);
        }
      }
      BlockKind::Paragraph => {
        for span in &block.spans {
          let attrs = build_span_attrs(&default_attrs, span.style, None, &palette, None);
          push_token_split_spans(&mut rich_spans, &span.text, &span.token_range, doc, &attrs);
        }
      }
      BlockKind::ListItem { ordered, depth } => {
        let indent = "  ".repeat(usize::from(depth));
        let marker = match ordered {
          Some(n) => format!("{indent}{n}. "),
          None => format!("{indent}\u{2022} "),
        };
        rich_spans.push((
          marker,
          default_attrs
            .clone()
            .color(to_glyphon_color(palette.heading_rgba))
            .weight(Weight::BOLD),
        ));
        for span in &block.spans {
          let attrs = build_span_attrs(&default_attrs, span.style, None, &palette, None);
          push_token_split_spans(&mut rich_spans, &span.text, &span.token_range, doc, &attrs);
        }
      }
      BlockKind::BlockQuote => {
        let bar_color = if cfg.blockquotes_are_cues {
          palette.cue_rgba
        } else {
          palette.muted_rgba
        };
        rich_spans.push((
          "\u{2502} ".to_string(),
          default_attrs
            .clone()
            .color(to_glyphon_color(bar_color))
            .weight(Weight::BOLD),
        ));
        for span in &block.spans {
          let attrs = build_span_attrs(&default_attrs, span.style, None, &palette, None);
          push_token_split_spans(&mut rich_spans, &span.text, &span.token_range, doc, &attrs);
        }
      }
      BlockKind::HorizontalRule => {
        rich_spans.push((
          "\u{2500}".repeat(24),
          default_attrs
            .clone()
            .color(to_glyphon_color(palette.muted_rgba)),
        ));
      }
    }
  }

  buffer.set_rich_text(
    rich_spans
      .iter()
      .map(|(text, attrs)| (text.as_str(), attrs.clone())),
    &default_attrs,
    Shaping::Advanced,
    None,
  );
  buffer.shape_until_scroll(font_system, false);

  let mut seen = vec![false; doc.tokens.len()];
  let mut content_height = 0.0_f32;
  for run in buffer.layout_runs() {
    let line_top = run.line_top;
    let line_bottom = run.line_top + run.line_height;
    content_height = content_height.max(line_bottom);

    for glyph in run.glyphs {
      let tid = glyph.metadata;
      if tid < doc.tokens.len() {
        let tok = &mut doc.tokens[tid];
        if !seen[tid] {
          seen[tid] = true;
          tok.y_top = line_top;
          tok.y_bottom = line_bottom;
        } else {
          tok.y_top = tok.y_top.min(line_top);
          tok.y_bottom = tok.y_bottom.max(line_bottom);
        }
      }
    }
  }

  // Propagate monotonic Y bounds to non-rendered tokens (such as HTML comments).
  let mut last_y = (0.0_f32, 0.0_f32);
  for (i, tok) in doc.tokens.iter_mut().enumerate() {
    if seen[i] {
      last_y = (tok.y_top, tok.y_bottom);
    } else {
      tok.y_top = last_y.0;
      tok.y_bottom = last_y.1;
    }
  }

  content_height
}

/// Resolves the straight RGBA color for a Markdown span following Kprompter's precedence:
/// Cues -> Heading (H1) / Subheading (H2-H6) -> Body inline styles (Bold-Italic > Bold / Italic) -> Body text.
pub fn resolve_span_color(
  style: StyleFlags,
  heading_level: Option<u8>,
  palette: &ThemePalette,
) -> [u8; 4] {
  if style.is_cue {
    palette.cue_rgba
  } else if let Some(level) = heading_level {
    if level <= 1 {
      palette.heading_rgba
    } else {
      palette.subheading_rgba
    }
  } else if style.is_heading {
    palette.heading_rgba
  } else if style.bold && style.italic {
    palette.bold_italic_rgba
  } else if style.bold {
    palette.bold_rgba
  } else if style.italic {
    palette.italic_rgba
  } else {
    palette.text_rgba
  }
}

fn build_span_attrs<'a>(
  base: &Attrs<'a>,
  style: StyleFlags,
  heading_level: Option<u8>,
  palette: &ThemePalette,
  metrics_opt: Option<Metrics>,
) -> Attrs<'a> {
  let color = resolve_span_color(style, heading_level, palette);

  let mut attrs = base.clone().color(to_glyphon_color(color));
  if style.bold || style.is_heading {
    attrs = attrs.weight(Weight::BOLD);
  }
  if style.italic || style.is_cue {
    attrs = attrs.style(Style::Italic);
  }
  if let Some(metrics) = metrics_opt {
    attrs = attrs.metrics(metrics);
  }
  attrs
}

fn push_token_split_spans<'a>(
  out: &mut Vec<(String, Attrs<'a>)>,
  text: &str,
  token_range: &std::ops::Range<u32>,
  doc: &ScriptDocument,
  attrs: &Attrs<'a>,
) {
  if text.is_empty() {
    return;
  }
  if token_range.is_empty() {
    out.push((text.to_string(), attrs.clone().metadata(usize::MAX)));
    return;
  }

  let mut cursor_tok = token_range.start as usize;
  let end_tok = (token_range.end as usize).min(doc.tokens.len());
  let mut idx = 0;

  while idx < text.len() {
    if cursor_tok < end_tok {
      let raw = doc.tokens[cursor_tok].raw_text.as_str();
      if !raw.is_empty() && text[idx..].starts_with(raw) {
        let after = idx + raw.len();
        let boundary_ok = after == text.len()
          || text[after..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace);
        if boundary_ok {
          out.push((raw.to_string(), attrs.clone().metadata(cursor_tok)));
          cursor_tok += 1;
          idx = after;
          continue;
        }
      }
    }

    let is_ws = text[idx..].chars().next().is_some_and(char::is_whitespace);
    let mut next = idx;
    for ch in text[idx..].chars() {
      if ch.is_whitespace() != is_ws {
        break;
      }
      next += ch.len_utf8();
    }
    let slice = &text[idx..next];
    if !is_ws && cursor_tok < end_tok && doc.tokens[cursor_tok].raw_text == slice {
      out.push((slice.to_string(), attrs.clone().metadata(cursor_tok)));
      cursor_tok += 1;
    } else {
      out.push((slice.to_string(), attrs.clone().metadata(usize::MAX)));
    }
    idx = next;
  }
}

fn sanitized_font_size(px: f32) -> f32 {
  if px.is_finite() && px > 0.0 {
    px.clamp(8.0, 200.0)
  } else {
    34.0
  }
}

fn sanitized_line_height(mult: f32) -> f32 {
  if mult.is_finite() && mult > 0.0 {
    mult.clamp(0.8, 4.0)
  } else {
    1.45
  }
}

/// Per-frame parameters supplied by the Wayland event loop to [`OverlayRenderer::render_frame`].
#[derive(Debug, Clone, Copy)]
pub struct OverlayFrameParams {
  pub theme: ThemePreset,
  pub text_color: Option<[u8; 3]>,
  pub background_opacity: f32,
  pub reading_line_ratio: f32,
  pub padding_x: f32,
  pub reading_max_width_px: u32,
  pub eyeline_guide: bool,
  pub countdown_flash: f32,
  pub mirror_horizontal: bool,
  pub mirror_vertical: bool,
  pub show_progress_eta: bool,
  pub webcam_mode: WebcamMode,
  pub pip_side: PipSide,
  pub pip_scale: f32,
  pub scale: f32,
  pub scroll_y: f32,
  pub playback_state: PlaybackState,
  pub progress: ProgressStats,
  pub has_script: bool,
  pub click_through: bool,
  pub corner_pill: RectI32,
  pub voice_sync_active: bool,
  pub voice_speaking: bool,
  pub mic_muted: bool,
}

impl OverlayFrameParams {
  /// Builds frame parameters from `cfg` plus runtime playback and pointer state.
  #[allow(clippy::too_many_arguments)]
  pub fn from_config(
    cfg: &AppConfig,
    scale: f32,
    scroll_y: f32,
    playback_state: PlaybackState,
    progress: ProgressStats,
    has_script: bool,
    click_through: bool,
    corner_pill: RectI32,
  ) -> Self {
    Self {
      theme: cfg.theme,
      text_color: cfg.text_color,
      background_opacity: cfg.background_opacity,
      reading_line_ratio: cfg.reading_line_ratio,
      padding_x: cfg.font.padding_x,
      reading_max_width_px: cfg.reading_max_width_px,
      eyeline_guide: cfg.eyeline_guide,
      countdown_flash: 0.0,
      mirror_horizontal: cfg.mirror_horizontal,
      mirror_vertical: cfg.mirror_vertical,
      show_progress_eta: cfg.playback.show_progress_eta,
      webcam_mode: cfg.webcam.mode,
      pip_side: cfg.webcam.pip_side,
      pip_scale: cfg.webcam.pip_scale,
      scale,
      scroll_y,
      playback_state,
      progress,
      has_script,
      click_through,
      corner_pill,
      voice_sync_active: false,
      voice_speaking: false,
      mic_muted: false,
    }
  }

  /// Attaches live Voice Sync active/speaking/muted indicators for the overlay status readout.
  pub fn with_voice_status(mut self, active: bool, speaking: bool, mic_muted: bool) -> Self {
    self.voice_sync_active = active;
    self.voice_speaking = speaking && !mic_muted && self.playback_state == PlaybackState::Playing;
    self.mic_muted = mic_muted;
    self
  }

  /// Sets the countdown-end visual border flash intensity (`0.0..=1.0`).
  pub fn with_countdown_flash(mut self, flash: f32) -> Self {
    self.countdown_flash = if flash.is_finite() {
      flash.clamp(0.0, 1.0)
    } else {
      0.0
    };
    self
  }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct OverlayUniforms {
  bg_rgba: [f32; 4],
  reading_line_rgba: [f32; 4],
  corner_pill_rgba: [f32; 4],
  border_rgba: [f32; 4],
  corner_pill_rect_px: [f32; 4],
  surface_size_px: [f32; 2],
  reading_line_y_px: f32,
  corner_radius_px: f32,
  flags: [u32; 4],
}

struct OffscreenTextTarget {
  width: u32,
  height: u32,
  _texture: wgpu::Texture,
  view: wgpu::TextureView,
  bind_group: wgpu::BindGroup,
}

/// GPU renderer for the teleprompter overlay (scrim, Markdown text, edge fade mask, HUD text).
pub struct OverlayRenderer {
  font_system: FontSystem,
  swash_cache: SwashCache,
  _cache: Cache,
  atlas: TextAtlas,
  viewport: Viewport,
  text_renderer: TextRenderer,
  overlay_text_renderer: TextRenderer,
  script_buffer: Buffer,
  empty_prompt_buffer: Buffer,
  progress_buffer: Buffer,
  countdown_buffer: Buffer,
  cached_empty_key: Option<(u32, [u8; 4])>,
  cached_progress_key: Option<(u32, [u8; 4], String)>,
  cached_countdown_key: Option<(u32, u32, [u8; 4], u32)>,
  uniform_buffer: wgpu::Buffer,
  uniform_bind_group: wgpu::BindGroup,
  text_bgl: wgpu::BindGroupLayout,
  text_sampler: wgpu::Sampler,
  scrim_pipeline: wgpu::RenderPipeline,
  fade_composite_pipeline: wgpu::RenderPipeline,
  text_target: Option<OffscreenTextTarget>,
  format: wgpu::TextureFormat,
  is_srgb: bool,
}

impl OverlayRenderer {
  /// Creates a new `OverlayRenderer` targeting `format` using the shared [`WgpuContext`].
  pub fn new(ctx: &WgpuContext, format: wgpu::TextureFormat) -> Self {
    let mut font_system = FontSystem::new();
    let swash_cache = SwashCache::new();
    let cache = Cache::new(&ctx.device);
    let color_mode = if format.is_srgb() {
      ColorMode::Accurate
    } else {
      ColorMode::Web
    };
    let mut atlas = TextAtlas::with_color_mode(&ctx.device, &ctx.queue, &cache, format, color_mode);
    let viewport = Viewport::new(&ctx.device, &cache);
    let text_renderer = TextRenderer::new(&mut atlas, &ctx.device, Default::default(), None);
    let overlay_text_renderer =
      TextRenderer::new(&mut atlas, &ctx.device, Default::default(), None);

    let script_buffer = Buffer::new(&mut font_system, Metrics::new(34.0, 34.0 * 1.45));
    let empty_prompt_buffer = Buffer::new(&mut font_system, Metrics::new(20.0, 28.0));
    let progress_buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 20.0));
    let countdown_buffer = Buffer::new(&mut font_system, Metrics::new(72.0, 84.0));

    let shader = ctx
      .device
      .create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("kprompter_overlay_shader"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(OVERLAY_WGSL)),
      });

    let uniform_buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
      label: Some("kprompter_overlay_uniforms"),
      size: std::mem::size_of::<OverlayUniforms>() as u64,
      usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
      mapped_at_creation: false,
    });

    let uniform_bgl = ctx
      .device
      .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kprompter_overlay_uniform_bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
          binding: 0,
          visibility: wgpu::ShaderStages::FRAGMENT,
          ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: std::num::NonZeroU64::new(
              std::mem::size_of::<OverlayUniforms>() as u64
            ),
          },
          count: None,
        }],
      });

    let uniform_bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
      label: Some("kprompter_overlay_uniform_bg"),
      layout: &uniform_bgl,
      entries: &[wgpu::BindGroupEntry {
        binding: 0,
        resource: uniform_buffer.as_entire_binding(),
      }],
    });

    let text_bgl = ctx
      .device
      .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kprompter_overlay_text_bgl"),
        entries: &[
          wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
              sample_type: wgpu::TextureSampleType::Float { filterable: true },
              view_dimension: wgpu::TextureViewDimension::D2,
              multisampled: false,
            },
            count: None,
          },
          wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
          },
        ],
      });

    let text_sampler = ctx.device.create_sampler(&wgpu::SamplerDescriptor {
      label: Some("kprompter_overlay_text_sampler"),
      mag_filter: wgpu::FilterMode::Linear,
      min_filter: wgpu::FilterMode::Linear,
      ..Default::default()
    });

    let scrim_layout = ctx
      .device
      .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kprompter_scrim_layout"),
        bind_group_layouts: &[Some(&uniform_bgl)],
        immediate_size: 0,
      });

    let scrim_pipeline = ctx
      .device
      .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("kprompter_scrim_pipeline"),
        layout: Some(&scrim_layout),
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
          entry_point: Some("fs_scrim"),
          targets: &[Some(wgpu::ColorTargetState {
            format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
          })],
          compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        multiview_mask: None,
        cache: None,
      });

    let fade_layout = ctx
      .device
      .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kprompter_fade_layout"),
        bind_group_layouts: &[Some(&uniform_bgl), Some(&text_bgl)],
        immediate_size: 0,
      });

    let fade_composite_pipeline =
      ctx
        .device
        .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
          label: Some("kprompter_fade_composite_pipeline"),
          layout: Some(&fade_layout),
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
            entry_point: Some("fs_fade_composite"),
            targets: &[Some(wgpu::ColorTargetState {
              format,
              blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
              write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
          }),
          multiview_mask: None,
          cache: None,
        });

    Self {
      font_system,
      swash_cache,
      _cache: cache,
      atlas,
      viewport,
      text_renderer,
      overlay_text_renderer,
      script_buffer,
      empty_prompt_buffer,
      progress_buffer,
      countdown_buffer,
      cached_empty_key: None,
      cached_progress_key: None,
      cached_countdown_key: None,
      uniform_buffer,
      uniform_bind_group,
      text_bgl,
      text_sampler,
      scrim_pipeline,
      fade_composite_pipeline,
      text_target: None,
      format,
      is_srgb: format.is_srgb(),
    }
  }

  /// Returns the target surface pixel format used to build this renderer.
  pub fn format(&self) -> wgpu::TextureFormat {
    self.format
  }

  /// Shapes Markdown blocks of `doc`, populates `token.y_top`/`token.y_bottom`, and returns total `content_height`.
  pub fn rebuild_layout(
    &mut self,
    doc: &mut ScriptDocument,
    cfg: &AppConfig,
    logical_w: f32,
    _scale: f32,
  ) -> f32 {
    shape_document_into_buffer(
      &mut self.font_system,
      &mut self.script_buffer,
      doc,
      cfg,
      logical_w,
    )
  }

  /// Renders a single overlay frame with optional [`WebcamRenderer`] Underlay (before scrim) or
  /// PiP (after faded text, before HUD) passes.
  #[allow(clippy::too_many_arguments)]
  pub fn render_frame_with_webcam(
    &mut self,
    ctx: &WgpuContext,
    surface: &ConfiguredSurface,
    params: OverlayFrameParams,
    webcam: Option<(&WebcamRenderer, &WebcamConfig)>,
    hud_prepare: impl FnOnce(&mut wgpu::CommandEncoder) -> Vec<wgpu::CommandBuffer>,
    hud_render: impl FnOnce(&mut wgpu::RenderPass<'static>),
  ) -> Result<bool, RenderError> {
    let (phys_w, phys_h) = surface.size();
    if phys_w == 0 || phys_h == 0 {
      return Ok(false);
    }

    let frame = match surface.surface.get_current_texture() {
      wgpu::CurrentSurfaceTexture::Success(frame)
      | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
      wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
        return Ok(false);
      }
      wgpu::CurrentSurfaceTexture::Outdated => {
        surface.reconfigure(ctx);
        return Ok(false);
      }
      wgpu::CurrentSurfaceTexture::Lost => return Err(RenderError::SurfaceLost),
      wgpu::CurrentSurfaceTexture::Validation => return Err(RenderError::SurfaceValidation),
    };

    let view = frame
      .texture
      .create_view(&wgpu::TextureViewDescriptor::default());
    let cmd_bufs = self.encode_frame_commands_with_webcam(
      ctx,
      &view,
      phys_w,
      phys_h,
      params,
      webcam,
      hud_prepare,
      hud_render,
    )?;

    ctx.queue.submit(cmd_bufs);
    ctx.queue.present(frame);
    self.atlas.trim();
    Ok(true)
  }

  #[cfg(test)]
  #[allow(clippy::too_many_arguments)]
  fn encode_frame_commands(
    &mut self,
    ctx: &WgpuContext,
    view: &wgpu::TextureView,
    phys_w: u32,
    phys_h: u32,
    params: OverlayFrameParams,
    hud_prepare: impl FnOnce(&mut wgpu::CommandEncoder) -> Vec<wgpu::CommandBuffer>,
    hud_render: impl FnOnce(&mut wgpu::RenderPass<'static>),
  ) -> Result<Vec<wgpu::CommandBuffer>, RenderError> {
    self.encode_frame_commands_with_webcam(
      ctx,
      view,
      phys_w,
      phys_h,
      params,
      None,
      hud_prepare,
      hud_render,
    )
  }

  /// Prepares text/uniforms and records overlay + optional webcam render passes targeting `view`.
  #[allow(clippy::too_many_arguments)]
  pub fn encode_frame_commands_with_webcam(
    &mut self,
    ctx: &WgpuContext,
    view: &wgpu::TextureView,
    phys_w: u32,
    phys_h: u32,
    params: OverlayFrameParams,
    webcam: Option<(&WebcamRenderer, &WebcamConfig)>,
    hud_prepare: impl FnOnce(&mut wgpu::CommandEncoder) -> Vec<wgpu::CommandBuffer>,
    hud_render: impl FnOnce(&mut wgpu::RenderPass<'static>),
  ) -> Result<Vec<wgpu::CommandBuffer>, RenderError> {
    self.ensure_text_target(&ctx.device, phys_w, phys_h);
    self.viewport.update(
      &ctx.queue,
      Resolution {
        width: phys_w,
        height: phys_h,
      },
    );

    let scale = if params.scale.is_finite() && params.scale > 0.0 {
      params.scale
    } else {
      1.0
    };
    let logical_w = phys_w as f32 / scale;
    let logical_h = phys_h as f32 / scale;
    let padding_x = if params.padding_x.is_finite() && params.padding_x >= 0.0 {
      params.padding_x
    } else {
      0.0
    };
    let scroll_y = if params.scroll_y.is_finite() {
      params.scroll_y.max(0.0)
    } else {
      0.0
    };
    let reading_ratio = if params.reading_line_ratio.is_finite() {
      params.reading_line_ratio.clamp(0.0, 1.0)
    } else {
      0.28
    };

    let active_webcam = webcam.and_then(|(renderer, cfg)| {
      if matches!(cfg.mode, WebcamMode::Underlay | WebcamMode::Pip) && renderer.has_frame() {
        Some((renderer, cfg))
      } else {
        None
      }
    });
    let underlay_active = active_webcam.is_some_and(|(_, cfg)| cfg.mode == WebcamMode::Underlay);
    let pip_active = params.webcam_mode == WebcamMode::Pip
      || active_webcam.is_some_and(|(_, cfg)| cfg.mode == WebcamMode::Pip);
    let (pip_side, pip_scale) = if let Some((_, cfg)) = active_webcam {
      (cfg.pip_side, cfg.pip_scale)
    } else {
      (params.pip_side, params.pip_scale)
    };
    let (base_left, base_wrap_w) = if pip_active {
      let layout = compute_docked_pip_layout(logical_w, logical_h, pip_side, pip_scale, padding_x);
      (
        layout.text_left_logical,
        layout.text_wrap_width_logical.max(MIN_TEXT_WRAP_WIDTH),
      )
    } else {
      (
        padding_x,
        (logical_w - 2.0 * padding_x).max(MIN_TEXT_WRAP_WIDTH),
      )
    };
    let (text_left_logical, wrap_w) = if params.reading_max_width_px > 0 {
      let max_w = (params.reading_max_width_px as f32).max(MIN_TEXT_WRAP_WIDTH);
      let clamped_w = base_wrap_w.min(max_w);
      let extra = (base_wrap_w - clamped_w) * 0.5;
      (base_left + extra, clamped_w)
    } else {
      (base_left, base_wrap_w)
    };
    if let Some((webcam_renderer, webcam_cfg)) = active_webcam {
      webcam_renderer.prepare_uniforms(
        ctx,
        WebcamDrawParams::from_config(webcam_cfg, (phys_w, phys_h), scale),
      );
    }

    let scrim_opacity = if underlay_active {
      let raw = if params.background_opacity.is_finite() {
        params.background_opacity.clamp(0.0, 1.0)
      } else {
        0.78
      };
      raw * 0.45
    } else {
      params.background_opacity
    };
    let palette = theme_palette_with_text_color(params.theme, scrim_opacity, params.text_color);
    let convert = |c: [f32; 4]| -> [f32; 4] {
      if self.is_srgb {
        premul_srgb_to_linear(c)
      } else {
        c
      }
    };

    let mut border_rgba = palette.border_rgba;
    if params.countdown_flash > 0.0 {
      let f = params.countdown_flash.clamp(0.0, 1.0);
      border_rgba = [
        border_rgba[0] + (0.94 - border_rgba[0]) * f,
        border_rgba[1] + (0.27 - border_rgba[1]) * f,
        border_rgba[2] + (0.27 - border_rgba[2]) * f,
        border_rgba[3] + (1.0 - border_rgba[3]) * f,
      ];
    }

    let uniforms = OverlayUniforms {
      bg_rgba: convert(palette.bg_rgba),
      reading_line_rgba: convert(palette.reading_line_rgba),
      corner_pill_rgba: convert(palette.corner_pill_rgba),
      border_rgba: convert(border_rgba),
      corner_pill_rect_px: [
        params.corner_pill.x as f32 * scale,
        params.corner_pill.y as f32 * scale,
        params.corner_pill.width.max(0) as f32 * scale,
        params.corner_pill.height.max(0) as f32 * scale,
      ],
      surface_size_px: [phys_w as f32, phys_h as f32],
      reading_line_y_px: logical_h * reading_ratio * scale,
      corner_radius_px: CORNER_RADIUS_LOGICAL_PX * scale,
      flags: [
        u32::from(params.click_through),
        u32::from(params.mirror_horizontal),
        u32::from(params.mirror_vertical),
        u32::from(params.eyeline_guide),
      ],
    };
    ctx
      .queue
      .write_buffer(&self.uniform_buffer, 0, bytemuck::bytes_of(&uniforms));

    let text_bounds = TextBounds {
      left: (text_left_logical * scale).floor().max(0.0) as i32,
      top: 0,
      right: ((text_left_logical + wrap_w) * scale)
        .ceil()
        .min(phys_w as f32) as i32,
      bottom: phys_h as i32,
    };

    if params.has_script {
      let main_area = TextArea {
        buffer: &self.script_buffer,
        left: text_left_logical * scale,
        top: -scroll_y * scale,
        scale,
        bounds: text_bounds,
        default_color: to_glyphon_color(palette.text_rgba),
        custom_glyphs: &[],
      };
      self.text_renderer.prepare(
        &ctx.device,
        &ctx.queue,
        &mut self.font_system,
        &mut self.atlas,
        &self.viewport,
        [main_area],
        &mut self.swash_cache,
      )?;
    } else {
      self.text_renderer.prepare(
        &ctx.device,
        &ctx.queue,
        &mut self.font_system,
        &mut self.atlas,
        &self.viewport,
        std::iter::empty(),
        &mut self.swash_cache,
      )?;
    }

    let show_empty = !params.has_script;
    let show_eta = params.show_progress_eta && params.has_script;
    let countdown_digit = match params.playback_state {
      PlaybackState::Countdown { remaining_secs } => {
        let d = if remaining_secs.is_finite() {
          (remaining_secs.ceil() as i32).max(1) as u32
        } else {
          1
        };
        Some(d)
      }
      PlaybackState::Paused | PlaybackState::Playing => None,
    };

    if show_empty {
      self.prepare_empty_prompt(wrap_w, palette.muted_rgba);
    }
    if show_eta {
      let status_text = format_overlay_footer_status(&params);
      self.prepare_progress_text(wrap_w, palette.muted_rgba, &status_text);
    }
    let countdown_size = countdown_font_size(logical_h);
    if let Some(digit) = countdown_digit {
      self.prepare_countdown_text(wrap_w, countdown_size, palette.countdown_rgba, digit);
    }

    let mut overlay_areas = Vec::with_capacity(3);
    if show_empty {
      overlay_areas.push(TextArea {
        buffer: &self.empty_prompt_buffer,
        left: text_left_logical * scale,
        top: (logical_h * 0.42).max(12.0) * scale,
        scale,
        bounds: text_bounds,
        default_color: to_glyphon_color(palette.muted_rgba),
        custom_glyphs: &[],
      });
    }
    if show_eta {
      overlay_areas.push(TextArea {
        buffer: &self.progress_buffer,
        left: text_left_logical * scale,
        top: (logical_h - 26.0).max(4.0) * scale,
        scale,
        bounds: text_bounds,
        default_color: to_glyphon_color(palette.muted_rgba),
        custom_glyphs: &[],
      });
    }
    if countdown_digit.is_some() {
      overlay_areas.push(TextArea {
        buffer: &self.countdown_buffer,
        left: text_left_logical * scale,
        top: ((logical_h - countdown_size * 1.1) * 0.5).max(0.0) * scale,
        scale,
        bounds: text_bounds,
        default_color: to_glyphon_color(palette.countdown_rgba),
        custom_glyphs: &[],
      });
    }

    self.overlay_text_renderer.prepare(
      &ctx.device,
      &ctx.queue,
      &mut self.font_system,
      &mut self.atlas,
      &self.viewport,
      overlay_areas,
      &mut self.swash_cache,
    )?;

    let mut encoder = ctx
      .device
      .create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("kprompter_overlay_frame_encoder"),
      });

    let mut cmd_bufs = hud_prepare(&mut encoder);

    if params.has_script {
      let target = self
        .text_target
        .as_ref()
        .expect("offscreen text target must be initialized");
      let mut text_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("kprompter_text_offscreen_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
          view: &target.view,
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
      self
        .text_renderer
        .render(&self.atlas, &self.viewport, &mut text_pass)?;
    }

    {
      let mut rpass = encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
          label: Some("kprompter_overlay_main_pass"),
          color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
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
        })
        .forget_lifetime();

      if let Some((webcam_renderer, webcam_cfg)) = active_webcam
        && webcam_cfg.mode == WebcamMode::Underlay
      {
        webcam_renderer.render(&mut rpass);
      }

      rpass.set_pipeline(&self.scrim_pipeline);
      rpass.set_bind_group(0, &self.uniform_bind_group, &[]);
      rpass.draw(0..3, 0..1);

      if params.has_script {
        let target = self
          .text_target
          .as_ref()
          .expect("offscreen text target must be initialized");
        rpass.set_pipeline(&self.fade_composite_pipeline);
        rpass.set_bind_group(0, &self.uniform_bind_group, &[]);
        rpass.set_bind_group(1, &target.bind_group, &[]);
        rpass.draw(0..3, 0..1);
      }

      if let Some((webcam_renderer, webcam_cfg)) = active_webcam
        && webcam_cfg.mode == WebcamMode::Pip
      {
        webcam_renderer.render(&mut rpass);
      }

      self
        .overlay_text_renderer
        .render(&self.atlas, &self.viewport, &mut rpass)?;

      hud_render(&mut rpass);
    }

    cmd_bufs.push(encoder.finish());
    Ok(cmd_bufs)
  }

  fn ensure_text_target(&mut self, device: &wgpu::Device, width: u32, height: u32) {
    let matches = self
      .text_target
      .as_ref()
      .is_some_and(|t| t.width == width && t.height == height);
    if matches {
      return;
    }

    let texture = device.create_texture(&wgpu::TextureDescriptor {
      label: Some("kprompter_offscreen_text_target"),
      size: wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
      },
      mip_level_count: 1,
      sample_count: 1,
      dimension: wgpu::TextureDimension::D2,
      format: self.format,
      usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
      view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
      label: Some("kprompter_offscreen_text_bg"),
      layout: &self.text_bgl,
      entries: &[
        wgpu::BindGroupEntry {
          binding: 0,
          resource: wgpu::BindingResource::TextureView(&view),
        },
        wgpu::BindGroupEntry {
          binding: 1,
          resource: wgpu::BindingResource::Sampler(&self.text_sampler),
        },
      ],
    });

    self.text_target = Some(OffscreenTextTarget {
      width,
      height,
      _texture: texture,
      view,
      bind_group,
    });
  }

  fn prepare_empty_prompt(&mut self, wrap_w: f32, color: [u8; 4]) {
    let key = (wrap_w.to_bits(), color);
    if self.cached_empty_key == Some(key) {
      return;
    }
    self.cached_empty_key = Some(key);
    let attrs = Attrs::new()
      .family(Family::SansSerif)
      .color(to_glyphon_color(color));
    self.empty_prompt_buffer.set_size(Some(wrap_w), None);
    self.empty_prompt_buffer.set_text(
      EMPTY_SCRIPT_PROMPT,
      &attrs,
      Shaping::Advanced,
      Some(glyphon::cosmic_text::Align::Center),
    );
    self
      .empty_prompt_buffer
      .shape_until_scroll(&mut self.font_system, false);
  }

  fn prepare_progress_text(&mut self, wrap_w: f32, color: [u8; 4], text: &str) {
    if self
      .cached_progress_key
      .as_ref()
      .is_some_and(|(w, c, s)| *w == wrap_w.to_bits() && *c == color && s == text)
    {
      return;
    }
    self.cached_progress_key = Some((wrap_w.to_bits(), color, text.to_string()));
    let attrs = Attrs::new()
      .family(Family::SansSerif)
      .color(to_glyphon_color(color));
    self.progress_buffer.set_size(Some(wrap_w), None);
    self.progress_buffer.set_text(
      text,
      &attrs,
      Shaping::Advanced,
      Some(glyphon::cosmic_text::Align::Right),
    );
    self
      .progress_buffer
      .shape_until_scroll(&mut self.font_system, false);
  }

  fn prepare_countdown_text(&mut self, logical_w: f32, font_size: f32, color: [u8; 4], digit: u32) {
    let key = (logical_w.to_bits(), font_size.to_bits(), color, digit);
    if self.cached_countdown_key == Some(key) {
      return;
    }
    self.cached_countdown_key = Some(key);
    let attrs = Attrs::new()
      .family(Family::SansSerif)
      .weight(Weight::EXTRA_BOLD)
      .color(to_glyphon_color(color));
    self.countdown_buffer.set_metrics_and_size(
      Metrics::new(font_size, font_size * 1.1),
      Some(logical_w.max(64.0)),
      None,
    );
    let label = digit.to_string();
    self.countdown_buffer.set_text(
      &label,
      &attrs,
      Shaping::Advanced,
      Some(glyphon::cosmic_text::Align::Center),
    );
    self
      .countdown_buffer
      .shape_until_scroll(&mut self.font_system, false);
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::script::parse_markdown;

  #[test]
  fn dark_translucent_palette_matches_openspec_colors_and_premultiplied_alpha() {
    let palette = theme_palette(ThemePreset::DarkTranslucent, 0.78);
    assert!((palette.bg_rgba[0] - 0.0).abs() < 1e-5);
    assert!((palette.bg_rgba[1] - 0.0).abs() < 1e-5);
    assert!((palette.bg_rgba[2] - 0.0).abs() < 1e-5);
    assert!((palette.bg_rgba[3] - 0.78).abs() < 1e-5);
    assert_eq!(palette.text_rgba, [0xF5, 0xF5, 0xF5, 0xFF]);
    assert_eq!(palette.heading_rgba, [0xFF, 0xD1, 0x66, 0xFF]);
    assert_eq!(palette.countdown_rgba, [0xEF, 0x44, 0x44, 0xFF]);
    assert!(
      palette.reading_line_rgba[3] >= 0.70,
      "reading line should be clearly visible (alpha >= 0.70), got {}",
      palette.reading_line_rgba[3]
    );
    assert!(
      countdown_font_size(260.0) >= 150.0,
      "countdown digit should be large and prominent, got {}",
      countdown_font_size(260.0)
    );
  }

  #[test]
  fn theme_presets_premultiply_background_and_clamp_opacity() {
    let light = theme_palette(ThemePreset::Light, 0.5);
    assert!((light.bg_rgba[3] - 0.5).abs() < 1e-5);
    assert!(light.bg_rgba[0] > 0.45 && light.bg_rgba[0] < 0.5);
    assert_eq!(light.countdown_rgba, [0xDC, 0x26, 0x26, 0xFF]);

    let green = theme_palette(ThemePreset::ChromaGreen, 2.0);
    assert!((green.bg_rgba[3] - 1.0).abs() < 1e-5);
    assert!(green.bg_rgba[1] > green.bg_rgba[0] && green.bg_rgba[1] > green.bg_rgba[2]);

    let blue = theme_palette(ThemePreset::ChromaBlue, -0.5);
    assert!((blue.bg_rgba[3] - 0.0).abs() < 1e-5);
    assert_eq!(blue.bg_rgba, [0.0, 0.0, 0.0, 0.0]);
  }

  #[test]
  fn shape_document_layout_populates_monotonic_token_y_coords() {
    if !crate::render::overlay::test_fonts_available() {
      eprintln!("skipping: no system fonts available");
      return;
    }
    let mut font_system = FontSystem::new();
    let md = "# Section One\n\nWelcome to **Kprompter** for *live* podcast recording across a wide enough block to wrap onto multiple lines cleanly.\n\n## Next Beat\n\nKeep reading smoothly past [PAUSE] cues and <!-- hidden note --> into the second paragraph.\n\n- Bullet one\n- Bullet two\n\n> Quoted line\n\n---\n\nFinal words here.\n";
    let mut doc = parse_markdown(md, true);
    let cfg = AppConfig::default();

    let content_height = shape_document_layout(&mut font_system, &mut doc, &cfg, 720.0);
    assert!(
      content_height > 0.0,
      "shaped content_height must be positive, got {content_height}"
    );

    let spoken: Vec<_> = doc.tokens.iter().filter(|t| t.is_spoken).collect();
    assert!(!spoken.is_empty());
    for tok in &spoken {
      assert!(
        tok.y_top <= tok.y_bottom,
        "token {} must satisfy y_top <= y_bottom ({} <= {})",
        tok.raw_text,
        tok.y_top,
        tok.y_bottom
      );
      assert!(tok.y_bottom > 0.0);
    }
    for pair in spoken.windows(2) {
      assert!(
        pair[0].y_top <= pair[1].y_top,
        "spoken tokens must be non-decreasing in y_top: {} ({}) > {} ({})",
        pair[0].raw_text,
        pair[0].y_top,
        pair[1].raw_text,
        pair[1].y_top
      );
    }
  }

  #[test]
  fn shape_document_layout_handles_empty_script_cleanly() {
    if !crate::render::overlay::test_fonts_available() {
      eprintln!("skipping: no system fonts available");
      return;
    }
    let mut font_system = FontSystem::new();
    let mut doc = parse_markdown("   \n\n", false);
    let cfg = AppConfig::default();
    let h = shape_document_layout(&mut font_system, &mut doc, &cfg, 720.0);
    assert_eq!(h, 0.0);
    assert!(doc.tokens.is_empty());
  }

  #[test]
  fn shape_document_layout_scales_headings_and_handles_cues_only() {
    if !crate::render::overlay::test_fonts_available() {
      eprintln!("skipping: no system fonts available");
      return;
    }
    let mut font_system = FontSystem::new();
    let cfg = AppConfig::default();

    let mut heading_doc = parse_markdown("# Title\n\nBody paragraph text.", false);
    let _ = shape_document_layout(&mut font_system, &mut heading_doc, &cfg, 720.0);
    let h1_tok = heading_doc
      .tokens
      .iter()
      .find(|t| t.normalized == "title")
      .unwrap();
    let body_tok = heading_doc
      .tokens
      .iter()
      .find(|t| t.normalized == "body")
      .unwrap();
    let h1_height = h1_tok.y_bottom - h1_tok.y_top;
    let body_height = body_tok.y_bottom - body_tok.y_top;
    assert!(
      h1_height > body_height * 1.4,
      "H1 line height ({h1_height}) should reflect 1.6x heading scale over body ({body_height})"
    );

    let mut cue_doc = parse_markdown("[LOOK AT LENS] [PAUSE]", false);
    let cue_h = shape_document_layout(&mut font_system, &mut cue_doc, &cfg, 720.0);
    assert!(cue_h > 0.0);
    assert_eq!(cue_doc.tokens.len(), 2);
    for tok in &cue_doc.tokens {
      assert!(!tok.is_spoken);
      assert!(tok.y_top < tok.y_bottom);
    }
  }

  #[test]
  fn progress_eta_formats_expected_readout() {
    let stats = ProgressStats {
      fraction: 0.42,
      remaining_seconds: 135,
      current_word_idx: 42,
      total_spoken_words: 100,
    };
    assert_eq!(format_progress_eta(stats), "42% \u{2022} ~2:15 left");
  }

  #[test]
  fn overlay_footer_distinguishes_voice_live_paused_muted_and_idle_states() {
    let cfg = AppConfig::default();
    let stats = ProgressStats {
      fraction: 0.25,
      remaining_seconds: 90,
      current_word_idx: 25,
      total_spoken_words: 100,
    };
    let pill = RectI32 {
      x: 0,
      y: 0,
      width: 28,
      height: 20,
    };

    let manual = OverlayFrameParams::from_config(
      &cfg,
      1.0,
      0.0,
      PlaybackState::Playing,
      stats,
      true,
      false,
      pill,
    );
    assert_eq!(
      format_overlay_footer_status(&manual),
      "25% \u{2022} ~1:30 left"
    );

    let live = OverlayFrameParams::from_config(
      &cfg,
      1.0,
      0.0,
      PlaybackState::Playing,
      stats,
      true,
      false,
      pill,
    )
    .with_voice_status(true, true, false);
    assert_eq!(
      format_overlay_footer_status(&live),
      "Voice (Live) \u{2022} 25% \u{2022} ~1:30 left"
    );

    let idle = OverlayFrameParams::from_config(
      &cfg,
      1.0,
      0.0,
      PlaybackState::Playing,
      stats,
      true,
      false,
      pill,
    )
    .with_voice_status(true, false, false);
    assert_eq!(
      format_overlay_footer_status(&idle),
      "Voice \u{2022} 25% \u{2022} ~1:30 left"
    );

    let paused = OverlayFrameParams::from_config(
      &cfg,
      1.0,
      0.0,
      PlaybackState::Paused,
      stats,
      true,
      false,
      pill,
    )
    .with_voice_status(true, true, false);
    assert!(!paused.voice_speaking);
    assert_eq!(
      format_overlay_footer_status(&paused),
      "Voice (Paused) \u{2022} 25% \u{2022} ~1:30 left"
    );

    let muted = OverlayFrameParams::from_config(
      &cfg,
      1.0,
      0.0,
      PlaybackState::Playing,
      stats,
      true,
      false,
      pill,
    )
    .with_voice_status(true, true, true);
    assert!(!muted.voice_speaking);
    assert_eq!(
      format_overlay_footer_status(&muted),
      "Voice (Muted) \u{2022} 25% \u{2022} ~1:30 left"
    );
  }

  #[test]
  fn overlay_wgsl_parses_and_validates_with_naga() {
    let module = wgpu::naga::front::wgsl::parse_str(OVERLAY_WGSL)
      .expect("overlay.wgsl must parse cleanly as WGSL");
    let info = wgpu::naga::valid::Validator::new(
      wgpu::naga::valid::ValidationFlags::all(),
      wgpu::naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .expect("overlay.wgsl must pass Naga shader validation");

    assert!(
      module
        .entry_points
        .iter()
        .any(|ep| ep.name == "vs_fullscreen")
    );
    assert!(module.entry_points.iter().any(|ep| ep.name == "fs_scrim"));
    assert!(
      module
        .entry_points
        .iter()
        .any(|ep| ep.name == "fs_fade_composite")
    );
    let _ = info;
  }

  #[test]
  fn render_frame_signature_fits_egui_wgpu_prepare_and_render_with_refcell() {
    fn _assert_compatible(
      renderer: &mut OverlayRenderer,
      ctx: &WgpuContext,
      surface: &ConfiguredSurface,
      params: OverlayFrameParams,
      egui_renderer: &std::cell::RefCell<egui_wgpu::Renderer>,
      paint_jobs: &[egui::ClippedPrimitive],
      screen_desc: &egui_wgpu::ScreenDescriptor,
    ) -> Result<bool, RenderError> {
      renderer.render_frame_with_webcam(
        ctx,
        surface,
        params,
        None,
        |encoder| {
          egui_renderer.borrow_mut().update_buffers(
            &ctx.device,
            &ctx.queue,
            encoder,
            paint_jobs,
            screen_desc,
          )
        },
        |rpass| {
          egui_renderer
            .borrow()
            .render(rpass, paint_jobs, screen_desc);
        },
      )
    }
    let _ = _assert_compatible;
  }

  #[test]
  fn encode_frame_commands_runs_hud_prepare_before_render_pass_when_gpu_available() {
    let Ok(ctx) = WgpuContext::new() else {
      return;
    };

    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut renderer = OverlayRenderer::new(&ctx, format);
    let cfg = AppConfig::default();
    let mut doc = parse_markdown("# Heading\n\nBody text for offscreen render test.", false);
    let _ = renderer.rebuild_layout(&mut doc, &cfg, 320.0, 1.0);

    let target_tex = ctx.device.create_texture(&wgpu::TextureDescriptor {
      label: Some("test_offscreen_surface"),
      size: wgpu::Extent3d {
        width: 320,
        height: 160,
        depth_or_array_layers: 1,
      },
      mip_level_count: 1,
      sample_count: 1,
      dimension: wgpu::TextureDimension::D2,
      format,
      usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
      view_formats: &[],
    });
    let view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let params = OverlayFrameParams::from_config(
      &cfg,
      1.0,
      0.0,
      PlaybackState::Countdown {
        remaining_secs: 2.4,
      },
      ProgressStats {
        fraction: 0.42,
        remaining_seconds: 135,
        current_word_idx: 2,
        total_spoken_words: 5,
      },
      true,
      true,
      RectI32 {
        x: 286,
        y: 6,
        width: 28,
        height: 20,
      },
    );

    let egui_renderer = std::cell::RefCell::new(egui_wgpu::Renderer::new(
      &ctx.device,
      format,
      egui_wgpu::RendererOptions::default(),
    ));
    let egui_ctx = egui::Context::default();
    let mut full_output = egui_ctx.run_ui(Default::default(), |ui| {
      egui::Area::new(egui::Id::unique("hud_test")).show(ui.ctx(), |ui| {
        ui.label("HUD");
      });
    });
    let paint_jobs = egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
    for (id, deltas) in std::mem::take(&mut full_output.textures_delta.set) {
      for delta in deltas {
        egui_renderer
          .borrow_mut()
          .update_texture(&ctx.device, &ctx.queue, id, &delta);
      }
    }
    let textures_to_free = std::mem::take(&mut full_output.textures_delta.free);
    let screen_desc = egui_wgpu::ScreenDescriptor {
      size_in_pixels: [320, 160],
      pixels_per_point: 1.0,
    };

    let order = std::cell::RefCell::new(Vec::new());
    let cmd_bufs = renderer
      .encode_frame_commands(
        &ctx,
        &view,
        320,
        160,
        params,
        |encoder| {
          order.borrow_mut().push("prepare");
          // Recording directly on `encoder` (plus returning an extra command buffer) proves
          // `encoder` is unlocked during `hud_prepare`.
          let extra = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
              label: Some("test_extra_hud_encoder"),
            })
            .finish();
          let mut cmds = egui_renderer.borrow_mut().update_buffers(
            &ctx.device,
            &ctx.queue,
            encoder,
            &paint_jobs,
            &screen_desc,
          );
          let dummy_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test_unlock_probe"),
            size: 16,
            usage: wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
          });
          let src_buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test_unlock_src"),
            size: 16,
            usage: wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
          });
          encoder.copy_buffer_to_buffer(&src_buf, 0, &dummy_buf, 0, 16);
          cmds.push(extra);
          cmds
        },
        |rpass| {
          order.borrow_mut().push("render");
          egui_renderer
            .borrow()
            .render(rpass, &paint_jobs, &screen_desc);
        },
      )
      .expect("encode_frame_commands must succeed");

    assert_eq!(*order.borrow(), vec!["prepare", "render"]);
    assert_eq!(cmd_bufs.len(), 2);
    ctx.queue.submit(cmd_bufs);
    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
    for id in textures_to_free {
      egui_renderer.borrow_mut().free_texture(&id);
    }
  }
}
