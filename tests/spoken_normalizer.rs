use std::path::Path;

use clap::Parser;
use kprompter::cli::{CliArgs, CliCommand, ModelsSubcommand, ScriptSource};
use kprompter::config::{AppConfig, AudioConfig, SpeechConfig, SpeechLanguage};
use kprompter::script::{
  expand_spoken_variants, extract_hotwords, parse_markdown, parse_markdown_with_language,
  phonetic_hash,
};

#[test]
fn expands_contractions_years_currency_percent_and_acronyms_in_english() {
  assert_eq!(
    expand_spoken_variants("don't", SpeechLanguage::English),
    vec!["dont", "do not"]
  );
  let year = expand_spoken_variants("2026", SpeechLanguage::English);
  assert!(year.contains(&"twenty twenty six".to_string()));
  assert!(year.contains(&"two thousand twenty six".to_string()));

  let money = expand_spoken_variants("$4.5M", SpeechLanguage::English);
  assert!(money.iter().any(|v| v.contains("four point five million")));

  let pct = expand_spoken_variants("15%", SpeechLanguage::English);
  assert!(pct.contains(&"fifteen percent".to_string()));

  let api = expand_spoken_variants("API", SpeechLanguage::English);
  assert!(api.contains(&"a p i".to_string()) && api.contains(&"api".to_string()));

  let ver = expand_spoken_variants("v2.1", SpeechLanguage::English);
  assert!(ver.iter().any(|v| v.contains("two point one")));

  // Curly apostrophe, ordinals, dotted/plural acronyms, hyphenated compounds, and edge years.
  assert_eq!(
    expand_spoken_variants("don’t", SpeechLanguage::English),
    vec!["dont", "do not"]
  );
  assert!(expand_spoken_variants("1st", SpeechLanguage::English).contains(&"first".to_string()));
  let usa = expand_spoken_variants("U.S.A.", SpeechLanguage::English);
  assert!(usa.contains(&"usa".to_string()) && usa.contains(&"u s a".to_string()));
  let apis = expand_spoken_variants("APIs", SpeechLanguage::English);
  assert!(apis.contains(&"apis".to_string()) && apis.contains(&"a p i s".to_string()));
  let hyphen = expand_spoken_variants("voice-synced", SpeechLanguage::English);
  assert!(hyphen.contains(&"voice synced".to_string()));
  let y2k = expand_spoken_variants("2005", SpeechLanguage::English);
  assert!(y2k.contains(&"two thousand five".to_string()));
  let y1905 = expand_spoken_variants("1905", SpeechLanguage::English);
  assert!(y1905.contains(&"nineteen oh five".to_string()));
  let gbp = expand_spoken_variants("£1", SpeechLanguage::English);
  assert!(gbp.contains(&"one pound".to_string()));
}

#[test]
fn phonetic_hash_matches_common_homophones_and_handles_utf8_safely() {
  assert_eq!(phonetic_hash("their"), phonetic_hash("there"));
  assert_eq!(phonetic_hash("cite"), phonetic_hash("site"));
  assert_eq!(phonetic_hash("know"), phonetic_hash("no"));
  assert_eq!(phonetic_hash("write"), phonetic_hash("right"));
  assert_eq!(phonetic_hash("to"), phonetic_hash("too"));
  assert_eq!(phonetic_hash("to"), phonetic_hash("two"));
  assert_ne!(phonetic_hash("podcast"), phonetic_hash("microphone"));

  // Review Focus #5: punctuation, long numbers, arbitrary UTF-8, mixed-case acronyms, Spanish accents
  assert!(expand_spoken_variants("...", SpeechLanguage::English).is_empty());
  let huge = expand_spoken_variants("999999999999999999999", SpeechLanguage::English);
  assert!(huge.len() <= 4);
  let es = expand_spoken_variants("español", SpeechLanguage::Spanish);
  assert_eq!(es, vec!["espanol"]);

  for weird in [
    "",
    "—",
    "🎙️",
    "こんにちは",
    "macOS",
    "gRPC",
    "ÁÉÍÓÚÜÑáéíóúüñ",
  ] {
    let variants = expand_spoken_variants(weird, SpeechLanguage::Multilingual);
    assert!(variants.len() <= 4);
    let _ = phonetic_hash(weird);
  }
}

