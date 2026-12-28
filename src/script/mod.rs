pub mod markdown;
pub mod normalize;
pub mod watcher;

use std::ops::Range;

pub use markdown::{heading_scale, parse_markdown, parse_markdown_with_language};
pub use normalize::{expand_spoken_variants, extract_hotwords, phonetic_hash};
pub use watcher::ScriptWatcher;

/// Parsed Markdown script with block structure for rendering and a flat token stream for playback/alignment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScriptDocument {
  pub blocks: Vec<ScriptBlock>,
  pub tokens: Vec<ScriptToken>,
  pub spoken_word_count: usize,
}

impl ScriptDocument {
  /// Returns `(start_token_index, heading_text)` pairs in document order for all Markdown headings.
  pub fn headings(&self) -> Vec<(usize, String)> {
    self
      .blocks
      .iter()
      .filter(|block| matches!(block.kind, BlockKind::Heading(_)))
      .filter_map(|block| {
        let first_span = block
          .spans
          .iter()
          .find(|span| !span.token_range.is_empty())
          .or_else(|| block.spans.first())?;
        let text = block
          .spans
          .iter()
          .map(|span| span.text.as_str())
          .collect::<String>()
          .trim()
          .to_string();
        Some((first_span.token_range.start as usize, text))
      })
      .collect()
  }

  /// Resolves a 1-based heading index into its starting token index in `self.tokens`.
  ///
  /// Returns `None` for `0` or any index beyond the number of headings.
  pub fn heading_token_index(&self, one_based_index: usize) -> Option<usize> {
    let zero_based = one_based_index.checked_sub(1)?;
    self
      .headings()
      .get(zero_based)
      .map(|(token_idx, _)| *token_idx)
  }

  /// Returns the starting token index of the next Markdown heading strictly after `current_token_idx`.
  pub fn next_heading_token_index(&self, current_token_idx: usize) -> Option<usize> {
    self
      .headings()
      .into_iter()
      .find(|(token_idx, _)| *token_idx > current_token_idx)
      .map(|(token_idx, _)| token_idx)
  }

  /// Returns the starting token index of the previous Markdown heading strictly before `current_token_idx`.
  pub fn prev_heading_token_index(&self, current_token_idx: usize) -> Option<usize> {
    self
      .headings()
      .into_iter()
      .rev()
      .find(|(token_idx, _)| *token_idx < current_token_idx)
      .map(|(token_idx, _)| token_idx)
  }

  /// Returns the token index at the start of the previous sentence before `current_token_idx`.
  pub fn prev_sentence_token_index(&self, current_token_idx: usize) -> Option<usize> {
    if self.tokens.is_empty() || current_token_idx == 0 {
      return Some(0);
    }
    let end = current_token_idx.min(self.tokens.len());
    // Step back at least two tokens so being right at a sentence start rewinds to the one before it.
    let mut i = end.saturating_sub(2);
    while i > 0 {
      let prev = self.tokens[i - 1].raw_text.trim_end();
      if prev.ends_with('.') || prev.ends_with('!') || prev.ends_with('?') {
        return Some(i);
      }
      i -= 1;
    }
    Some(0)
  }
}

/// Structural Markdown block containing styled inline spans.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptBlock {
  pub kind: BlockKind,
  pub spans: Vec<StyledSpan>,
}

/// Structural kind of a [`ScriptBlock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
  Heading(u8),
  Paragraph,
  ListItem { ordered: Option<u64>, depth: u8 },
  BlockQuote,
  HorizontalRule,
}

/// Contiguous run of text sharing inline style flags and a slice of [`ScriptToken`] IDs.
#[derive(Debug, Clone, PartialEq)]
pub struct StyledSpan {
  pub text: String,
  pub style: StyleFlags,
  pub token_range: Range<u32>,
}

