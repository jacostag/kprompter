use std::collections::VecDeque;

use crate::script::normalize::fold_diacritics;
use crate::script::{ScriptDocument, ScriptToken, phonetic_hash};

const EXACT_MATCH_SCORE: f32 = 3.0;
const PHONETIC_MATCH_SCORE: f32 = 2.2;
const FUZZY_MATCH_SCORE: f32 = 1.6;
const MISMATCH_PENALTY: f32 = -1.5;
const GAP_PENALTY: f32 = -1.0;
const FORWARD_PROGRESS_BONUS: f32 = 0.35;

const DEFAULT_WPM: f32 = 140.0;
const MIN_WPM: f32 = 60.0;
const MAX_WPM: f32 = 260.0;
const WPM_EMA_ALPHA: f32 = 0.25;
const MAX_WPM_SAMPLE_GAP_MS: u64 = 5_000;

/// Configuration parameters for [`ScriptConstrainedAligner`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignerConfig {
  pub tail_window_words: usize,
  pub local_lookback: usize,
  pub local_lookahead: usize,
  pub retake_lookback: usize,
  pub retake_miss_ms: u64,
  pub retake_min_consecutive: usize,
  pub skip_lookahead: usize,
  pub skip_miss_ms: u64,
  pub skip_min_consecutive: usize,
  pub min_levenshtein_similarity: f32,
}

impl Default for AlignerConfig {
  fn default() -> Self {
    Self {
      tail_window_words: 12,
      local_lookback: 2,
      local_lookahead: 20,
      retake_lookback: 30,
      retake_miss_ms: 1000,
      retake_min_consecutive: 3,
      skip_lookahead: 120,
      skip_miss_ms: 1500,
      skip_min_consecutive: 3,
      min_levenshtein_similarity: 0.75,
    }
  }
}

/// Classification of how an alignment update moved (or held) the reading cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryKind {
  Local,
  BackwardRetake,
  ForwardSkip,
  Hold,
}

/// Result produced by [`ScriptConstrainedAligner::ingest_partial_words`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignmentUpdate {
  pub cursor_token_idx: usize,
  pub confidence: f32,
  pub speaking_rate_wpm: f32,
  pub matched: bool,
  pub recovery_kind: RecoveryKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WordKey {
  norm: String,
  phonetic: u32,
}

impl WordKey {
  fn from_raw(raw: &str) -> Option<Self> {
    let norm = normalize_aligner_word(raw);
    if norm.is_empty() {
      return None;
    }
    // Avoid stripping digits into colliding consonant skeletons (e.g. "v2" vs "v3", "4.5m" vs "9m").
    let phonetic = if norm.chars().any(|c| c.is_ascii_digit()) {
      0
    } else {
      phonetic_hash(&norm)
    };
    Some(Self { norm, phonetic })
  }
}

