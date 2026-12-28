use crate::script::ScriptToken;
use crate::speech::CursorState;

/// Minimum supported manual playback speed in words per minute.
pub const MIN_WPM: u16 = 40;
/// Maximum supported manual playback speed in words per minute.
pub const MAX_WPM: u16 = 320;

const MAX_DT_SECS: f32 = 0.1;
const SPRING_OMEGA_NEAR: f32 = 6.0;
const SPRING_OMEGA_JUMP: f32 = 4.2;
const JUMP_BLEND_START_PX: f32 = 60.0;
const JUMP_BLEND_END_PX: f32 = 260.0;
const MAX_JUMP_SPEED_PX_PER_SEC: f32 = 850.0;
const SETTLE_EPSILON_PX: f32 = 0.25;
const SETTLE_EPSILON_VEL: f32 = 0.5;
const FALLBACK_PX_PER_WORD: f32 = 8.0;
const VOICE_MIN_WPM: f32 = 60.0;
const VOICE_MAX_WPM: f32 = 260.0;
const VOICE_LEAD_SPEED_SCALE: f32 = 0.6;
const VOICE_MAX_LEAD_LINES: f32 = 1.5;
const VOICE_SILENCE_DECAY_RATE: f32 = 8.0;
const DEFAULT_LINE_HEIGHT_PX: f32 = 40.0;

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
  countdown_after_pause: bool,
  countdown_seconds: u8,
  paused_manually: bool,
  scroll_y: f32,
  target_y: f32,
  velocity: f32,
  current_token_idx: usize,
  voice_is_speaking: bool,
  voice_confidence: f32,
  voice_wpm: f32,
  voice_anchor_y: f32,
  voice_lead_px: f32,
  last_voice_token_idx: Option<usize>,
}

impl PlaybackController {
  /// Creates a new controller starting in `PlaybackState::Paused` at scroll offset `0.0`.
  pub fn new(manual_wpm: u16, countdown_enabled: bool, countdown_seconds: u8) -> Self {
    Self {
      mode: PlaybackMode::ManualWpm,
      state: PlaybackState::Paused,
      manual_wpm: manual_wpm.clamp(MIN_WPM, MAX_WPM),
      countdown_enabled,
      countdown_after_pause: false,
      countdown_seconds,
      paused_manually: false,
      scroll_y: 0.0,
      target_y: 0.0,
      velocity: 0.0,
      current_token_idx: 0,
      voice_is_speaking: false,
      voice_confidence: 1.0,
      voice_wpm: 0.0,
      voice_anchor_y: 0.0,
      voice_lead_px: 0.0,
      last_voice_token_idx: None,
    }
  }

  /// Returns the active [`PlaybackMode`].
  pub fn mode(&self) -> PlaybackMode {
    self.mode
  }

  /// Sets the active [`PlaybackMode`], syncing voice anchors across mode switches.
  pub fn set_mode(&mut self, mode: PlaybackMode) {
    if self.mode != mode {
      self.mode = mode;
      self.voice_lead_px = 0.0;
      self.voice_anchor_y = self.target_y;
      if mode != PlaybackMode::VoiceSync {
        self.voice_is_speaking = false;
      }
    }
  }

  /// Returns the active pacing speed in WPM (rolling voice WPM in `VoiceSync` when valid, else manual WPM).
  pub fn effective_wpm(&self) -> f32 {
    if self.mode == PlaybackMode::VoiceSync && self.voice_wpm.is_finite() && self.voice_wpm > 0.0 {
      self.voice_wpm
    } else {
      f32::from(self.manual_wpm)
    }
  }

  /// Returns whether voice activity is currently active in voice-sync playback.
  pub fn is_voice_speaking(&self) -> bool {
    self.voice_is_speaking
  }

  /// Returns the latest alignment confidence reported by the speech worker (`0.0..=1.0`).
  pub fn voice_confidence(&self) -> f32 {
    self.voice_confidence
  }

  /// Clears active voice-speaking state without altering scroll position or target token.
  pub fn clear_voice_speaking(&mut self) {
    self.voice_is_speaking = false;
  }

  /// Returns the current [`PlaybackState`].
  pub fn state(&self) -> PlaybackState {
    self.state
  }

  /// Returns the current smoothed vertical scroll offset in logical pixels.
  pub fn scroll_y(&self) -> f32 {
    self.scroll_y
  }