#[test]
fn spanish_diacritics_and_numbers_expand_cleanly() {
  assert_eq!(
    expand_spoken_variants("canción", SpeechLanguage::Spanish),
    vec!["cancion"]
  );
  assert_eq!(
    expand_spoken_variants("pingüino", SpeechLanguage::Spanish),
    vec!["pinguino"]
  );
  let num_42 = expand_spoken_variants("42", SpeechLanguage::Spanish);
  assert!(num_42.contains(&"cuarenta y dos".to_string()));
  let num_2026 = expand_spoken_variants("2026", SpeechLanguage::Spanish);
  assert!(num_2026.contains(&"dos mil veintiseis".to_string()));
  let pct = expand_spoken_variants("15%", SpeechLanguage::Spanish);
  assert!(pct.contains(&"quince por ciento".to_string()));
}

#[test]
fn parse_markdown_populates_spoken_variants_and_extracts_hotwords() {
  let doc = parse_markdown("Using KWin and PipeWire in 2026 with API v2.1.", false);
  let tok_2026 = doc.tokens.iter().find(|t| t.raw_text == "2026").unwrap();
  assert!(
    tok_2026
      .spoken_variants
      .iter()
      .any(|v| v == "twenty twenty six")
  );
  assert!(!tok_2026.phonetic_keys.is_empty());
  let hotwords = extract_hotwords(&doc, 16);
  assert!(hotwords.iter().any(|h| h == "KWin"));
  assert!(hotwords.iter().any(|h| h == "PipeWire"));
  assert!(hotwords.iter().any(|h| h == "API"));
  assert!(!hotwords.iter().any(|h| h == "2026"));
  assert!(extract_hotwords(&doc, 0).is_empty());
  assert_eq!(extract_hotwords(&doc, 2).len(), 2);

  let doc_cues = parse_markdown("[PAUSE] <!-- KWin --> Using Wayland in Seattle.", false);
  let cue_hw = extract_hotwords(&doc_cues, 10);
  assert!(!cue_hw.iter().any(|h| h == "PAUSE" || h == "KWin"));
  assert!(cue_hw.iter().any(|h| h == "Wayland"));
  assert!(cue_hw.iter().any(|h| h == "Seattle"));

  let doc_es = parse_markdown_with_language("Hola español 25", false, SpeechLanguage::Spanish);
  let tok_25 = doc_es.tokens.iter().find(|t| t.raw_text == "25").unwrap();
  assert!(tok_25.spoken_variants.contains(&"veinticinco".to_string()));
}