#[derive(Debug, Clone)]
struct SpokenEntry {
  token_idx: usize,
  variants: Vec<Vec<WordKey>>,
  extra_phonetics: Vec<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
struct DpCell {
  score: f32,
  raw_match_score: f32,
  consec: u16,
  last_matched_consec: u16,
  matched_asr: u16,
  start_j: u16,
  last_matched_i: i16,
  last_matched_j: i16,
}

#[derive(Debug, Clone, Copy)]
struct WindowMatch {
  spoken_idx: usize,
  score: f32,
  confidence: f32,
  consec: usize,
  start_j: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowMode {
  Local,
  BackwardRetake,
  ForwardSkip,
}

/// Real-time script-constrained Needleman-Wunsch / semi-global aligner with backward retake
/// and forward skip recovery.
#[derive(Debug, Clone)]
pub struct ScriptConstrainedAligner {
  cfg: AlignerConfig,
  doc_token_count: usize,
  spoken: Vec<SpokenEntry>,
  cursor_spoken_idx: usize,
  cursor_token_idx: usize,
  tail_buffer: VecDeque<WordKey>,
  last_partial: Vec<WordKey>,
  local_miss_since_ms: Option<u64>,
  speaking_rate_wpm: f32,
  last_wpm_sample: Option<(usize, u64)>,
  // Reusable scratch storage to keep the DP hot path allocation-free.
  tail_scratch: Vec<WordKey>,
  norm_scratch: Vec<WordKey>,
  dp_cells: Vec<DpCell>,
  lev_prev: Vec<usize>,
  lev_curr: Vec<usize>,
}

impl ScriptConstrainedAligner {
  /// Builds an aligner over the spoken tokens of `doc`, starting at token index `0`.
  pub fn new(doc: &ScriptDocument, cfg: AlignerConfig) -> Self {
    let mut aligner = Self {
      cfg,
      doc_token_count: doc.tokens.len(),
      spoken: Vec::new(),
      cursor_spoken_idx: 0,
      cursor_token_idx: 0,
      tail_buffer: VecDeque::with_capacity(cfg.tail_window_words.max(1)),
      last_partial: Vec::new(),
      local_miss_since_ms: None,
      speaking_rate_wpm: DEFAULT_WPM,
      last_wpm_sample: None,
      tail_scratch: Vec::with_capacity(cfg.tail_window_words.max(1)),
      norm_scratch: Vec::with_capacity(32),
      dp_cells: Vec::with_capacity(128 * 16),
      lev_prev: Vec::with_capacity(64),
      lev_curr: Vec::with_capacity(64),
    };
    aligner.rebuild_spoken_index(doc);
    aligner.reset_to_token(0);
    aligner
  }

  /// Returns the current anchor token index in `doc.tokens`.
  pub fn cursor_token_idx(&self) -> usize {
    self.cursor_token_idx
  }

  /// Returns the smoothed speaking-rate EMA in words per minute (`60..=260`).
  pub fn speaking_rate_wpm(&self) -> f32 {
    self.speaking_rate_wpm
  }

  /// Jumps the cursor to `token_idx` and clears the sliding tail buffer and miss timers
  /// so stale ASR words cannot pull the cursor back.
  pub fn reset_to_token(&mut self, token_idx: usize) {
    self.tail_buffer.clear();
    self.last_partial.clear();
    self.local_miss_since_ms = None;
    self.last_wpm_sample = None;

    if self.spoken.is_empty() || self.doc_token_count == 0 {
      self.cursor_spoken_idx = 0;
      self.cursor_token_idx = 0;
      return;
    }

    let clamped = token_idx.min(self.doc_token_count - 1);
    self.cursor_token_idx = clamped;
    self.cursor_spoken_idx = self
      .spoken
      .iter()
      .position(|entry| entry.token_idx >= clamped)
      .unwrap_or(self.spoken.len() - 1);
  }

  /// Rebuilds the internal spoken-token index from `doc` and resets at `anchor_token_idx`.
  pub fn update_script(&mut self, doc: &ScriptDocument, anchor_token_idx: usize) {
    self.doc_token_count = doc.tokens.len();
    self.rebuild_spoken_index(doc);
    self.reset_to_token(anchor_token_idx);
  }

