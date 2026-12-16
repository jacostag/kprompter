use kprompter::config::SpeechLanguage;
use kprompter::script::{parse_markdown, parse_markdown_with_language};
use kprompter::speech::{AlignerConfig, CursorState, RecoveryKind, ScriptConstrainedAligner};

fn words(input: &str) -> Vec<String> {
  input.split_whitespace().map(str::to_string).collect()
}

#[test]
fn tracks_normal_progression_homophones_and_fuzzy_typos_monotonically() {
  let doc = parse_markdown(
    "Welcome back everyone. Today we cite their great podcast microphone setup.",
    false,
  );
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(&words("welcome back everyone"), 500);
  assert!(u1.matched);
  assert_eq!(u1.recovery_kind, RecoveryKind::Local);
  assert_eq!(doc.tokens[u1.cursor_token_idx].normalized, "everyone");

  // Homophones ("site", "there") + minor typo ("microfone") still align cleanly
  let u2 = aligner.ingest_partial_words(
    &words("welcome back everyone today we site there great podcast microfone"),
    1800,
  );
  assert!(u2.matched);
  assert_eq!(u2.recovery_kind, RecoveryKind::Local);
  assert_eq!(doc.tokens[u2.cursor_token_idx].normalized, "microphone");
  assert!((60.0..=260.0).contains(&u2.speaking_rate_wpm));
}

#[test]
fn adlib_freezes_cursor_and_resumes_when_speaker_returns_to_script() {
  let doc = parse_markdown(
    "First sentence ends here. Second sentence continues smoothly with clear words.",
    false,
  );
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(&words("first sentence ends here"), 500);
  let frozen_idx = u1.cursor_token_idx;

  let adlib = aligner.ingest_partial_words(
    &words("actually let me tell a quick funny story about coffee"),
    1200,
  );
  assert_eq!(adlib.cursor_token_idx, frozen_idx);
  assert_eq!(adlib.recovery_kind, RecoveryKind::Hold);
  assert!(!adlib.matched);

  let resume = aligner.ingest_partial_words(&words("second sentence continues smoothly"), 2000);
  assert!(resume.matched);
  assert_eq!(resume.recovery_kind, RecoveryKind::Local);
  assert!(resume.cursor_token_idx > frozen_idx);
  assert_eq!(doc.tokens[resume.cursor_token_idx].normalized, "smoothly");
}

