use std::ops::Range;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::config::SpeechLanguage;

use super::normalize::{expand_spoken_variants, phonetic_keys_for_variants};
use super::{BlockKind, ScriptBlock, ScriptDocument, ScriptToken, StyleFlags, StyledSpan};

/// Returns the font-size multiplier for a Markdown heading level `1..=6`.
pub fn heading_scale(level: u8) -> f32 {
  match level {
    0..=1 => 1.60,
    2 => 1.35,
    3 => 1.15,
    4 => 1.05,
    5 => 1.00,
    _ => 0.95,
  }
}

/// Parses Markdown script text into structured render blocks and a flat token stream.
///
/// Strips link destinations so URLs are never spoken, extracts HTML comments into non-spoken
/// cue tokens without rendering them, flags inline `[...]` cues as non-spoken cue spans, and
/// optionally marks blockquotes as non-spoken cues when `blockquotes_are_cues` is `true`.
pub fn parse_markdown(input: &str, blockquotes_are_cues: bool) -> ScriptDocument {
  parse_markdown_with_language(input, blockquotes_are_cues, SpeechLanguage::English)
}

/// Parses Markdown script text into structured render blocks and a flat token stream using
/// language-aware spoken-form variant expansion.
pub fn parse_markdown_with_language(
  input: &str,
  blockquotes_are_cues: bool,
  language: SpeechLanguage,
) -> ScriptDocument {
  let mut builder = ScriptBuilder::new(blockquotes_are_cues, language);
  let parser = Parser::new_ext(input, Options::empty());

  for event in parser {
    builder.handle_event(event);
  }
  builder.finish()
}

struct ScriptBuilder {
  blockquotes_are_cues: bool,
  language: SpeechLanguage,
  blocks: Vec<ScriptBlock>,
  tokens: Vec<ScriptToken>,
  spoken_word_count: usize,
  current_block: Option<ScriptBlock>,
  list_stack: Vec<Option<u64>>,
  blockquote_depth: usize,
  bold_depth: usize,
  italic_depth: usize,
  in_heading: bool,
  in_html_comment: bool,
  html_comment_buf: String,
  pending_cue: Option<Vec<(String, StyleFlags)>>,
}

impl ScriptBuilder {
  fn new(blockquotes_are_cues: bool, language: SpeechLanguage) -> Self {
    Self {
      blockquotes_are_cues,
      language,
      blocks: Vec::new(),
      tokens: Vec::new(),
      spoken_word_count: 0,
      current_block: None,
      list_stack: Vec::new(),
      blockquote_depth: 0,
      bold_depth: 0,
      italic_depth: 0,
      in_heading: false,
      in_html_comment: false,
      html_comment_buf: String::new(),
      pending_cue: None,
    }
  }

  fn finish(mut self) -> ScriptDocument {
    self.flush_html_comment();
    self.flush_block();
    ScriptDocument {
      blocks: self.blocks,
      tokens: self.tokens,
      spoken_word_count: self.spoken_word_count,
    }
  }

  fn handle_event(&mut self, event: Event<'_>) {
    match event {
      Event::Start(tag) => self.handle_start(tag),
      Event::End(tag) => self.handle_end(tag),
      Event::Text(text) | Event::Code(text) => self.push_text(&text),
      Event::SoftBreak => self.push_break(" "),
      Event::HardBreak => self.push_break("\n"),
      Event::Rule => {
        self.flush_block();
        self.blocks.push(ScriptBlock {
          kind: BlockKind::HorizontalRule,
          spans: Vec::new(),
        });
      }
      Event::Html(html) => self.handle_html(&html, false),
      Event::InlineHtml(html) => self.handle_html(&html, true),
      _ => {}
    }
  }