/// Visual and semantic style attributes for a [`StyledSpan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StyleFlags {
  pub bold: bool,
  pub italic: bool,
  pub is_cue: bool,
  pub is_heading: bool,
}

/// Single word or cue token mapped between spoken normalization and rendered vertical layout bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptToken {
  pub raw_text: String,
  pub normalized: String,
  pub spoken_variants: Vec<String>,
  pub phonetic_keys: Vec<u32>,
  pub is_spoken: bool,
  pub y_top: f32,
  pub y_bottom: f32,
}

/// Re-anchors `old_cursor` from `old_doc` into `new_doc` using a 5-token spoken context window.
///
/// Matches exact normalized spoken words around the previous reading anchor, preferring the highest
/// overlap and breaking ties by proximity to `old_cursor`. Returns `0` when either document has no
/// spoken tokens or no context overlap exists.
pub fn reanchor_cursor(
  old_doc: &ScriptDocument,
  old_cursor: usize,
  new_doc: &ScriptDocument,
) -> usize {
  if old_doc.tokens.is_empty()
    || new_doc.tokens.is_empty()
    || old_doc.spoken_word_count == 0
    || new_doc.spoken_word_count == 0
  {
    return 0;
  }

  let old_spoken: Vec<(usize, &str)> = old_doc
    .tokens
    .iter()
    .enumerate()
    .filter(|(_, t)| t.is_spoken && !t.normalized.is_empty())
    .map(|(idx, t)| (idx, t.normalized.as_str()))
    .collect();

  let new_spoken: Vec<(usize, &str)> = new_doc
    .tokens
    .iter()
    .enumerate()
    .filter(|(_, t)| t.is_spoken && !t.normalized.is_empty())
    .map(|(idx, t)| (idx, t.normalized.as_str()))
    .collect();

  if old_spoken.is_empty() || new_spoken.is_empty() {
    return 0;
  }

  let clamped_old = old_cursor.min(old_doc.tokens.len().saturating_sub(1));
  let anchor_pos = old_spoken
    .iter()
    .position(|(idx, _)| *idx >= clamped_old)
    .unwrap_or(old_spoken.len() - 1);

  let win_start = anchor_pos.saturating_sub(2);
  let win_end = (anchor_pos + 3).min(old_spoken.len());
  let window = &old_spoken[win_start..win_end];
  let anchor_offset = anchor_pos - win_start;

  let mut best: Option<(usize, bool, usize, usize)> = None;
  for (cand_pos, &(new_token_idx, cand_word)) in new_spoken.iter().enumerate() {
    let mut overlap = 0usize;
    for (k, &(_, win_word)) in window.iter().enumerate() {
      let target_pos = cand_pos as isize + (k as isize - anchor_offset as isize);
      if target_pos >= 0
        && (target_pos as usize) < new_spoken.len()
        && new_spoken[target_pos as usize].1 == win_word
      {
        overlap += 1;
      }
    }

    if overlap == 0 {
      continue;
    }

    let center_match = cand_word == window[anchor_offset].1;
    let distance = new_token_idx.abs_diff(clamped_old);
    let replace = match best {
      None => true,
      Some((best_overlap, best_center, best_dist, _)) => {
        (overlap, center_match) > (best_overlap, best_center)
          || ((overlap, center_match) == (best_overlap, best_center) && distance < best_dist)
      }
    };
    if replace {
      best = Some((overlap, center_match, distance, new_token_idx));
    }
  }

  best.map_or(0, |(_, _, _, idx)| idx)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn prev_sentence_token_index_rewinds_across_punctuation() {
    let doc = parse_markdown("First sentence. Second sentence! Third line?", false);
    assert_eq!(doc.prev_sentence_token_index(0), Some(0));
    assert_eq!(doc.prev_sentence_token_index(1), Some(0));
    assert_eq!(doc.prev_sentence_token_index(3), Some(0));
    assert_eq!(doc.prev_sentence_token_index(5), Some(2));
  }
}
