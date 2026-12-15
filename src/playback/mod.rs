use crate::script::ScriptToken;

/// Minimum supported manual playback speed in words per minute.
pub const MIN_WPM: u16 = 40;
/// Maximum supported manual playback speed in words per minute.
pub const MAX_WPM: u16 = 320;

const MAX_DT_SECS: f32 = 0.1;
const SPRING_OMEGA: f32 = 10.0;
const FALLBACK_PX_PER_WORD: f32 = 8.0;

/// Active playback driver mode for the teleprompter scroll engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackMode {
  #[default]
  ManualWpm,
  VoiceSync,
}

/// Lifecycle state of teleprompter playback and pre-roll countdown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaybackState {
  Paused,
  Countdown { remaining_secs: f32 },
  Playing,
}

/// Readout metrics describing script completion and estimated remaining time.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ProgressStats {
  pub fraction: f32,
  pub remaining_seconds: u32,
  pub current_word_idx: usize,
  pub total_spoken_words: usize,
}

/// Controls scroll kinematics, manual WPM pacing, countdown state, and ETA progress.
#[derive(Debug, Clone)]
pub struct PlaybackController {
  mode: PlaybackMode,
  state: PlaybackState,
  manual_wpm: u16,
  countdown_enabled: bool,
  countdown_seconds: u8,
  scroll_y: f32,
  target_y: f32,
  velocity: f32,
  current_token_idx: usize,
}

impl PlaybackController {
  /// Creates a new controller starting in `PlaybackState::Paused` at scroll offset `0.0`.
  pub fn new(manual_wpm: u16, countdown_enabled: bool, countdown_seconds: u8) -> Self {
    Self {
      mode: PlaybackMode::ManualWpm,
      state: PlaybackState::Paused,
      manual_wpm: manual_wpm.clamp(MIN_WPM, MAX_WPM),
      countdown_enabled,
      countdown_seconds,
      scroll_y: 0.0,
      target_y: 0.0,
      velocity: 0.0,
      current_token_idx: 0,
    }
  }

  /// Returns the active [`PlaybackMode`].
  pub fn mode(&self) -> PlaybackMode {
    self.mode
  }

  /// Sets the active [`PlaybackMode`].
  pub fn set_mode(&mut self, mode: PlaybackMode) {
    self.mode = mode;
  }

  /// Returns the current [`PlaybackState`].
  pub fn state(&self) -> PlaybackState {
    self.state
  }

  /// Returns the current smoothed vertical scroll offset in logical pixels.
  pub fn scroll_y(&self) -> f32 {
    self.scroll_y
  }

  /// Returns the configured manual WPM speed, clamped to `40..=320`.
  pub fn manual_wpm(&self) -> u16 {
    self.manual_wpm
  }

  /// Sets the manual WPM speed, clamping to `40..=320`.
  pub fn set_manual_wpm(&mut self, wpm: u16) {
    self.manual_wpm = wpm.clamp(MIN_WPM, MAX_WPM);
  }

  /// Updates the pre-roll countdown configuration.
  pub fn set_countdown(&mut self, enabled: bool, seconds: u8) {
    self.countdown_enabled = enabled;
    self.countdown_seconds = seconds;
  }

  /// Returns the index of the current token near the reading line.
  pub fn current_token_idx(&self) -> usize {
    self.current_token_idx
  }

  /// Toggles between paused and playing states; an active countdown pauses.
  pub fn toggle_play_pause(&mut self) {
    self.state = match self.state {
      PlaybackState::Paused => PlaybackState::Playing,
      PlaybackState::Countdown { .. } | PlaybackState::Playing => PlaybackState::Paused,
    };
  }

  /// Starts playback, entering `Countdown` first when enabled with non-zero seconds.
  pub fn start_with_countdown(&mut self) {
    if self.countdown_enabled && self.countdown_seconds > 0 {
      self.state = PlaybackState::Countdown {
        remaining_secs: f32::from(self.countdown_seconds),
      };
    } else {
      self.state = PlaybackState::Playing;
    }
  }

  /// Resets scroll state to the top of the script and optionally starts a countdown.
  pub fn reset_to_top(&mut self, with_countdown: bool) {
    self.scroll_y = 0.0;
    self.target_y = 0.0;
    self.velocity = 0.0;
    self.current_token_idx = 0;
    if with_countdown {
      self.start_with_countdown();
    } else {
      self.state = PlaybackState::Paused;
    }
  }

  /// Adjusts manual WPM by `delta`, clamping the result to `40..=320`.
  pub fn adjust_wpm(&mut self, delta: i16) {
    let adjusted =
      (i32::from(self.manual_wpm) + i32::from(delta)).clamp(i32::from(MIN_WPM), i32::from(MAX_WPM));
    self.manual_wpm = adjusted as u16;
  }

  /// Applies a manual scroll offset delta (e.g. mouse wheel) to the spring target.
  pub fn manual_scroll_delta(
    &mut self,
    dy_px: f32,
    tokens: &[ScriptToken],
    reading_line_y: f32,
    max_scroll_y: f32,
  ) {
    if !dy_px.is_finite() {
      return;
    }
    let safe_max = sanitize_non_negative(max_scroll_y);
    self.target_y = (self.target_y + dy_px).clamp(0.0, safe_max);
    let safe_reading_y = sanitize_non_negative(reading_line_y);
    self.current_token_idx = if self.target_y <= 0.0 {
      0
    } else {
      token_at_y(tokens, self.target_y + safe_reading_y)
    };
  }

