use kprompter::playback::{PlaybackController, PlaybackMode, PlaybackState};
use kprompter::script::ScriptToken;
use kprompter::speech::CursorState;

fn sample_tokens(count: usize) -> Vec<ScriptToken> {
  (0..count)
    .map(|i| ScriptToken {
      token_id: i as u32,
      raw_text: format!("word{i}"),
      normalized: format!("word{i}"),
      spoken_variants: vec![format!("word{i}")],
      phonetic_keys: Vec::new(),
      is_spoken: true,
      y_top: (i / 5) as f32 * 48.0,
      y_bottom: (i / 5) as f32 * 48.0 + 40.0,
    })
    .collect()
}

fn cue_only_tokens(count: usize) -> Vec<ScriptToken> {
  (0..count)
    .map(|i| ScriptToken {
      token_id: i as u32,
      raw_text: format!("[cue{i}]"),
      normalized: String::new(),
      spoken_variants: Vec::new(),
      phonetic_keys: Vec::new(),
      is_spoken: false,
      y_top: i as f32 * 48.0,
      y_bottom: i as f32 * 48.0 + 40.0,
    })
    .collect()
}

#[test]
fn countdown_transitions_into_playing_without_scrolling_early() {
  let tokens = sample_tokens(100);
  let mut ctrl = PlaybackController::new(150, true, 3);
  ctrl.start_with_countdown();
  assert!(matches!(ctrl.state(), PlaybackState::Countdown { .. }));
  let y1 = ctrl.tick(1.5, &tokens, 80.0, 960.0);
  assert_eq!(y1, 0.0);
  let _ = ctrl.tick(1.6, &tokens, 80.0, 960.0);
  assert_eq!(ctrl.state(), PlaybackState::Playing);
  let y2 = ctrl.tick(0.5, &tokens, 80.0, 960.0);
  assert!(y2 > 0.0);
}

#[test]
fn manual_wpm_advances_proportionally_and_clamps_bounds() {
  let tokens = sample_tokens(200);
  let mut ctrl = PlaybackController::new(120, false, 0);
  ctrl.toggle_play_pause();
  let y_slow = ctrl.tick(1.0, &tokens, 80.0, 1920.0);
  ctrl.reset_to_top(false);
  ctrl.adjust_wpm(120); // 240 WPM
  assert_eq!(ctrl.manual_wpm(), 240);
  ctrl.toggle_play_pause();
  let y_fast = ctrl.tick(1.0, &tokens, 80.0, 1920.0);
  assert!((y_fast / y_slow - 2.0).abs() < 0.05);

  ctrl.adjust_wpm(500);
  assert_eq!(ctrl.manual_wpm(), 320);
  ctrl.adjust_wpm(-1000);
  assert_eq!(ctrl.manual_wpm(), 40);
  ctrl.set_manual_wpm(10);
  assert_eq!(ctrl.manual_wpm(), 40);
  ctrl.set_manual_wpm(999);
  assert_eq!(ctrl.manual_wpm(), 320);
}

#[test]
fn critically_damped_spring_converges_without_overshoot() {
  let tokens = sample_tokens(100);
  let mut ctrl = PlaybackController::new(140, false, 0);
  ctrl.set_target_token(40, &tokens, 80.0); // target y_top = 8 * 48 = 384 -> target_y = 304
  assert_eq!(ctrl.current_token_idx(), 40);
  let mut max_y = 0.0_f32;
  for _ in 0..120 {
    let y = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 960.0);
    max_y = max_y.max(y);
  }
  assert!(
    max_y <= 304.5,
    "spring must not overshoot target_y=304 (got {max_y})"
  );
  assert!((ctrl.scroll_y() - 304.0).abs() < 1.0);
}

