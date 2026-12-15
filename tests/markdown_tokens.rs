use kprompter::script::{
  BlockKind, ScriptWatcher, StyleFlags, heading_scale, parse_markdown, reanchor_cursor,
};

#[test]
fn parses_headings_emphasis_lists_hr_and_strips_link_urls() {
  let md = "# Intro\nWelcome to **Kprompter** with *live* [docs](https://example.com/secret).\n\n---\n- Item one\n";
  let doc = parse_markdown(md, false);
  let spoken: Vec<&str> = doc
    .tokens
    .iter()
    .filter(|t| t.is_spoken)
    .map(|t| t.normalized.as_str())
    .collect();
  assert_eq!(
    spoken,
    vec![
      "intro",
      "welcome",
      "to",
      "kprompter",
      "with",
      "live",
      "docs",
      "item",
      "one"
    ]
  );
  assert!(
    !spoken
      .iter()
      .any(|w| w.contains("https") || w.contains("example"))
  );
  assert_eq!(doc.spoken_word_count, 9);

  // Verify block kinds and heading / emphasis flags.
  assert!(matches!(doc.blocks[0].kind, BlockKind::Heading(1)));
  assert!(doc.blocks[0].spans.iter().all(|s| s.style.is_heading));
  assert!(
    doc
      .blocks
      .iter()
      .any(|b| matches!(b.kind, BlockKind::HorizontalRule))
  );
  assert!(doc.blocks.iter().any(|b| matches!(
    b.kind,
    BlockKind::ListItem {
      ordered: None,
      depth: 0
    }
  )));
  assert!(
    doc
      .blocks
      .iter()
      .flat_map(|b| &b.spans)
      .any(|s| s.style.bold && s.text.contains("Kprompter"))
  );
  assert!(
    doc
      .blocks
      .iter()
      .flat_map(|b| &b.spans)
      .any(|s| s.style.italic && s.text.contains("live"))
  );
}

#[test]
fn marks_bracket_cues_html_comments_and_optional_blockquotes_non_spoken() {
  let md = "Hello [PAUSE] world <!-- secret note -->\n\n> [SMILE] look at lens\n\nNext line";
  let doc = parse_markdown(md, true);
  let spoken: Vec<&str> = doc
    .tokens
    .iter()
    .filter(|t| t.is_spoken)
    .map(|t| t.normalized.as_str())
    .collect();
  assert_eq!(spoken, vec!["hello", "world", "next", "line"]);
  assert!(
    doc
      .tokens
      .iter()
      .any(|t| !t.is_spoken && t.raw_text.contains("[PAUSE]"))
  );
  assert!(
    doc
      .tokens
      .iter()
      .any(|t| !t.is_spoken && t.raw_text.contains("secret note"))
  );

  // HTML comments must not appear in rendered block spans.
  let rendered_text: String = doc
    .blocks
    .iter()
    .flat_map(|b| b.spans.iter().map(|s| s.text.as_str()))
    .collect();
  assert!(!rendered_text.contains("secret note"));
  assert!(rendered_text.contains("[PAUSE]"));

  // Blockquotes are spoken when blockquotes_are_cues is false.
  let spoken_bq = parse_markdown("> Speak this line", false);
  let bq_words: Vec<&str> = spoken_bq
    .tokens
    .iter()
    .filter(|t| t.is_spoken)
    .map(|t| t.normalized.as_str())
    .collect();
  assert_eq!(bq_words, vec!["speak", "this", "line"]);
}

#[test]
fn handles_empty_and_cues_only_scripts_safely() {
  let empty = parse_markdown("   \n\n", false);
  assert_eq!(empty.spoken_word_count, 0);
  assert!(empty.tokens.is_empty());
  assert_eq!(reanchor_cursor(&empty, 0, &empty), 0);
  assert_eq!(reanchor_cursor(&empty, 99, &empty), 0);

  let cues_only = parse_markdown("[PAUSE] <!-- note -->", false);
  assert_eq!(cues_only.spoken_word_count, 0);
  assert_eq!(reanchor_cursor(&cues_only, 0, &empty), 0);
  assert_eq!(reanchor_cursor(&empty, 0, &cues_only), 0);
}

#[test]
fn reanchor_preserves_reading_position_across_edits_above_cursor() {
  let old_doc = parse_markdown("One two three.\n\nAlpha beta gamma delta epsilon.", false);
  let new_doc = parse_markdown(
    "Inserted intro sentence here.\n\nOne two three.\n\nAlpha beta gamma delta epsilon.",
    false,
  );
  let old_idx = old_doc
    .tokens
    .iter()
    .position(|t| t.normalized == "gamma")
    .unwrap();
  let new_idx = reanchor_cursor(&old_doc, old_idx, &new_doc);
  assert_eq!(new_doc.tokens[new_idx].normalized, "gamma");
}