#[test]
fn app_config_phase2_defaults_roundtrip_and_models_dir() {
  let cfg = AppConfig::default();
  assert_eq!(
    cfg.audio,
    AudioConfig {
      source_node: None,
      muted: false,
    }
  );
  assert_eq!(
    cfg.speech,
    SpeechConfig {
      active_model: "zipformer-en-int8".to_string(),
      language: SpeechLanguage::English,
      asr_threads: 2,
      vad_silence_ms: 300,
      hotwords_enabled: true,
      custom_models: Vec::new(),
    }
  );

  let models_dir = AppConfig::models_dir();
  assert!(models_dir.ends_with(Path::new("kprompter/models")));

  let partial = AppConfig::load_from_str(
    "[audio]\nsource_node = \"alsa_input.usb\"\nmuted = true\n[speech]\nlanguage = \"spanish\"\nasr_threads = 4\n",
  );
  assert!(partial.warning.is_none());
  assert_eq!(
    partial.config.audio.source_node.as_deref(),
    Some("alsa_input.usb")
  );
  assert!(partial.config.audio.muted);
  assert_eq!(partial.config.speech.language, SpeechLanguage::Spanish);
  assert_eq!(partial.config.speech.asr_threads, 4);
  assert_eq!(partial.config.speech.active_model, "zipformer-en-int8");
  assert_eq!(partial.config.speech.vad_silence_ms, 300);
  assert!(partial.config.speech.hotwords_enabled);

  // Full TOML serialization roundtrip preserves all Phase 2 fields.
  let full_cfg = AppConfig {
    audio: AudioConfig {
      source_node: Some("pipewire.mic.1".to_string()),
      muted: true,
    },
    speech: SpeechConfig {
      active_model: "zipformer-es-int8".to_string(),
      language: SpeechLanguage::Multilingual,
      asr_threads: 4,
      vad_silence_ms: 350,
      hotwords_enabled: false,
      custom_models: Vec::new(),
    },
    ..Default::default()
  };
  let encoded = toml::to_string_pretty(&full_cfg).unwrap();
  let decoded = AppConfig::load_from_str(&encoded);
  assert!(decoded.warning.is_none());
  assert_eq!(decoded.config, full_cfg);
}

#[test]
fn cli_models_subcommand_coexists_with_positional_script_and_voice_flag() {
  let plain_script = CliArgs::try_parse_from(["kprompter", "script.md"]).unwrap();
  assert!(!plain_script.voice);
  assert_eq!(
    plain_script.script_source(),
    ScriptSource::File("script.md".into())
  );
  assert_eq!(plain_script.command, None);

  let voice_only = CliArgs::try_parse_from(["kprompter", "--voice"]).unwrap();
  assert!(voice_only.voice);
  assert_eq!(voice_only.script_source(), ScriptSource::None);
  assert_eq!(voice_only.command, None);

  let voice_script = CliArgs::try_parse_from(["kprompter", "--voice", "script.md"]).unwrap();
  assert!(voice_script.voice);
  assert_eq!(
    voice_script.script_source(),
    ScriptSource::File("script.md".into())
  );
  assert_eq!(voice_script.command, None);

  let stdin = CliArgs::try_parse_from(["kprompter", "-", "--voice"]).unwrap();
  assert!(stdin.voice);
  assert_eq!(stdin.script_source(), ScriptSource::Stdin);
  assert_eq!(stdin.command, None);

  let list = CliArgs::try_parse_from(["kprompter", "models", "list"]).unwrap();
  assert_eq!(list.script_source(), ScriptSource::None);
  assert_eq!(
    list.command,
    Some(CliCommand::Models(ModelsSubcommand::List))
  );

  let dl =
    CliArgs::try_parse_from(["kprompter", "models", "download", "zipformer-en-int8"]).unwrap();
  assert_eq!(
    dl.command,
    Some(CliCommand::Models(ModelsSubcommand::Download {
      model_id: "zipformer-en-int8".to_string(),
      url: None,
      arch: None,
      sha256: None,
    }))
  );

  let verify_all = CliArgs::try_parse_from(["kprompter", "models", "verify"]).unwrap();
  assert_eq!(
    verify_all.command,
    Some(CliCommand::Models(ModelsSubcommand::Verify {
      model_id: None
    }))
  );

  let verify_one =
    CliArgs::try_parse_from(["kprompter", "models", "verify", "silero-vad"]).unwrap();
  assert_eq!(
    verify_one.command,
    Some(CliCommand::Models(ModelsSubcommand::Verify {
      model_id: Some("silero-vad".to_string()),
    }))
  );

  let remove =
    CliArgs::try_parse_from(["kprompter", "models", "remove", "zipformer-en-int8"]).unwrap();
  assert_eq!(
    remove.command,
    Some(CliCommand::Models(ModelsSubcommand::Remove {
      model_id: "zipformer-en-int8".to_string(),
    }))
  );
}