#[test]
fn progress_and_eta_handle_empty_or_short_scripts_without_nan() {
  let ctrl = PlaybackController::new(150, false, 0);
  let stats = ctrl.progress(&[], 0.0);
  assert_eq!(stats.fraction, 0.0);
  assert_eq!(stats.remaining_seconds, 0);
  assert_eq!(stats.current_word_idx, 0);
  assert_eq!(stats.total_spoken_words, 0);

  let cues = cue_only_tokens(10);
  let cue_stats = ctrl.progress(&cues, 480.0);
  assert_eq!(cue_stats.fraction, 0.0);
  assert_eq!(cue_stats.remaining_seconds, 0);
  assert_eq!(cue_stats.current_word_idx, 0);
  assert_eq!(cue_stats.total_spoken_words, 0);

  let spoken = sample_tokens(150);
  let zero_height_stats = ctrl.progress(&spoken, 0.0);
  assert_eq!(zero_height_stats.fraction, 0.0);
  assert_eq!(zero_height_stats.remaining_seconds, 0);
  assert_eq!(zero_height_stats.total_spoken_words, 150);

  let start_stats = ctrl.progress(&spoken, 1440.0);
  assert_eq!(start_stats.fraction, 0.0);
  assert_eq!(start_stats.remaining_seconds, 60);
  assert_eq!(start_stats.current_word_idx, 0);
  assert_eq!(start_stats.total_spoken_words, 150);
}

#[test]
fn progress_and_eta_reflect_scroll_position_at_midpoint() {
  let tokens = sample_tokens(150);
  let mut ctrl = PlaybackController::new(150, false, 0);
  ctrl.manual_scroll_delta(720.0, &tokens, 80.0, 1440.0);
  for _ in 0..180 {
    ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1440.0);
  }
  let stats = ctrl.progress(&tokens, 1440.0);
  assert!((stats.fraction - 0.5).abs() < 0.01);
  assert!((74..=76).contains(&stats.current_word_idx));
  assert!((29..=31).contains(&stats.remaining_seconds));
  assert_eq!(stats.total_spoken_words, 150);
}

#[test]
fn manual_scroll_delta_clamps_bounds_and_updates_token() {
  let tokens = sample_tokens(100);
  let mut ctrl = PlaybackController::new(140, false, 0);
  ctrl.manual_scroll_delta(-100.0, &tokens, 80.0, 960.0);
  assert_eq!(ctrl.current_token_idx(), 0);

  ctrl.manual_scroll_delta(304.0, &tokens, 80.0, 960.0);
  assert_eq!(ctrl.current_token_idx(), 40);

  ctrl.manual_scroll_delta(10_000.0, &tokens, 80.0, 500.0);
  for _ in 0..180 {
    ctrl.tick(1.0 / 60.0, &tokens, 80.0, 960.0);
  }
  assert!((ctrl.scroll_y() - 500.0).abs() < 0.5);
}

#[test]
fn reset_to_top_clears_scroll_and_handles_countdown_settings() {
  let tokens = sample_tokens(100);
  let mut ctrl = PlaybackController::new(150, true, 3);
  ctrl.set_target_token(40, &tokens, 80.0);
  for _ in 0..120 {
    ctrl.tick(1.0 / 60.0, &tokens, 80.0, 960.0);
  }
  assert!(ctrl.scroll_y() > 200.0);

  ctrl.reset_to_top(false);
  assert_eq!(ctrl.scroll_y(), 0.0);
  assert_eq!(ctrl.current_token_idx(), 0);
  assert_eq!(ctrl.state(), PlaybackState::Paused);

  ctrl.reset_to_top(true);
  assert!(matches!(
    ctrl.state(),
    PlaybackState::Countdown { remaining_secs } if (remaining_secs - 3.0).abs() < f32::EPSILON
  ));

  ctrl.toggle_play_pause();
  assert_eq!(ctrl.state(), PlaybackState::Paused);

  // Restart (`reset_to_top(true)`) always shows the red countdown even if `countdown_enabled` is false.
  ctrl.set_countdown(false, 3);
  ctrl.reset_to_top(true);
  assert!(matches!(
    ctrl.state(),
    PlaybackState::Countdown { remaining_secs } if (remaining_secs - 3.0).abs() < f32::EPSILON
  ));

  // Explicit `start_with_countdown` still respects `countdown_enabled = false`.
  ctrl.set_countdown(false, 0);
  ctrl.start_with_countdown();
  assert_eq!(ctrl.state(), PlaybackState::Playing);
}