#[test]
fn backward_retake_recovers_after_one_second_miss_with_three_consecutive_matches() {
  let md = "Start the episode with crisp audio levels and clear framing before diving into the main topic today.";
  let doc = parse_markdown(md, false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(
    &words("start the episode with crisp audio levels and clear framing before diving into"),
    2000,
  );
  let far_idx = u1.cursor_token_idx;

  // Speaker stumbles and restarts from the beginning (> 1.0s local miss)
  let _ = aligner.ingest_partial_words(&words("uh wait take two"), 2100);
  let retake = aligner.ingest_partial_words(&words("start the episode with crisp"), 3200);
  assert!(retake.matched);
  assert_eq!(retake.recovery_kind, RecoveryKind::BackwardRetake);
  assert!(retake.cursor_token_idx < far_idx);
  assert_eq!(doc.tokens[retake.cursor_token_idx].normalized, "crisp");
}

#[test]
fn forward_skip_jumps_paragraph_after_1500ms_and_manual_reset_clears_tail() {
  let md = "Alpha one two three. ".repeat(8) + "Final conclusion arrives right now with applause.";
  let doc = parse_markdown(&md, false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let _ = aligner.ingest_partial_words(&words("alpha one two three"), 500);
  let _ = aligner.ingest_partial_words(&words("skipping ahead"), 600);
  let jump = aligner.ingest_partial_words(&words("final conclusion arrives right now"), 2200);
  assert!(jump.matched);
  assert_eq!(jump.recovery_kind, RecoveryKind::ForwardSkip);
  assert_eq!(doc.tokens[jump.cursor_token_idx].normalized, "now");

  // Review Focus #3: manual jump clears tail so prior words don't pull cursor back
  aligner.reset_to_token(0);
  let hold = aligner.ingest_partial_words(&[], 2300);
  assert_eq!(hold.cursor_token_idx, 0);
  assert_eq!(hold.recovery_kind, RecoveryKind::Hold);
}

#[test]
fn repeated_common_words_do_not_jump_backward() {
  let doc = parse_markdown("the cat and the dog and the bird and the fish", false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(&words("the cat and the dog and"), 1000);
  let pos1 = u1.cursor_token_idx;
  let u2 = aligner.ingest_partial_words(&words("the cat and the dog and the"), 1200);
  assert!(u2.cursor_token_idx >= pos1);
}

#[test]
fn aligns_multi_word_spoken_variants_for_years_currency_and_contractions() {
  let doc = parse_markdown(
    "Welcome to 2026 where we don't spend $4.5M today with 15% growth.",
    false,
  );
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());

  // Progressive partial across "2026" -> "twenty twenty six"
  let p1 = aligner.ingest_partial_words(&words("welcome to twenty"), 400);
  assert!(p1.matched);
  assert_eq!(doc.tokens[p1.cursor_token_idx].raw_text, "2026");

  let p2 = aligner.ingest_partial_words(&words("welcome to twenty twenty six"), 800);
  assert!(p2.matched);
  assert_eq!(doc.tokens[p2.cursor_token_idx].raw_text, "2026");

  // Continue through "don't" -> "do not", "$4.5M" -> "four point five million dollars", "today"
  let p3 = aligner.ingest_partial_words(
    &words(
      "welcome to twenty twenty six where we do not spend four point five million dollars today",
    ),
    2400,
  );
  assert!(p3.matched);
  assert_eq!(doc.tokens[p3.cursor_token_idx].normalized, "today");

  // Continue through "15%" -> "fifteen percent"
  let p4 = aligner.ingest_partial_words(
    &words(
      "welcome to twenty twenty six where we do not spend four point five million dollars today with fifteen percent growth",
    ),
    3100,
  );
  assert!(p4.matched);
  assert_eq!(doc.tokens[p4.cursor_token_idx].normalized, "growth");

  // Also verify alternative "two thousand twenty six" variant
  aligner.reset_to_token(0);
  let alt = aligner.ingest_partial_words(&words("welcome to two thousand twenty six where"), 3600);
  assert!(alt.matched);
  assert_eq!(doc.tokens[alt.cursor_token_idx].normalized, "where");
}

#[test]
fn handles_empty_cues_only_and_update_script_safely() {
  let empty_doc = parse_markdown("", false);
  let mut empty_aligner = ScriptConstrainedAligner::new(&empty_doc, AlignerConfig::default());
  let u_empty = empty_aligner.ingest_partial_words(&words("hello world"), 100);
  assert_eq!(u_empty.cursor_token_idx, 0);
  assert_eq!(u_empty.recovery_kind, RecoveryKind::Hold);
  assert!(!u_empty.matched);
  empty_aligner.reset_to_token(10);
  assert_eq!(
    empty_aligner
      .ingest_partial_words(&[], 200)
      .cursor_token_idx,
    0
  );

  let cues_doc = parse_markdown("[PAUSE] <!-- setup camera --> [SMILE]", false);
  let mut cues_aligner = ScriptConstrainedAligner::new(&cues_doc, AlignerConfig::default());
  let u_cues = cues_aligner.ingest_partial_words(&words("pause setup camera"), 300);
  assert_eq!(u_cues.cursor_token_idx, 0);
  assert_eq!(u_cues.recovery_kind, RecoveryKind::Hold);
  assert!(!u_cues.matched);

  // Script containing inline cues skips non-spoken tokens and clears tail on update_script
  let script_a = parse_markdown("One [PAUSE] two three four.", false);
  let script_b = parse_markdown("Five six seven eight nine.", false);
  cues_aligner.update_script(&script_a, 0);
  let ua = cues_aligner.ingest_partial_words(&words("one two three"), 800);
  assert!(ua.matched);
  assert_eq!(script_a.tokens[ua.cursor_token_idx].normalized, "three");

  cues_aligner.update_script(&script_b, 2);
  let ub = cues_aligner.ingest_partial_words(&[], 900);
  assert_eq!(ub.cursor_token_idx, 2);
  assert_eq!(ub.recovery_kind, RecoveryKind::Hold);

  // Verify CursorState public fields shape expected by downstream tasks
  let state = CursorState {
    target_word_index: ub.cursor_token_idx,
    speaking_rate_wpm: ub.speaking_rate_wpm,
    is_speaking: false,
    confidence: ub.confidence,
    timestamp_ms: 900,
  };
  assert_eq!(state.target_word_index, 2);
}

#[test]
fn retake_and_skip_respect_minimum_miss_durations() {
  let md = "Start the episode with crisp audio levels and clear framing before diving into. "
    .to_string()
    + &"Filler block one two three four. ".repeat(6)
    + "Final conclusion arrives right now.";
  let doc = parse_markdown(&md, false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());

  let u1 = aligner.ingest_partial_words(
    &words("start the episode with crisp audio levels and clear framing before diving into"),
    2000,
  );
  let anchor = u1.cursor_token_idx;

  // Miss begins at 2100ms; at 2900ms (800ms < 1000ms), BackwardRetake must still Hold
  let _ = aligner.ingest_partial_words(&words("uh wait"), 2100);
  let too_early_retake = aligner.ingest_partial_words(&words("start the episode with crisp"), 2900);
  assert_eq!(too_early_retake.recovery_kind, RecoveryKind::Hold);
  assert_eq!(too_early_retake.cursor_token_idx, anchor);

  // Repeating/holding across 3200ms (1100ms >= 1000ms) allows BackwardRetake to recover
  let retake = aligner.ingest_partial_words(&words("start the episode with crisp"), 3200);
  assert_eq!(retake.recovery_kind, RecoveryKind::BackwardRetake);
  assert_eq!(doc.tokens[retake.cursor_token_idx].normalized, "crisp");

  // Forward skip must Hold at 1200ms (< 1500ms) and trigger once >= 1500ms
  let _ = aligner.ingest_partial_words(&words("skipping"), 3300);
  let too_early_skip =
    aligner.ingest_partial_words(&words("final conclusion arrives right now"), 4500);
  assert_eq!(too_early_skip.recovery_kind, RecoveryKind::Hold);
  let skip = aligner.ingest_partial_words(&words("final conclusion arrives right now"), 4900);
  assert_eq!(skip.recovery_kind, RecoveryKind::ForwardSkip);
  assert_eq!(doc.tokens[skip.cursor_token_idx].normalized, "now");
}

#[test]
fn adlib_single_word_coincidence_stays_held_until_relocked() {
  let doc = parse_markdown(
    "First sentence ends here. Second sentence continues smoothly with clear words.",
    false,
  );
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());
  let u1 = aligner.ingest_partial_words(&words("first sentence ends here"), 500);
  let frozen = u1.cursor_token_idx;

  // Off-script ad-lib ending with a single coincidental script word ("with") must remain held
  let hold = aligner.ingest_partial_words(
    &words("actually let me tell a quick story about coffee with"),
    1100,
  );
  assert_eq!(hold.recovery_kind, RecoveryKind::Hold);
  assert_eq!(hold.cursor_token_idx, frozen);

  // Once 2+ consecutive real script words appear, aligner re-locks cleanly
  let relock = aligner.ingest_partial_words(&words("second sentence"), 1500);
  assert!(relock.matched);
  assert_eq!(relock.recovery_kind, RecoveryKind::Local);
  assert_eq!(doc.tokens[relock.cursor_token_idx].normalized, "sentence");
}

#[test]
fn spanish_diacritics_and_word_by_word_currency_stream_align_cleanly() {
  let es_doc = parse_markdown_with_language(
    "Hola amigos esta canción dura 25 minutos.",
    false,
    SpeechLanguage::Spanish,
  );
  let mut es_aligner = ScriptConstrainedAligner::new(&es_doc, AlignerConfig::default());
  let u_es = es_aligner.ingest_partial_words(
    &words("hola amigos esta cancion dura veinticinco minutos"),
    1200,
  );
  assert!(u_es.matched);
  assert_eq!(es_doc.tokens[u_es.cursor_token_idx].normalized, "minutos");

  let en_doc = parse_markdown("We raised $4.5M in 2026 fast.", false);
  let mut en_aligner = ScriptConstrainedAligner::new(&en_doc, AlignerConfig::default());
  let stream = [
    "we", "raised", "four", "point", "five", "million", "dollars", "uh", "in", "twenty", "twenty",
    "six", "fast",
  ];
  let mut last_idx = 0;
  for (step, _) in stream.iter().enumerate() {
    let prefix: Vec<String> = stream[..=step].iter().map(|s| (*s).to_string()).collect();
    let upd = en_aligner.ingest_partial_words(&prefix, 500 + (step as u64) * 120);
    assert!(
      upd.cursor_token_idx >= last_idx,
      "cursor stepped backward at step {step}: {} < {last_idx}",
      upd.cursor_token_idx
    );
    last_idx = upd.cursor_token_idx;
  }
  assert_eq!(en_doc.tokens[last_idx].normalized, "fast");
}

#[test]
fn wpm_ema_tracks_pace_within_clamped_bounds_and_handles_long_script() {
  let doc = parse_markdown(
    "One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen.",
    false,
  );
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());

  // First match establishes the WPM sample anchor at token 1 (2 words spoken).
  let u1 = aligner.ingest_partial_words(&words("one two"), 1000);
  assert!(u1.matched);
  assert!((u1.speaking_rate_wpm - 140.0).abs() < 1e-3);

  // Advance 10 words over 3.0s => 200 WPM instant -> EMA = 0.25 * 200 + 0.75 * 140 = 155 WPM.
  let u2 = aligner.ingest_partial_words(
    &words("one two three four five six seven eight nine ten eleven twelve"),
    4000,
  );
  assert!(u2.matched);
  assert!((u2.speaking_rate_wpm - 155.0).abs() < 1e-2);

  // Extreme burst (3 words in 10ms) clamps instant WPM to 260.0 -> EMA = 0.25 * 260 + 0.75 * 155 = 181.25.
  let u3 = aligner.ingest_partial_words(
    &words(
      "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen",
    ),
    4010,
  );
  assert!(u3.matched);
  assert!((60.0..=260.0).contains(&u3.speaking_rate_wpm));
  assert!((u3.speaking_rate_wpm - 181.25).abs() < 1e-2);

  // Verify 500-word script aligns cleanly across local steps without panic or drift.
  let long_md = (0..500)
    .map(|i| format!("word{i}"))
    .collect::<Vec<_>>()
    .join(" ");
  let long_doc = parse_markdown(&long_md, false);
  let mut long_aligner = ScriptConstrainedAligner::new(&long_doc, AlignerConfig::default());
  for i in (0..60).step_by(3) {
    let chunk = vec![
      format!("word{i}"),
      format!("word{}", i + 1),
      format!("word{}", i + 2),
    ];
    let u = long_aligner.ingest_partial_words(&chunk, 1000 + (i as u64) * 200);
    assert!(u.matched);
    assert_eq!(u.cursor_token_idx, i + 2);
  }
}