#[test]
fn reanchor_breaks_ties_using_proximity_to_old_cursor() {
  let old_doc = parse_markdown(
    "intro here.\n\nhello world again.\n\nmiddle section.\n\nhello world again.",
    false,
  );
  let new_doc = parse_markdown(
    "lead.\n\nhello world again.\n\nmiddle section.\n\nhello world again.",
    false,
  );
  // Target the second "world" in old_doc.
  let second_world = old_doc
    .tokens
    .iter()
    .rposition(|t| t.normalized == "world")
    .unwrap();
  let new_idx = reanchor_cursor(&old_doc, second_world, &new_doc);
  let expected = new_doc
    .tokens
    .iter()
    .rposition(|t| t.normalized == "world")
    .unwrap();
  assert_eq!(new_idx, expected);
}

#[test]
fn heading_scale_matches_levels_one_through_six() {
  assert!((heading_scale(1) - 1.60).abs() < 1e-5);
  assert!((heading_scale(2) - 1.35).abs() < 1e-5);
  assert!((heading_scale(3) - 1.15).abs() < 1e-5);
  assert!((heading_scale(4) - 1.05).abs() < 1e-5);
  assert!((heading_scale(5) - 1.00).abs() < 1e-5);
  assert!((heading_scale(6) - 0.95).abs() < 1e-5);
}

#[test]
fn parses_ordered_nested_lists_and_inline_cue_spans() {
  let md = "1. First\n   - Nested [LOOK AT CAMERA] item\n2. Second";
  let doc = parse_markdown(md, false);
  assert!(doc.blocks.iter().any(|b| matches!(
    b.kind,
    BlockKind::ListItem {
      ordered: Some(1),
      depth: 0
    }
  )));
  assert!(doc.blocks.iter().any(|b| matches!(
    b.kind,
    BlockKind::ListItem {
      ordered: None,
      depth: 1
    }
  )));
  assert!(doc.blocks.iter().any(|b| matches!(
    b.kind,
    BlockKind::ListItem {
      ordered: Some(2),
      depth: 0
    }
  )));
  let cue_span = doc
    .blocks
    .iter()
    .flat_map(|b| &b.spans)
    .find(|s| s.style.is_cue)
    .expect("expected cue span");
  assert_eq!(cue_span.text, "[LOOK AT CAMERA]");
  assert_eq!(
    StyleFlags {
      bold: false,
      italic: false,
      is_cue: true,
      is_heading: false
    },
    cue_span.style
  );
}

#[test]
fn handles_unclosed_brackets_and_multiline_html_comments() {
  let md = "Wait [unclosed bracket\n\n<!-- multi\nline comment -->\n\nDone";
  let doc = parse_markdown(md, false);
  let spoken: Vec<&str> = doc
    .tokens
    .iter()
    .filter(|t| t.is_spoken)
    .map(|t| t.normalized.as_str())
    .collect();
  assert_eq!(spoken, vec!["wait", "unclosed", "bracket", "done"]);
  assert!(
    doc
      .tokens
      .iter()
      .any(|t| !t.is_spoken && t.raw_text.contains("multi"))
  );
}

#[test]
fn watcher_fires_on_atomic_rename_save() {
  let dir = std::env::temp_dir().join(format!("kprompter_watch_test_{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let target = dir.join("script.md");
  let unrelated = dir.join("other.md");
  let tmp = dir.join(".script.md.tmp");
  std::fs::write(&target, "v1").unwrap();
  let (tx, rx) = std::sync::mpsc::channel();
  let _watcher = ScriptWatcher::start(target.clone(), move |p| {
    let _ = tx.send(p);
  })
  .unwrap();

  // Touching an unrelated file in the same directory should not trigger a reload.
  std::fs::write(&unrelated, "ignore me").unwrap();
  assert!(
    rx.recv_timeout(std::time::Duration::from_millis(250))
      .is_err()
  );

  // Atomic save burst (write tmp + rename over target) should coalesce into a reload.
  std::fs::write(&tmp, "v2").unwrap();
  std::fs::rename(&tmp, &target).unwrap();
  let changed = rx
    .recv_timeout(std::time::Duration::from_secs(2))
    .expect("atomic save should trigger watcher");
  assert_eq!(changed, target);
  // Burst should be debounced into a single event.
  assert!(
    rx.recv_timeout(std::time::Duration::from_millis(250))
      .is_err()
  );

  let _ = std::fs::remove_dir_all(&dir);
}