#[test]
fn countdown_after_manual_pause_respects_config_option() {
  let tokens = sample_tokens(120);
  let mut ctrl = PlaybackController::new(140, true, 3);
  assert!(!ctrl.countdown_after_pause());

  // Initial start from top enters countdown when countdown_enabled is true.
  ctrl.toggle_play_pause_interactive();
  assert!(matches!(ctrl.state(), PlaybackState::Countdown { .. }));
  ctrl.tick(3.1, &tokens, 80.0, 1152.0);
  assert_eq!(ctrl.state(), PlaybackState::Playing);

  // Manual pause + resume with countdown_after_pause=false resumes immediately.
  ctrl.toggle_play_pause_interactive();
  assert_eq!(ctrl.state(), PlaybackState::Paused);
  ctrl.toggle_play_pause_interactive();
  assert_eq!(ctrl.state(), PlaybackState::Playing);

  // Manual pause + resume with countdown_after_pause=true triggers countdown.
  ctrl.set_countdown_after_pause(true);
  ctrl.toggle_play_pause_interactive();
  assert_eq!(ctrl.state(), PlaybackState::Paused);
  ctrl.toggle_play_pause_interactive();
  assert!(matches!(
    ctrl.state(),
    PlaybackState::Countdown { remaining_secs } if (remaining_secs - 3.0).abs() < f32::EPSILON
  ));
  ctrl.tick(3.1, &tokens, 80.0, 1152.0);
  assert_eq!(ctrl.state(), PlaybackState::Playing);
}

#[test]
fn large_dt_is_clamped_and_invalid_inputs_do_not_produce_nan() {
  let tokens = sample_tokens(200);
  let mut ctrl_clamped = PlaybackController::new(160, false, 0);
  ctrl_clamped.toggle_play_pause();
  let y_huge_dt = ctrl_clamped.tick(5.0, &tokens, 80.0, 1920.0);

  let mut ctrl_step = PlaybackController::new(160, false, 0);
  ctrl_step.toggle_play_pause();
  let y_cap_dt = ctrl_step.tick(0.1, &tokens, 80.0, 1920.0);
  assert!((y_huge_dt - y_cap_dt).abs() < 1e-5);

  let y_nan = ctrl_clamped.tick(f32::NAN, &tokens, 80.0, 1920.0);
  assert!(y_nan.is_finite());
  let y_neg = ctrl_clamped.tick(-1.0, &tokens, 80.0, 1920.0);
  assert!(y_neg.is_finite());

  let empty_y = ctrl_clamped.tick(0.1, &[], 80.0, 0.0);
  assert_eq!(empty_y, 0.0);
}

#[test]
fn voice_sync_mode_holds_until_target_token_changes() {
  let tokens = sample_tokens(100);
  let mut ctrl = PlaybackController::new(150, false, 0);
  ctrl.set_mode(PlaybackMode::VoiceSync);
  assert_eq!(ctrl.mode(), PlaybackMode::VoiceSync);
  ctrl.toggle_play_pause();
  let y = ctrl.tick(0.1, &tokens, 80.0, 960.0);
  assert_eq!(y, 0.0);

  ctrl.set_target_token(40, &tokens, 80.0);
  let y2 = ctrl.tick(0.1, &tokens, 80.0, 960.0);
  assert!(y2 > 0.0);
}

#[test]
fn voice_sync_applies_predictive_feedforward_while_speaking_and_decays_to_zero_on_silence() {
  let tokens = sample_tokens(120);
  let mut ctrl = PlaybackController::new(140, false, 0);
  ctrl.set_mode(PlaybackMode::VoiceSync);
  ctrl.toggle_play_pause();

  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20,
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 1000,
    },
    &tokens,
    80.0,
    1152.0,
  );
  // Advances smoothly during speaking with predictive lead capped near current token
  let mut y_prev = 0.0;
  for _ in 0..30 {
    let y = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1152.0);
    assert!(y >= y_prev);
    y_prev = y;
  }
  assert!(y_prev > 0.0);

  // When VAD drops to silence, feedforward stops and scroll settles smoothly without drifting away
  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20,
      speaking_rate_wpm: 160.0,
      is_speaking: false,
      confidence: 0.9,
      timestamp_ms: 1600,
    },
    &tokens,
    80.0,
    1152.0,
  );
  let mut settled = y_prev;
  for _ in 0..90 {
    settled = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1152.0);
  }
  let after_more_silence = ctrl.tick(0.5, &tokens, 80.0, 1152.0);
  assert!((after_more_silence - settled).abs() < 0.5);
}

#[test]
fn voice_sync_progress_eta_uses_rolling_voice_wpm() {
  let tokens = sample_tokens(200);
  let mut ctrl = PlaybackController::new(100, false, 0);
  ctrl.set_mode(PlaybackMode::VoiceSync);
  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 0,
      speaking_rate_wpm: 200.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 100,
    },
    &tokens,
    80.0,
    1920.0,
  );
  let stats = ctrl.progress(&tokens, 1920.0);
  assert!((stats.remaining_seconds as i32 - 60).abs() <= 2);
}