#[test]
fn trailing_unrecognized_word_preserves_streak_for_local_jump_retake_and_skip() {
  // 1. Local jump (> cursor + 2) with trailing == 1 incomplete/noise word
  let local_doc = parse_markdown("Alpha beta gamma delta epsilon zeta eta theta.", false);
  let mut local_aligner = ScriptConstrainedAligner::new(&local_doc, AlignerConfig::default());
  let start = local_aligner.ingest_partial_words(&words("alpha"), 500);
  assert_eq!(start.cursor_token_idx, 0);

  let local_jump = local_aligner.ingest_partial_words(&words("epsilon zeta eta zzznoise"), 900);
  assert!(local_jump.matched);
  assert_eq!(local_jump.recovery_kind, RecoveryKind::Local);
  assert_eq!(
    local_doc.tokens[local_jump.cursor_token_idx].normalized,
    "eta"
  );

  // 2. BackwardRetake with trailing == 1 incomplete/noise word
  let retake_doc = parse_markdown(
    "Start the episode with crisp audio levels and clear framing before diving into the main topic.",
    false,
  );
  let mut retake_aligner = ScriptConstrainedAligner::new(&retake_doc, AlignerConfig::default());
  let u1 = retake_aligner.ingest_partial_words(
    &words("start the episode with crisp audio levels and clear framing before diving into"),
    2000,
  );
  let far_idx = u1.cursor_token_idx;
  let _ = retake_aligner.ingest_partial_words(&words("uh wait take two"), 2100);
  let retake =
    retake_aligner.ingest_partial_words(&words("start the episode with crisp zzzpartial"), 3200);
  assert!(retake.matched);
  assert_eq!(retake.recovery_kind, RecoveryKind::BackwardRetake);
  assert!(retake.cursor_token_idx < far_idx);
  assert_eq!(
    retake_doc.tokens[retake.cursor_token_idx].normalized,
    "crisp"
  );

  // 3. ForwardSkip with trailing == 1 incomplete/noise word
  let skip_md =
    "Alpha one two three. ".repeat(8) + "Final conclusion arrives right now with applause.";
  let skip_doc = parse_markdown(&skip_md, false);
  let mut skip_aligner = ScriptConstrainedAligner::new(&skip_doc, AlignerConfig::default());
  let _ = skip_aligner.ingest_partial_words(&words("alpha one two three"), 500);
  let _ = skip_aligner.ingest_partial_words(&words("skipping ahead"), 600);
  let skip = skip_aligner.ingest_partial_words(
    &words("final conclusion arrives right now zzzpartial"),
    2200,
  );
  assert!(skip.matched);
  assert_eq!(skip.recovery_kind, RecoveryKind::ForwardSkip);
  assert_eq!(skip_doc.tokens[skip.cursor_token_idx].normalized, "now");
}