  fn handle_start(&mut self, tag: Tag<'_>) {
    match tag {
      Tag::Heading { level, .. } => {
        self.flush_block();
        self.in_heading = true;
        self.current_block = Some(ScriptBlock {
          kind: BlockKind::Heading(heading_level_u8(level)),
          spans: Vec::new(),
        });
      }
      Tag::Paragraph => {
        if let Some(block) = &self.current_block {
          if matches!(block.kind, BlockKind::ListItem { .. }) {
            if !block.spans.is_empty() {
              self.push_break("\n");
            }
            return;
          }
          self.flush_block();
        }
        let kind = if self.blockquote_depth > 0 {
          BlockKind::BlockQuote
        } else {
          BlockKind::Paragraph
        };
        self.current_block = Some(ScriptBlock {
          kind,
          spans: Vec::new(),
        });
      }
      Tag::BlockQuote(_) => {
        self.flush_block();
        self.blockquote_depth += 1;
      }
      Tag::List(first_number) => {
        self.flush_block();
        self.list_stack.push(first_number);
      }
      Tag::Item => {
        self.flush_block();
        let depth = self.list_stack.len().saturating_sub(1) as u8;
        let ordered = self.list_stack.last_mut().and_then(|slot| {
          let current = *slot;
          if let Some(next) = slot {
            *next += 1;
          }
          current
        });
        self.current_block = Some(ScriptBlock {
          kind: BlockKind::ListItem { ordered, depth },
          spans: Vec::new(),
        });
      }
      Tag::Strong => self.bold_depth += 1,
      Tag::Emphasis => self.italic_depth += 1,
      Tag::HtmlBlock => {
        self.flush_block();
      }
      Tag::Link { .. } => {
        // Link destination is intentionally ignored; only inner text events are emitted.
        self.flush_unclosed_cue();
      }
      _ => {}
    }
  }

  fn handle_end(&mut self, tag: TagEnd) {
    match tag {
      TagEnd::Heading(_) => {
        self.flush_block();
        self.in_heading = false;
      }
      TagEnd::Paragraph => {
        let should_flush = self
          .current_block
          .as_ref()
          .is_some_and(|b| !matches!(b.kind, BlockKind::ListItem { .. }));
        if should_flush {
          self.flush_block();
        }
      }
      TagEnd::BlockQuote(_) => {
        self.flush_block();
        self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
      }
      TagEnd::List(_) => {
        self.flush_block();
        self.list_stack.pop();
      }
      TagEnd::Item => {
        self.flush_block();
      }
      TagEnd::Strong => self.bold_depth = self.bold_depth.saturating_sub(1),
      TagEnd::Emphasis => self.italic_depth = self.italic_depth.saturating_sub(1),
      TagEnd::HtmlBlock => {
        self.flush_html_comment();
      }
      _ => {}
    }
  }

  fn handle_html(&mut self, html: &str, inline: bool) {
    let trimmed = html.trim();
    if inline
      && (trimmed.eq_ignore_ascii_case("<br>")
        || trimmed.eq_ignore_ascii_case("<br/>")
        || trimmed.eq_ignore_ascii_case("<br />"))
    {
      self.push_break("\n");
      return;
    }

    if self.in_html_comment || trimmed.starts_with("<!--") {
      if !self.html_comment_buf.is_empty() {
        self.html_comment_buf.push(' ');
      }
      self.html_comment_buf.push_str(trimmed);
      self.in_html_comment = !trimmed.contains("-->");
      if !self.in_html_comment {
        self.flush_html_comment();
      }
    }
  }

  fn flush_html_comment(&mut self) {
    if self.html_comment_buf.is_empty() {
      return;
    }
    let raw = std::mem::take(&mut self.html_comment_buf);
    self.in_html_comment = false;
    let inner = raw
      .trim()
      .strip_prefix("<!--")
      .unwrap_or(&raw)
      .strip_suffix("-->")
      .unwrap_or(&raw)
      .trim();
    self.emit_token(raw.clone(), normalize_word(inner), false);
  }

  fn push_break(&mut self, sep: &str) {
    if sep == " " {
      let style = self.current_style(false);
      if let Some(segs) = &mut self.pending_cue {
        segs.push((" ".to_string(), style));
        return;
      }
    } else {
      self.flush_unclosed_cue();
    }

    let style = self.current_style(self.blockquote_depth > 0 && self.blockquotes_are_cues);
    if let Some(block) = &mut self.current_block {
      if let Some(last) = block.spans.last_mut() {
        if last.text.ends_with(char::is_whitespace) && sep == " " {
          return;
        }
        if last.style == style {
          last.text.push_str(sep);
          return;
        }
      }
      let next_id = self.tokens.len() as u32;
      block.spans.push(StyledSpan {
        text: sep.to_string(),
        style,
        token_range: next_id..next_id,
      });
    }
  }