  /// Ingests the latest ASR partial word sequence at `now_ms` and returns the updated cursor state.
  pub fn ingest_partial_words(&mut self, words: &[String], now_ms: u64) -> AlignmentUpdate {
    if self.spoken.is_empty() || self.cfg.tail_window_words == 0 {
      self.cursor_token_idx = 0;
      return self.hold_update();
    }

    self.norm_scratch.clear();
    for raw in words {
      if let Some(key) = WordKey::from_raw(raw) {
        self.norm_scratch.push(key);
      }
    }

    if self.norm_scratch.is_empty() {
      return self.hold_update();
    }

    let newly_added = self.ingest_into_tail_buffer();
    if self.tail_buffer.is_empty() {
      return self.hold_update();
    }

    if newly_added == 0 {
      if self.local_miss_since_ms.is_none() {
        return self.hold_update();
      }
      self.tail_scratch.clear();
      self.tail_scratch.extend(self.tail_buffer.iter().cloned());
      return self
        .try_recovery_windows(now_ms, 0)
        .unwrap_or_else(|| self.hold_update());
    }

    self.tail_scratch.clear();
    self.tail_scratch.extend(self.tail_buffer.iter().cloned());
    let tail_len = self.tail_scratch.len();
    let new_start_j = tail_len.saturating_sub(newly_added);

    // 1. Evaluate Active Local Window, anchoring up to tail_len prior tokens while constraining
    //    winning endpoints to >= cursor_spoken_idx for strict monotonic local progression.
    let lookback = self.cfg.local_lookback.max(tail_len);
    let local_start = self.cursor_spoken_idx.saturating_sub(lookback);
    let local_end = (self.cursor_spoken_idx + self.cfg.local_lookahead + 1).min(self.spoken.len());
    if let Some(local_hit) = self.align_window(
      WindowMode::Local,
      local_start,
      local_end,
      new_start_j,
      self.local_miss_since_ms.is_some(),
    ) {
      let prev_spoken = self.cursor_spoken_idx;
      self.cursor_spoken_idx = local_hit.spoken_idx;
      self.cursor_token_idx = self.spoken[local_hit.spoken_idx].token_idx;
      self.local_miss_since_ms = None;
      self.update_speaking_rate(prev_spoken, local_hit.spoken_idx, now_ms);
      return AlignmentUpdate {
        cursor_token_idx: self.cursor_token_idx,
        confidence: local_hit.confidence,
        speaking_rate_wpm: self.speaking_rate_wpm,
        matched: true,
        recovery_kind: RecoveryKind::Local,
      };
    }

    // 2. Local window missed: start or inspect miss timer for retake / skip recovery.
    self.local_miss_since_ms.get_or_insert(now_ms);
    self
      .try_recovery_windows(now_ms, new_start_j)
      .unwrap_or_else(|| self.hold_update())
  }

  fn try_recovery_windows(&mut self, now_ms: u64, new_start_j: usize) -> Option<AlignmentUpdate> {
    let miss_since = self.local_miss_since_ms?;
    let elapsed_ms = now_ms.saturating_sub(miss_since);

    if elapsed_ms >= self.cfg.retake_miss_ms {
      let retake_start = self
        .cursor_spoken_idx
        .saturating_sub(self.cfg.retake_lookback);
      let retake_end = self
        .cursor_spoken_idx
        .saturating_sub(self.cfg.local_lookback);
      if retake_end > retake_start
        && let Some(retake_hit) = self.align_window(
          WindowMode::BackwardRetake,
          retake_start,
          retake_end,
          new_start_j,
          false,
        )
      {
        return Some(self.apply_recovery_hit(retake_hit, RecoveryKind::BackwardRetake, now_ms));
      }
    }

    if elapsed_ms >= self.cfg.skip_miss_ms {
      let skip_start =
        (self.cursor_spoken_idx + self.cfg.local_lookahead + 1).min(self.spoken.len());
      let skip_end = (self.cursor_spoken_idx + self.cfg.skip_lookahead + 1).min(self.spoken.len());
      if skip_start < skip_end
        && let Some(skip_hit) = self.align_window(
          WindowMode::ForwardSkip,
          skip_start,
          skip_end,
          new_start_j,
          false,
        )
      {
        return Some(self.apply_recovery_hit(skip_hit, RecoveryKind::ForwardSkip, now_ms));
      }
    }

    None
  }