#[test]
fn backward_retake_enforces_exclusive_local_lookback_boundary() {
  let doc = parse_markdown(
    "Alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo.",
    false,
  );
  let cfg = AlignerConfig {
    local_lookback: 3,
    retake_lookback: 10,
    retake_min_consecutive: 3,
    ..AlignerConfig::default()
  };
  let mut aligner = ScriptConstrainedAligner::new(&doc, cfg);
  let u1 = aligner.ingest_partial_words(&words("alpha bravo charlie delta echo foxtrot golf"), 500);
  assert_eq!(doc.tokens[u1.cursor_token_idx].normalized, "golf");
  let cursor_golf = u1.cursor_token_idx;

  // Miss starts at 600ms; [cursor - 3, cursor) is "delta echo foxtrot" and must NOT retake.
  let _ = aligner.ingest_partial_words(&words("uh wait"), 600);
  let blocked = aligner.ingest_partial_words(&words("delta echo foxtrot"), 1800);
  assert_eq!(blocked.recovery_kind, RecoveryKind::Hold);
  assert_eq!(blocked.cursor_token_idx, cursor_golf);

  // Strictly before cursor - local_lookback (0..3: "alpha bravo charlie") recovers cleanly.
  let retake = aligner.ingest_partial_words(&words("alpha bravo charlie"), 2000);
  assert!(retake.matched);
  assert_eq!(retake.recovery_kind, RecoveryKind::BackwardRetake);
  assert_eq!(doc.tokens[retake.cursor_token_idx].normalized, "charlie");

  // Degenerate retake_lookback <= local_lookback gates cleanly without panic.
  let degenerate_cfg = AlignerConfig {
    local_lookback: 5,
    retake_lookback: 5,
    ..AlignerConfig::default()
  };
  let mut degenerate = ScriptConstrainedAligner::new(&doc, degenerate_cfg);
  let _ = degenerate.ingest_partial_words(&words("alpha bravo charlie delta echo foxtrot"), 500);
  let _ = degenerate.ingest_partial_words(&words("uh wait"), 600);
  let hold = degenerate.ingest_partial_words(&words("alpha bravo charlie"), 2000);
  assert_eq!(hold.recovery_kind, RecoveryKind::Hold);
}