  fn push_text(&mut self, text: &str) {
    if text.is_empty() {
      return;
    }
    self.ensure_block();

    let mut rest = text;
    while !rest.is_empty() {
      if self.pending_cue.is_some() {
        if let Some(end_idx) = rest.find(']') {
          let part = &rest[..=end_idx];
          let style = self.current_style(true);
          if let Some(segs) = &mut self.pending_cue {
            segs.push((part.to_string(), style));
          }
          self.emit_completed_cue();
          rest = &rest[end_idx + 1..];
        } else {
          let style = self.current_style(false);
          if let Some(segs) = &mut self.pending_cue {
            segs.push((rest.to_string(), style));
          }
          break;
        }
      } else if let Some(start_idx) = rest.find('[') {
        if start_idx > 0 {
          let before = &rest[..start_idx];
          let style = self.current_style(self.blockquote_depth > 0 && self.blockquotes_are_cues);
          self.emit_prose_segment(before, style);
        }
        let style = self.current_style(true);
        self.pending_cue = Some(vec![("[".to_string(), style)]);
        rest = &rest[start_idx + 1..];
      } else {
        let style = self.current_style(self.blockquote_depth > 0 && self.blockquotes_are_cues);
        self.emit_prose_segment(rest, style);
        break;
      }
    }
  }

  fn emit_completed_cue(&mut self) {
    let Some(segs) = self.pending_cue.take() else {
      return;
    };
    let cue_text: String = segs.into_iter().map(|(s, _)| s).collect();
    let style = self.current_style(true);
    let inner = cue_text
      .strip_prefix('[')
      .and_then(|s| s.strip_suffix(']'))
      .unwrap_or(&cue_text);
    let id = self.emit_token(cue_text.clone(), normalize_word(inner), false);
    self.append_span(cue_text, style, id..(id + 1));
  }

  fn flush_unclosed_cue(&mut self) {
    let Some(segs) = self.pending_cue.take() else {
      return;
    };
    let bq_cue = self.blockquote_depth > 0 && self.blockquotes_are_cues;
    for (seg, mut style) in segs {
      style.is_cue = bq_cue;
      self.emit_prose_segment(&seg, style);
    }
  }

  fn emit_prose_segment(&mut self, segment: &str, style: StyleFlags) {
    if segment.is_empty() {
      return;
    }
    let start_id = self.tokens.len() as u32;
    let is_spoken = !style.is_cue;
    for word in segment.split_whitespace() {
      let normalized = normalize_word(word);
      if !normalized.is_empty() {
        self.emit_token(word.to_string(), normalized, is_spoken);
      }
    }
    let end_id = self.tokens.len() as u32;
    self.append_span(segment.to_string(), style, start_id..end_id);
  }

  fn ensure_block(&mut self) {
    if self.current_block.is_none() {
      let kind = if self.blockquote_depth > 0 {
        BlockKind::BlockQuote
      } else {
        BlockKind::Paragraph
      };
      self.current_block = Some(ScriptBlock {
        kind,
        spans: Vec::new(),
      });
    }
  }

  fn current_style(&self, is_cue: bool) -> StyleFlags {
    StyleFlags {
      bold: self.bold_depth > 0,
      italic: self.italic_depth > 0,
      is_cue,
      is_heading: self.in_heading,
    }
  }

  fn emit_token(&mut self, raw_text: String, normalized: String, is_spoken: bool) -> u32 {
    let token_id = self.tokens.len() as u32;
    let (spoken_variants, phonetic_keys) = if is_spoken {
      let variants = expand_spoken_variants(&raw_text, self.language);
      let keys = phonetic_keys_for_variants(&variants);
      (variants, keys)
    } else {
      (Vec::new(), Vec::new())
    };
    if is_spoken {
      self.spoken_word_count += 1;
    }
    self.tokens.push(ScriptToken {
      token_id,
      raw_text,
      normalized,
      spoken_variants,
      phonetic_keys,
      is_spoken,
      y_top: 0.0,
      y_bottom: 0.0,
    });
    token_id
  }

  fn append_span(&mut self, text: String, style: StyleFlags, token_range: Range<u32>) {
    let Some(block) = &mut self.current_block else {
      return;
    };
    if let Some(last) = block.spans.last_mut()
      && last.style == style
      && last.token_range.end == token_range.start
    {
      last.text.push_str(&text);
      last.token_range.end = token_range.end;
      return;
    }
    block.spans.push(StyledSpan {
      text,
      style,
      token_range,
    });
  }

  fn flush_block(&mut self) {
    self.flush_unclosed_cue();
    if let Some(block) = self.current_block.take()
      && !block.spans.is_empty()
    {
      self.blocks.push(block);
    }
  }
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
  match level {
    HeadingLevel::H1 => 1,
    HeadingLevel::H2 => 2,
    HeadingLevel::H3 => 3,
    HeadingLevel::H4 => 4,
    HeadingLevel::H5 => 5,
    HeadingLevel::H6 => 6,
  }
}

fn normalize_word(word: &str) -> String {
  word
    .trim_matches(|c: char| !c.is_alphanumeric())
    .to_lowercase()
}