  /// Sets the spring target to align `token_idx` with `reading_line_y`.
  pub fn set_target_token(
    &mut self,
    token_idx: usize,
    tokens: &[ScriptToken],
    reading_line_y: f32,
  ) {
    if tokens.is_empty() {
      self.current_token_idx = 0;
      self.target_y = 0.0;
      return;
    }

    let idx = token_idx.min(tokens.len() - 1);
    self.current_token_idx = idx;
    let safe_reading_y = sanitize_non_negative(reading_line_y);
    let token_y = sanitize_non_negative(tokens[idx].y_top);
    self.target_y = (token_y - safe_reading_y).max(0.0);
  }

  /// Advances countdown timers, manual WPM target scroll, and critically damped spring kinematics.
  pub fn tick(
    &mut self,
    dt_secs: f32,
    tokens: &[ScriptToken],
    reading_line_y: f32,
    content_height: f32,
  ) -> f32 {
    let raw_dt = sanitize_non_negative(dt_secs);
    let safe_content_height = sanitize_non_negative(content_height);
    let safe_reading_y = sanitize_non_negative(reading_line_y);

    if raw_dt == 0.0 {
      self.scroll_y = self.scroll_y.clamp(0.0, safe_content_height);
      return self.scroll_y;
    }

    if let PlaybackState::Countdown { remaining_secs } = self.state {
      let next_remaining = remaining_secs - raw_dt;
      if next_remaining <= 0.0 {
        self.state = PlaybackState::Playing;
      } else {
        self.state = PlaybackState::Countdown {
          remaining_secs: next_remaining,
        };
      }
      self.scroll_y = self.scroll_y.clamp(0.0, safe_content_height);
      return self.scroll_y;
    }

    let dt = raw_dt.min(MAX_DT_SECS);

    if self.state == PlaybackState::Playing && self.mode == PlaybackMode::ManualWpm {
      let spoken_word_count = tokens.iter().filter(|t| t.is_spoken).count();
      let px_per_word = if spoken_word_count > 0 && safe_content_height > 0.0 {
        safe_content_height / spoken_word_count as f32
      } else {
        FALLBACK_PX_PER_WORD
      };
      let words_per_sec = f32::from(self.manual_wpm) / 60.0;
      self.target_y =
        (self.target_y + words_per_sec * px_per_word * dt).clamp(0.0, safe_content_height);
    } else {
      self.target_y = self.target_y.clamp(0.0, safe_content_height);
    }

    // Analytic critically damped spring (omega = 10.0 rad/s) prevents overshoot at 60-144Hz.
    let dx = self.scroll_y - self.target_y;
    let exp = (-SPRING_OMEGA * dt).exp();
    let c = self.velocity + SPRING_OMEGA * dx;
    let next_x = self.target_y + (dx + c * dt) * exp;
    let next_v = (self.velocity - SPRING_OMEGA * c * dt) * exp;

    if next_x <= 0.0 {
      self.scroll_y = 0.0;
      self.velocity = 0.0;
    } else if next_x >= safe_content_height {
      self.scroll_y = safe_content_height;
      self.velocity = 0.0;
    } else {
      self.scroll_y = next_x;
      self.velocity = next_v;
    }

    if self.scroll_y > 0.0 {
      self.current_token_idx = token_at_y(tokens, self.scroll_y + safe_reading_y);
    } else if self.target_y <= 0.0 {
      self.current_token_idx = 0;
    }

    self.scroll_y
  }

  /// Computes normalized completion fraction, word progress, and remaining ETA seconds.
  pub fn progress(&self, tokens: &[ScriptToken], content_height: f32) -> ProgressStats {
    let total_spoken_words = tokens.iter().filter(|t| t.is_spoken).count();
    if total_spoken_words == 0 || !content_height.is_finite() || content_height <= 0.0 {
      return ProgressStats {
        fraction: 0.0,
        remaining_seconds: 0,
        current_word_idx: 0,
        total_spoken_words,
      };
    }

    let fraction = (self.scroll_y / content_height).clamp(0.0, 1.0);
    let current_word_idx =
      ((fraction * total_spoken_words as f32).round() as usize).min(total_spoken_words);
    let remaining_words = total_spoken_words as f32 * (1.0 - fraction);
    let remaining_seconds = if remaining_words <= 0.0 {
      0
    } else {
      ((remaining_words / f32::from(self.manual_wpm)) * 60.0).ceil() as u32
    };

    ProgressStats {
      fraction,
      remaining_seconds,
      current_word_idx,
      total_spoken_words,
    }
  }
}

fn sanitize_non_negative(value: f32) -> f32 {
  if value.is_finite() && value > 0.0 {
    value
  } else {
    0.0
  }
}

fn token_at_y(tokens: &[ScriptToken], y: f32) -> usize {
  if tokens.is_empty() || !y.is_finite() || y <= 0.0 {
    return 0;
  }
  if !tokens.iter().any(|t| t.y_bottom > 0.0) {
    return 0;
  }
  tokens
    .iter()
    .position(|t| t.y_bottom > y)
    .unwrap_or(tokens.len() - 1)
}