  /// Returns true while the scroll spring is still gliding toward `target_y`.
  pub fn is_settling(&self) -> bool {
    (self.scroll_y - self.target_y).abs() > SETTLE_EPSILON_PX
      || self.velocity.abs() > SETTLE_EPSILON_VEL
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

  /// Controls whether resuming from a manual pause triggers the pre-roll countdown.
  pub fn set_countdown_after_pause(&mut self, enabled: bool) {
    self.countdown_after_pause = enabled;
  }

  /// Returns whether resuming from a manual pause triggers the pre-roll countdown.
  pub fn countdown_after_pause(&self) -> bool {
    self.countdown_after_pause
  }

  /// Returns the index of the current token near the reading line.
  pub fn current_token_idx(&self) -> usize {
    self.current_token_idx
  }

  /// Toggles between paused and playing states; an active countdown pauses.
  pub fn toggle_play_pause(&mut self) {
    match self.state {
      PlaybackState::Paused => {
        self.paused_manually = false;
        self.state = PlaybackState::Playing;
      }
      PlaybackState::Playing => {
        self.paused_manually = true;
        self.voice_is_speaking = false;
        self.state = PlaybackState::Paused;
      }
      PlaybackState::Countdown { .. } => {
        self.voice_is_speaking = false;
        self.state = PlaybackState::Paused;
      }
    }
  }

  /// Interactive Play/Pause toggle honoring start countdown and optional countdown-after-pause.
  pub fn toggle_play_pause_interactive(&mut self) {
    match self.state {
      PlaybackState::Paused => {
        let should_countdown = if self.paused_manually {
          self.countdown_after_pause
        } else {
          self.countdown_enabled && self.countdown_seconds > 0
        };
        if should_countdown {
          self.voice_is_speaking = false;
          self.state = PlaybackState::Countdown {
            remaining_secs: f32::from(self.countdown_seconds.max(1)),
          };
        } else {
          self.paused_manually = false;
          self.state = PlaybackState::Playing;
        }
      }
      PlaybackState::Playing => {
        self.paused_manually = true;
        self.voice_is_speaking = false;
        self.state = PlaybackState::Paused;
      }
      PlaybackState::Countdown { .. } => {
        self.voice_is_speaking = false;
        self.state = PlaybackState::Paused;
      }
    }
  }

  /// Starts playback, entering `Countdown` first when enabled with non-zero seconds.
  pub fn start_with_countdown(&mut self) {
    if self.countdown_enabled && self.countdown_seconds > 0 {
      self.voice_is_speaking = false;
      self.state = PlaybackState::Countdown {
        remaining_secs: f32::from(self.countdown_seconds),
      };
    } else {
      self.paused_manually = false;
      self.state = PlaybackState::Playing;
    }
  }

  /// Resets scroll state to the top of the script; restarting (`with_countdown = true`) always
  /// displays the pre-roll countdown before playback resumes.
  pub fn reset_to_top(&mut self, with_countdown: bool) {
    self.scroll_y = 0.0;
    self.target_y = 0.0;
    self.velocity = 0.0;
    self.current_token_idx = 0;
    self.voice_anchor_y = 0.0;
    self.voice_lead_px = 0.0;
    self.voice_is_speaking = false;
    self.last_voice_token_idx = None;
    self.paused_manually = false;
    if with_countdown {
      self.state = PlaybackState::Countdown {
        remaining_secs: f32::from(self.countdown_seconds.max(1)),
      };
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
    self.voice_lead_px = 0.0;
    self.voice_anchor_y = self.target_y;
    self.voice_is_speaking = false;
    self.last_voice_token_idx = None;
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
    } else {
      let idx = token_idx.min(tokens.len() - 1);
      self.current_token_idx = idx;
      let safe_reading_y = sanitize_non_negative(reading_line_y);
      let token_y = sanitize_non_negative(tokens[idx].y_top);
      self.target_y = (token_y - safe_reading_y).max(0.0);
    }
    self.voice_lead_px = 0.0;
    self.voice_anchor_y = self.target_y;
    self.voice_is_speaking = false;
    self.last_voice_token_idx = None;
  }

  /// Applies an aligned speech cursor snapshot, anchoring scroll and resetting feedforward lead on token change.
  pub fn apply_voice_cursor(
    &mut self,
    cursor: CursorState,
    tokens: &[ScriptToken],
    reading_line_y: f32,
    content_height: f32,
  ) {
    self.voice_is_speaking = cursor.is_speaking;
    self.voice_confidence = if cursor.confidence.is_finite() {
      cursor.confidence.clamp(0.0, 1.0)
    } else {
      0.0
    };
    if cursor.speaking_rate_wpm.is_finite() && cursor.speaking_rate_wpm > 0.0 {
      self.voice_wpm = cursor.speaking_rate_wpm.clamp(VOICE_MIN_WPM, VOICE_MAX_WPM);
    }

    let safe_content_height = sanitize_non_negative(content_height);
    if tokens.is_empty() {
      self.voice_anchor_y = 0.0;
      self.voice_lead_px = 0.0;
      self.current_token_idx = 0;
      self.target_y = 0.0;
      self.last_voice_token_idx = None;
      return;
    }

    let idx = cursor.target_word_index.min(tokens.len() - 1);
    let safe_reading_y = sanitize_non_negative(reading_line_y);
    let token_y = sanitize_non_negative(tokens[idx].y_top);
    let anchor_y = (token_y - safe_reading_y).clamp(0.0, safe_content_height);

    let anchor_delta = anchor_y - self.voice_anchor_y;
    if self.last_voice_token_idx != Some(idx) {
      if anchor_delta.abs() < 1.0 {
        // Same visual line: keep existing predictive lead so scroll never jerks backward mid-line.
      } else if anchor_delta > 0.0 {
        // Advancing to a lower line: absorb the line advance smoothly into existing lead.
        self.voice_lead_px = (self.voice_lead_px - anchor_delta).max(0.0);
      } else {
        // Backward retake jump: clear forward lead so the spring glides smoothly back.
        self.voice_lead_px = 0.0;
      }
    }
    self.last_voice_token_idx = Some(idx);

    self.voice_anchor_y = anchor_y;
    self.current_token_idx = idx;
    self.target_y = (self.voice_anchor_y + self.voice_lead_px).clamp(0.0, safe_content_height);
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
        self.paused_manually = false;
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

    if self.state == PlaybackState::Playing {
      match self.mode {
        PlaybackMode::ManualWpm => {
          let px_per_sec =
            wpm_to_px_per_sec(f32::from(self.manual_wpm), tokens, safe_content_height);
          self.target_y = (self.target_y + px_per_sec * dt).clamp(0.0, safe_content_height);
        }
        PlaybackMode::VoiceSync => {
          if self.voice_is_speaking {
            let line_height_px = current_line_height_px(tokens, self.current_token_idx);
            let max_lead_px = VOICE_MAX_LEAD_LINES * line_height_px;
            let lead_px_per_sec = VOICE_LEAD_SPEED_SCALE
              * wpm_to_px_per_sec(self.effective_wpm(), tokens, safe_content_height);
            self.voice_lead_px = (self.voice_lead_px + lead_px_per_sec * dt).min(max_lead_px);
          } else {
            self.voice_lead_px *= (-VOICE_SILENCE_DECAY_RATE * dt).exp();
            if self.voice_lead_px < 1e-4 {
              self.voice_lead_px = 0.0;
            }
          }
          self.target_y =
            (self.voice_anchor_y + self.voice_lead_px).clamp(0.0, safe_content_height);
        }
      }
    } else {
      self.target_y = self.target_y.clamp(0.0, safe_content_height);
    }

    // Adaptive critically damped spring with smooth speed ceiling: responsive for line-by-line
    // voice tracking while gliding smoothly without whiplash or overshoot on large jumps.
    let dx = self.scroll_y - self.target_y;
    let omega = effective_spring_omega(dx.abs());
    let exp = (-omega * dt).exp();
    let c = self.velocity + omega * dx;
    let mut next_x = self.target_y + (dx + c * dt) * exp;
    let mut next_v = (self.velocity - omega * c * dt) * exp;

    if next_v.abs() > MAX_JUMP_SPEED_PX_PER_SEC {
      let clamped_v = next_v.clamp(-MAX_JUMP_SPEED_PX_PER_SEC, MAX_JUMP_SPEED_PX_PER_SEC);
      let step_x = self.scroll_y + 0.5 * (self.velocity + clamped_v) * dt;
      next_x = if dx < 0.0 {
        step_x.min(self.target_y)
      } else {
        step_x.max(self.target_y)
      };
      next_v = clamped_v;
    }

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
    let wpm = self.effective_wpm();
    let remaining_seconds = if remaining_words <= 0.0 || !wpm.is_finite() || wpm <= 0.0 {
      0
    } else {
      ((remaining_words / wpm) * 60.0).ceil() as u32
    };

    ProgressStats {
      fraction,
      remaining_seconds,
      current_word_idx,
      total_spoken_words,
    }
  }
}

fn effective_spring_omega(distance_px: f32) -> f32 {
  let t = ((distance_px - JUMP_BLEND_START_PX) / (JUMP_BLEND_END_PX - JUMP_BLEND_START_PX))
    .clamp(0.0, 1.0);
  let smooth = t * t * (3.0 - 2.0 * t);
  SPRING_OMEGA_NEAR + (SPRING_OMEGA_JUMP - SPRING_OMEGA_NEAR) * smooth
}

fn wpm_to_px_per_sec(wpm: f32, tokens: &[ScriptToken], content_height: f32) -> f32 {
  if !wpm.is_finite() || wpm <= 0.0 {
    return 0.0;
  }
  let spoken_word_count = tokens.iter().filter(|t| t.is_spoken).count();
  let px_per_word = if spoken_word_count > 0 && content_height > 0.0 {
    content_height / spoken_word_count as f32
  } else {
    FALLBACK_PX_PER_WORD
  };
  (wpm / 60.0) * px_per_word
}

fn current_line_height_px(tokens: &[ScriptToken], idx: usize) -> f32 {
  if let Some(tok) = tokens.get(idx) {
    let h = tok.y_bottom - tok.y_top;
    if h.is_finite() && h > 0.0 {
      return h;
    }
  }
  tokens
    .iter()
    .find_map(|t| {
      let h = t.y_bottom - t.y_top;
      (h.is_finite() && h > 0.0).then_some(h)
    })
    .unwrap_or(DEFAULT_LINE_HEIGHT_PX)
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