#[test]
fn voice_sync_lead_is_capped_and_effective_wpm_clamps_and_tracks_mode() {
  let tokens = sample_tokens(200);
  let mut ctrl = PlaybackController::new(110, false, 0);
  assert_eq!(ctrl.effective_wpm(), 110.0);
  assert!(!ctrl.is_voice_speaking());

  ctrl.set_mode(PlaybackMode::VoiceSync);
  // Before any voice cursor, effective_wpm falls back to manual WPM.
  assert_eq!(ctrl.effective_wpm(), 110.0);
  ctrl.toggle_play_pause();

  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20,    // anchor_y = 192 - 80 = 112
      speaking_rate_wpm: 400.0, // clamped to 260.0
      is_speaking: true,
      confidence: 0.95,
      timestamp_ms: 1000,
    },
    &tokens,
    80.0,
    1920.0,
  );
  assert_eq!(ctrl.effective_wpm(), 260.0);
  assert!(ctrl.is_voice_speaking());

  // Tick for several seconds: lead must stay capped at 1.5 * line_height_px (1.5 * 40 = 60).
  for _ in 0..300 {
    ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1920.0);
  }
  assert!(
    ctrl.scroll_y() <= 112.0 + 60.5,
    "lead exceeded 1.5 * line_height cap: scroll_y={}",
    ctrl.scroll_y()
  );
  assert!(ctrl.scroll_y() >= 112.0 + 55.0);

  // Changing target_word_index resets lead and updates clamped voice_wpm floor (60.0).
  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 21,   // still y_top=192, anchor_y=112
      speaking_rate_wpm: 20.0, // clamped to 60.0
      is_speaking: false,
      confidence: 0.9,
      timestamp_ms: 6000,
    },
    &tokens,
    80.0,
    1920.0,
  );
  assert_eq!(ctrl.effective_wpm(), 60.0);
  assert!(!ctrl.is_voice_speaking());
  for _ in 0..120 {
    ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1920.0);
  }
  assert!((ctrl.scroll_y() - 112.0).abs() < 0.5);

  ctrl.set_mode(PlaybackMode::ManualWpm);
  assert_eq!(ctrl.effective_wpm(), 110.0);
}

#[test]
fn voice_sync_manual_scroll_and_reset_do_not_drift_back_to_stale_anchor() {
  let tokens = sample_tokens(200);
  let mut ctrl = PlaybackController::new(140, false, 0);
  ctrl.set_mode(PlaybackMode::VoiceSync);
  ctrl.toggle_play_pause();

  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20, // anchor_y = 112.0
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 1000,
    },
    &tokens,
    80.0,
    1920.0,
  );
  for _ in 0..60 {
    ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1920.0);
  }

  // Manual scroll jump should sync voice_anchor_y and clear voice_lead_px so it settles at the new offset.
  ctrl.manual_scroll_delta(300.0, &tokens, 80.0, 1920.0);
  let mut y_after_jump = ctrl.scroll_y();
  for _ in 0..120 {
    y_after_jump = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1920.0);
  }
  assert!(
    y_after_jump > 350.0,
    "manual jump drifted back toward stale voice anchor: {y_after_jump}"
  );

  // Reset to top should keep scroll at 0.0 even in VoiceSync Playing/Paused state without drifting back.
  ctrl.reset_to_top(false);
  ctrl.toggle_play_pause();
  for _ in 0..60 {
    ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1920.0);
  }
  assert_eq!(ctrl.scroll_y(), 0.0);
  assert!(!ctrl.is_voice_speaking());
}