  fn apply_recovery_hit(
    &mut self,
    hit: WindowMatch,
    recovery_kind: RecoveryKind,
    now_ms: u64,
  ) -> AlignmentUpdate {
    self.cursor_spoken_idx = hit.spoken_idx;
    self.cursor_token_idx = self.spoken[hit.spoken_idx].token_idx;
    self.local_miss_since_ms = None;
    self.last_wpm_sample = Some((hit.spoken_idx, now_ms));
    self.prune_tail_prefix(hit.start_j);
    AlignmentUpdate {
      cursor_token_idx: self.cursor_token_idx,
      confidence: hit.confidence,
      speaking_rate_wpm: self.speaking_rate_wpm,
      matched: true,
      recovery_kind,
    }
  }

  fn hold_update(&self) -> AlignmentUpdate {
    AlignmentUpdate {
      cursor_token_idx: self.cursor_token_idx,
      confidence: 0.0,
      speaking_rate_wpm: self.speaking_rate_wpm,
      matched: false,
      recovery_kind: RecoveryKind::Hold,
    }
  }

  fn rebuild_spoken_index(&mut self, doc: &ScriptDocument) {
    self.spoken.clear();
    for (idx, token) in doc.tokens.iter().enumerate() {
      if !token.is_spoken {
        continue;
      }
      if let Some(entry) = build_spoken_entry(idx, token) {
        self.spoken.push(entry);
      }
    }
  }

  fn ingest_into_tail_buffer(&mut self) -> usize {
    let cap = self.cfg.tail_window_words.max(1);
    let prev_len = self.last_partial.len();
    let cur_len = self.norm_scratch.len();
    let lcp = self
      .last_partial
      .iter()
      .zip(self.norm_scratch.iter())
      .take_while(|(a, b)| a == b)
      .count();

    let push_start = if lcp == prev_len {
      // Exact cumulative extension (or identical duplicate when cur_len == prev_len).
      lcp
    } else if prev_len >= 2
      && cur_len >= prev_len
      && lcp == prev_len - 1
      && !self.tail_buffer.is_empty()
    {
      // Streaming ASR revised its trailing partial word.
      self.tail_buffer.pop_back();
      lcp
    } else {
      // Fresh speech segment or delta words.
      0
    };

    let added = cur_len - push_start;
    if added > 0 {
      for word in &self.norm_scratch[push_start..] {
        if self.tail_buffer.len() >= cap {
          self.tail_buffer.pop_front();
        }
        self.tail_buffer.push_back(word.clone());
      }
    }

    self.last_partial.clear();
    self.last_partial.extend(self.norm_scratch.iter().cloned());
    added
  }

  fn prune_tail_prefix(&mut self, start_j: usize) {
    for _ in 0..start_j.min(self.tail_buffer.len()) {
      self.tail_buffer.pop_front();
    }
  }

  fn update_speaking_rate(&mut self, prev_spoken: usize, new_spoken: usize, now_ms: u64) {
    if new_spoken <= prev_spoken {
      return;
    }
    match self.last_wpm_sample {
      None => {
        self.last_wpm_sample = Some((new_spoken, now_ms));
      }
      Some((sample_spoken, sample_ms)) => {
        let dt_ms = now_ms.saturating_sub(sample_ms);
        let word_delta = new_spoken.saturating_sub(sample_spoken);
        if dt_ms == 0 || word_delta == 0 {
          return;
        }
        if dt_ms > MAX_WPM_SAMPLE_GAP_MS {
          self.last_wpm_sample = Some((new_spoken, now_ms));
          return;
        }
        let instant_wpm =
          ((word_delta as f32) / (dt_ms as f32 / 1000.0) * 60.0).clamp(MIN_WPM, MAX_WPM);
        self.speaking_rate_wpm = (WPM_EMA_ALPHA * instant_wpm
          + (1.0 - WPM_EMA_ALPHA) * self.speaking_rate_wpm)
          .clamp(MIN_WPM, MAX_WPM);
        self.last_wpm_sample = Some((new_spoken, now_ms));
      }
    }
  }