#[test]
fn two_word_partial_revision_does_not_duplicate_prefix_in_tail_buffer() {
  // Script repeats "alpha beta"; if "alpha" were duplicated into ["alpha", "zzz", "alpha", "beta"],
  // the aligner would align alpha(1), zzz(gap), alpha(3), beta(4) and jump to token 4 (second "beta")
  // instead of token 2 (first "beta").
  let doc = parse_markdown("Intro alpha beta alpha beta gamma.", false);
  let mut aligner = ScriptConstrainedAligner::new(&doc, AlignerConfig::default());

  let p0 = aligner.ingest_partial_words(&words("intro"), 300);
  assert_eq!(p0.cursor_token_idx, 0);

  let p1 = aligner.ingest_partial_words(&words("alpha zzz"), 500);
  assert_eq!(p1.cursor_token_idx, 1);

  let p2 = aligner.ingest_partial_words(&words("alpha beta"), 700);
  assert!(p2.matched);
  assert_eq!(
    p2.cursor_token_idx, 2,
    "2-word partial revision must replace trailing word without duplicating 'alpha'"
  );

  let p3 = aligner.ingest_partial_words(&words("alpha beta alpha"), 900);
  assert!(p3.matched);
  assert_eq!(p3.cursor_token_idx, 3);
}