#[test]
fn clear_voice_speaking_and_manual_controls_clear_speaking_without_snapping() {
  let tokens = sample_tokens(200);
  let mut ctrl = PlaybackController::new(140, false, 0);
  ctrl.set_mode(PlaybackMode::VoiceSync);
  ctrl.toggle_play_pause();

  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20, // line y_top = 192, anchor_y = 112
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 1000,
    },
    &tokens,
    80.0,
    1920.0,
  );
  assert!(ctrl.is_voice_speaking());

  // Sub-line manual scroll delta clears voice_is_speaking and preserves the +6px target offset.
  ctrl.manual_scroll_delta(6.0, &tokens, 80.0, 1920.0);
  assert!(!ctrl.is_voice_speaking());
  assert_eq!(ctrl.current_token_idx(), 20);
  for _ in 0..120 {
    ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1920.0);
  }
  assert!(
    (ctrl.scroll_y() - 118.0).abs() < 0.5,
    "expected sub-line manual scroll offset 118.0, got {}",
    ctrl.scroll_y()
  );

  // clear_voice_speaking drops active speaking state without disturbing scroll_y or token index.
  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20,
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 1200,
    },
    &tokens,
    80.0,
    1920.0,
  );
  assert!(ctrl.is_voice_speaking());
  let before_y = ctrl.scroll_y();
  let before_tok = ctrl.current_token_idx();
  ctrl.clear_voice_speaking();
  assert!(!ctrl.is_voice_speaking());
  assert_eq!(ctrl.scroll_y(), before_y);
  assert_eq!(ctrl.current_token_idx(), before_tok);

  // set_target_token and pausing via toggle_play_pause also clear voice_is_speaking.
  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20,
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 1400,
    },
    &tokens,
    80.0,
    1920.0,
  );
  ctrl.set_target_token(25, &tokens, 80.0);
  assert!(!ctrl.is_voice_speaking());

  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 25,
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 1600,
    },
    &tokens,
    80.0,
    1920.0,
  );
  assert!(ctrl.is_voice_speaking());
  ctrl.toggle_play_pause();
  assert_eq!(ctrl.state(), PlaybackState::Paused);
  assert!(!ctrl.is_voice_speaking());
}

#[test]
fn large_jump_glides_smoothly_with_bounded_velocity_and_zero_overshoot() {
  let tokens = sample_tokens(200);
  let mut ctrl = PlaybackController::new(140, false, 0);
  // Target token 120 -> line 24 -> y_top = 1152.0 -> target_y = 1072.0
  ctrl.set_target_token(120, &tokens, 80.0);
  assert!(ctrl.is_settling());

  let dt = 1.0 / 60.0;
  let mut prev_y = 0.0_f32;
  let mut peak_speed = 0.0_f32;
  let mut max_y = 0.0_f32;
  for _ in 0..240 {
    let y = ctrl.tick(dt, &tokens, 80.0, 1920.0);
    let step_speed = (y - prev_y).abs() / dt;
    peak_speed = peak_speed.max(step_speed);
    max_y = max_y.max(y);
    prev_y = y;
  }

  assert!(
    peak_speed <= 900.0,
    "large jump peak speed should be smoothly bounded (<= 900 px/s), got {peak_speed}"
  );
  assert!(
    max_y <= 1072.5,
    "large jump must not overshoot target_y=1072.0 (got {max_y})"
  );
  assert!(
    (ctrl.scroll_y() - 1072.0).abs() < 1.0,
    "large jump should converge smoothly within 4s (got {})",
    ctrl.scroll_y()
  );
  assert!(!ctrl.is_settling());
}

#[test]
fn same_line_voice_token_advance_does_not_snap_scroll_backward() {
  // Tokens 20..25 all share line 4 (y_top = 192.0)
  let tokens = sample_tokens(120);
  let mut ctrl = PlaybackController::new(140, false, 0);
  ctrl.set_mode(PlaybackMode::VoiceSync);
  ctrl.toggle_play_pause();

  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 20,
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.9,
      timestamp_ms: 1000,
    },
    &tokens,
    80.0,
    1152.0,
  );
  // Advance 1.5s so scroll_y glides past line 4's anchor (112.0) with predictive lead
  let mut y_before = 0.0;
  for _ in 0..90 {
    y_before = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1152.0);
  }
  assert!(
    y_before > 112.0,
    "expected predictive lead ahead of 112.0, got {y_before}"
  );

  // Now ASR matches token 21 on the SAME line (y_top = 192.0): scroll must NOT jerk backward!
  ctrl.apply_voice_cursor(
    CursorState {
      target_word_index: 21,
      speaking_rate_wpm: 160.0,
      is_speaking: true,
      confidence: 0.92,
      timestamp_ms: 1600,
    },
    &tokens,
    80.0,
    1152.0,
  );
  let y_after = ctrl.tick(1.0 / 60.0, &tokens, 80.0, 1152.0);
  assert!(
    y_after >= y_before - 0.01,
    "same-line token advance must not jerk backward (before={y_before}, after={y_after})"
  );
}