  fn align_window(
    &mut self,
    mode: WindowMode,
    win_start: usize,
    win_end: usize,
    new_start_j: usize,
    require_relock_pair: bool,
  ) -> Option<WindowMatch> {
    if win_start >= win_end || self.tail_scratch.is_empty() {
      return None;
    }

    let rows_m = win_end - win_start;
    let cols_n = self.tail_scratch.len();
    let stride = cols_n + 1;
    let needed = (rows_m + 1) * stride;
    self.dp_cells.clear();
    self.dp_cells.resize(needed, DpCell::default());

    let allow_partial_prefix = mode == WindowMode::Local;
    let min_sim = self.cfg.min_levenshtein_similarity;

    for i in 1..=rows_m {
      let spoken_idx = win_start + i - 1;
      let forward_bonus = if mode == WindowMode::Local
        && spoken_idx > self.cursor_spoken_idx
        && spoken_idx <= self.cursor_spoken_idx + 3
      {
        FORWARD_PROGRESS_BONUS
      } else {
        0.0
      };

      for j in 1..=cols_n {
        let mut best = DpCell::default();

        // 1. Gap in ASR (skip script token).
        let up = self.dp_cells[(i - 1) * stride + j];
        if up.score + GAP_PENALTY > best.score {
          best = DpCell {
            score: up.score + GAP_PENALTY,
            consec: 0,
            ..up
          };
        }

        // 2. Gap in script (skip ASR filler/noise word).
        let left = self.dp_cells[i * stride + (j - 1)];
        if left.score + GAP_PENALTY > best.score {
          best = DpCell {
            score: left.score + GAP_PENALTY,
            consec: 0,
            ..left
          };
        }

        // 3. Single-word match / mismatch.
        let entry = &self.spoken[spoken_idx];
        let asr_word = &self.tail_scratch[j - 1];
        let single_score = score_single_entry(
          entry,
          asr_word,
          min_sim,
          &mut self.lev_prev,
          &mut self.lev_curr,
        );
        let diag = self.dp_cells[(i - 1) * stride + (j - 1)];
        if single_score > 0.0 {
          consider_match_transition(&mut best, diag, single_score, forward_bonus, 1, j - 1, i, j);
        } else if diag.score + single_score > best.score {
          best = DpCell {
            score: diag.score + single_score,
            consec: 0,
            ..diag
          };
        }

        // 4. Multi-word spoken-form variants (e.g., "2026" -> "twenty twenty six").
        for variant in &entry.variants {
          let v_len = variant.len();
          if v_len < 2 {
            continue;
          }

          if j >= v_len
            && let Some((sum_score, matched_words)) = score_variant_slice(
              variant,
              &self.tail_scratch[j - v_len..j],
              min_sim,
              &mut self.lev_prev,
              &mut self.lev_curr,
            )
          {
            let prev = self.dp_cells[(i - 1) * stride + (j - v_len)];
            consider_match_transition(
              &mut best,
              prev,
              sum_score,
              forward_bonus,
              matched_words,
              j - v_len,
              i,
              j,
            );
          }

          if allow_partial_prefix && j == cols_n {
            let max_p = (v_len - 1).min(j);
            for p in 1..=max_p {
              if let Some(sum_score) = score_variant_prefix(
                &variant[..p],
                &self.tail_scratch[j - p..j],
                min_sim,
                &mut self.lev_prev,
                &mut self.lev_curr,
              ) {
                let prev = self.dp_cells[(i - 1) * stride + (j - p)];
                consider_match_transition(
                  &mut best,
                  prev,
                  sum_score,
                  forward_bonus,
                  p,
                  j - p,
                  i,
                  j,
                );
              }
            }
          }
        }

        self.dp_cells[i * stride + j] = best;
      }
    }

    self.select_window_winner(
      mode,
      win_start,
      rows_m,
      cols_n,
      new_start_j,
      require_relock_pair,
    )
  }

  fn select_window_winner(
    &self,
    mode: WindowMode,
    win_start: usize,
    rows_m: usize,
    cols_n: usize,
    new_start_j: usize,
    require_relock_pair: bool,
  ) -> Option<WindowMatch> {
    let stride = cols_n + 1;
    let mut best: Option<(WindowMatch, usize)> = None;

    for i in 1..=rows_m {
      let cell = self.dp_cells[i * stride + cols_n];
      if cell.score <= 0.0 || cell.last_matched_i <= 0 || cell.last_matched_j <= 0 {
        continue;
      }

      let last_j = cell.last_matched_j as usize;
      if last_j <= new_start_j {
        continue;
      }
      let trailing = cols_n.saturating_sub(last_j);
      if trailing > 1 {
        continue;
      }

      let matched_spoken_idx = win_start + (cell.last_matched_i as usize - 1);
      let consec = cell.last_matched_consec as usize;

      let passes_mode = match mode {
        WindowMode::Local => {
          let jumped_far = matched_spoken_idx > self.cursor_spoken_idx + 2;
          let isolated_single = consec < 2 && cell.matched_asr < 2;
          let single_word_after_discard = cell.start_j > 0 && isolated_single;
          let single_word_jump = jumped_far && consec < 2;
          let relock_unconfirmed = require_relock_pair && isolated_single;
          matched_spoken_idx >= self.cursor_spoken_idx
            && cell.score >= FUZZY_MATCH_SCORE
            && !single_word_after_discard
            && !single_word_jump
            && !relock_unconfirmed
        }
        WindowMode::BackwardRetake => {
          let retake_end = self
            .cursor_spoken_idx
            .saturating_sub(self.cfg.local_lookback);
          matched_spoken_idx < retake_end
            && consec >= self.cfg.retake_min_consecutive
            && cell.score >= (self.cfg.retake_min_consecutive as f32) * FUZZY_MATCH_SCORE
        }
        WindowMode::ForwardSkip => {
          matched_spoken_idx > self.cursor_spoken_idx + self.cfg.local_lookahead
            && consec >= self.cfg.skip_min_consecutive
            && cell.score >= (self.cfg.skip_min_consecutive as f32) * FUZZY_MATCH_SCORE
        }
      };

      if !passes_mode {
        continue;
      }

      let ideal = (cell.matched_asr.max(1) as f32) * EXACT_MATCH_SCORE;
      let confidence = (cell.raw_match_score / ideal).clamp(0.0, 1.0);
      let cand = WindowMatch {
        spoken_idx: matched_spoken_idx,
        score: cell.score,
        confidence,
        consec,
        start_j: cell.start_j as usize,
      };

      let replace = match best {
        None => true,
        Some((prev, prev_trailing)) => {
          let dist = matched_spoken_idx.abs_diff(self.cursor_spoken_idx);
          let prev_dist = prev.spoken_idx.abs_diff(self.cursor_spoken_idx);
          if (cand.score - prev.score).abs() > 1e-4 {
            cand.score > prev.score
          } else if trailing != prev_trailing {
            trailing < prev_trailing
          } else if mode != WindowMode::Local && cand.consec != prev.consec {
            cand.consec > prev.consec
          } else {
            dist < prev_dist
          }
        }
      };

      if replace {
        best = Some((cand, trailing));
      }
    }

    best.map(|(m, _)| m)
  }
}

#[allow(clippy::too_many_arguments)]
fn consider_match_transition(
  best: &mut DpCell,
  prev: DpCell,
  match_score: f32,
  forward_bonus: f32,
  matched_asr_delta: usize,
  span_start_j: usize,
  i: usize,
  j: usize,
) {
  let cand_score = prev.score + match_score + forward_bonus;
  let cand_consec = prev.consec.saturating_add(1);
  if cand_score > best.score || (cand_score == best.score && cand_consec > best.consec) {
    *best = DpCell {
      score: cand_score,
      raw_match_score: prev.raw_match_score + match_score,
      consec: cand_consec,
      last_matched_consec: cand_consec,
      matched_asr: prev.matched_asr.saturating_add(matched_asr_delta as u16),
      start_j: if prev.matched_asr == 0 {
        span_start_j as u16
      } else {
        prev.start_j
      },
      last_matched_i: i as i16,
      last_matched_j: j as i16,
    };
  }
}

fn build_spoken_entry(token_idx: usize, token: &ScriptToken) -> Option<SpokenEntry> {
  let mut variants: Vec<Vec<WordKey>> = Vec::with_capacity(token.spoken_variants.len() + 1);

  for variant_str in &token.spoken_variants {
    let words: Vec<WordKey> = variant_str
      .split_whitespace()
      .filter_map(WordKey::from_raw)
      .collect();
    if !words.is_empty() && !variants.contains(&words) {
      variants.push(words);
    }
  }

  if let Some(norm_key) = WordKey::from_raw(&token.normalized) {
    let already_present = variants
      .iter()
      .any(|v| v.len() == 1 && v[0].norm == norm_key.norm);
    if !already_present {
      variants.push(vec![norm_key]);
    }
  }

  let has_multi_word = variants.iter().any(|v| v.len() > 1);
  let mut extra_phonetics = Vec::new();
  if !has_multi_word {
    for &key in &token.phonetic_keys {
      if key == 0 {
        continue;
      }
      let covered = variants
        .iter()
        .any(|v| v.len() == 1 && v[0].phonetic == key);
      if !covered && !extra_phonetics.contains(&key) {
        extra_phonetics.push(key);
      }
    }
  }

  if variants.is_empty() && extra_phonetics.is_empty() {
    return None;
  }

  Some(SpokenEntry {
    token_idx,
    variants,
    extra_phonetics,
  })
}

fn normalize_aligner_word(raw: &str) -> String {
  let folded = fold_diacritics(raw);
  let trimmed = folded.trim_matches(|c: char| !c.is_alphanumeric());
  if trimmed.is_empty() || !trimmed.chars().any(char::is_alphanumeric) {
    return String::new();
  }
  trimmed.replace('\'', "")
}

fn score_single_entry(
  entry: &SpokenEntry,
  asr: &WordKey,
  min_sim: f32,
  lev_prev: &mut Vec<usize>,
  lev_curr: &mut Vec<usize>,
) -> f32 {
  let mut best = MISMATCH_PENALTY;
  for variant in &entry.variants {
    if variant.len() == 1 {
      let s = score_word_pair(&variant[0], asr, min_sim, lev_prev, lev_curr);
      if s > best {
        best = s;
      }
      if (best - EXACT_MATCH_SCORE).abs() < f32::EPSILON {
        return best;
      }
    }
  }

  if best < PHONETIC_MATCH_SCORE
    && asr.phonetic != 0
    && entry.extra_phonetics.contains(&asr.phonetic)
  {
    best = PHONETIC_MATCH_SCORE;
  }

  best
}

fn score_variant_slice(
  variant: &[WordKey],
  asr_slice: &[WordKey],
  min_sim: f32,
  lev_prev: &mut Vec<usize>,
  lev_curr: &mut Vec<usize>,
) -> Option<(f32, usize)> {
  let len = variant.len();
  if len < 2 || asr_slice.len() != len {
    return None;
  }

  let mut sum = 0.0_f32;
  let mut matched = 0usize;
  for (s_word, a_word) in variant.iter().zip(asr_slice.iter()) {
    let w_score = score_word_pair(s_word, a_word, min_sim, lev_prev, lev_curr);
    sum += w_score;
    if w_score > 0.0 {
      matched += 1;
    }
  }

  let valid = if len == 2 {
    matched == 2
  } else {
    matched * 2 > len
  };
  if valid && sum > 0.0 {
    Some((sum, matched))
  } else {
    None
  }
}

fn score_variant_prefix(
  prefix: &[WordKey],
  asr_slice: &[WordKey],
  min_sim: f32,
  lev_prev: &mut Vec<usize>,
  lev_curr: &mut Vec<usize>,
) -> Option<f32> {
  if prefix.is_empty() || prefix.len() != asr_slice.len() {
    return None;
  }
  if prefix.len() == 1 {
    if prefix[0].norm == asr_slice[0].norm {
      return Some(EXACT_MATCH_SCORE);
    }
    return None;
  }

  let mut sum = 0.0_f32;
  for (s_word, a_word) in prefix.iter().zip(asr_slice.iter()) {
    let w_score = score_word_pair(s_word, a_word, min_sim, lev_prev, lev_curr);
    if w_score <= 0.0 {
      return None;
    }
    sum += w_score;
  }
  Some(sum)
}

fn score_word_pair(
  script: &WordKey,
  asr: &WordKey,
  min_sim: f32,
  lev_prev: &mut Vec<usize>,
  lev_curr: &mut Vec<usize>,
) -> f32 {
  if script.norm == asr.norm {
    return EXACT_MATCH_SCORE;
  }
  if script.phonetic != 0 && script.phonetic == asr.phonetic {
    return PHONETIC_MATCH_SCORE;
  }
  if same_digit_sequence(&script.norm, &asr.norm)
    && normalized_levenshtein_sim(&script.norm, &asr.norm, min_sim, lev_prev, lev_curr) >= min_sim
  {
    return FUZZY_MATCH_SCORE;
  }
  MISMATCH_PENALTY
}

fn same_digit_sequence(a: &str, b: &str) -> bool {
  let mut da = a.bytes().filter(u8::is_ascii_digit);
  let mut db = b.bytes().filter(u8::is_ascii_digit);
  loop {
    match (da.next(), db.next()) {
      (Some(x), Some(y)) if x == y => continue,
      (None, None) => return true,
      _ => return false,
    }
  }
}

fn normalized_levenshtein_sim(
  a: &str,
  b: &str,
  min_sim: f32,
  prev: &mut Vec<usize>,
  curr: &mut Vec<usize>,
) -> f32 {
  let len_a = a.chars().count();
  let len_b = b.chars().count();
  let max_len = len_a.max(len_b);
  if max_len == 0 {
    return 1.0;
  }
  let max_allowed_dist = ((1.0 - min_sim) * max_len as f32).floor() as usize;
  if len_a.abs_diff(len_b) > max_allowed_dist {
    return 0.0;
  }

  prev.clear();
  prev.extend(0..=len_b);
  curr.resize(len_b + 1, 0);

  for (i, ca) in a.chars().enumerate() {
    curr[0] = i + 1;
    let mut row_min = curr[0];
    for (j, cb) in b.chars().enumerate() {
      let cost = usize::from(ca != cb);
      let val = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
      curr[j + 1] = val;
      if val < row_min {
        row_min = val;
      }
    }
    if row_min > max_allowed_dist {
      return 0.0;
    }
    std::mem::swap(prev, curr);
  }

  let dist = prev[len_b];
  1.0 - (dist as f32 / max_len as f32)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::script::parse_markdown;

  #[test]
  fn two_word_partial_revision_replaces_tail_without_duplicating_prefix() {
    let doc = parse_markdown("Hello world today.", false);
    let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());

    let _ = aligner.ingest_partial_words(&["hello".to_string(), "wor".to_string()], 200);
    let _ = aligner.ingest_partial_words(&["hello".to_string(), "world".to_string()], 400);

    let tail_words: Vec<&str> = aligner
      .tail_buffer
      .iter()
      .map(|k| k.norm.as_str())
      .collect();
    assert_eq!(tail_words, vec!["hello", "world"]);
  }
}
