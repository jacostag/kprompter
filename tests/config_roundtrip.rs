use std::io::Cursor;
use std::path::Path;

use clap::Parser;
use kprompter::cli::{CliArgs, ScriptInputError, ScriptSource, read_stdin_script};
use kprompter::config::{AppConfig, OverlayGeometry, ShellMode, ThemePreset};

#[test]
fn defaults_match_openspec_values() {
  let cfg = AppConfig::default();
  assert_eq!(cfg.shell_mode, ShellMode::LayerShell);
  assert!(cfg.overlay_interactive_default);
  assert_eq!(cfg.theme, ThemePreset::DarkTranslucent);
  assert!((cfg.background_opacity - 0.80).abs() < 1e-4);
  assert!((cfg.reading_line_ratio - 0.28).abs() < 1e-4);
  assert!(cfg.frosted_blur);
  assert_eq!(cfg.playback.manual_wpm, 140);
  assert_eq!(cfg.playback.countdown_seconds, 3);
  assert_eq!(cfg.geometry.width, 820);
  assert_eq!(cfg.geometry.height, 300);
  assert_eq!(cfg.geometry.top_margin, 8);
  assert_eq!(cfg.geometry.horizontal_offset, 0);
  assert_eq!(cfg.font.family, "Sans");
  assert!((cfg.font.base_size_px - 34.0).abs() < 1e-4);
  assert!((cfg.font.line_height - 1.45).abs() < 1e-4);
  assert!((cfg.font.padding_x - 32.0).abs() < 1e-4);
  assert!(cfg.playback.countdown_enabled);
  assert!(!cfg.playback.countdown_after_pause);
  assert!(cfg.playback.show_progress_eta);
}

#[test]
fn partial_toml_fills_missing_fields_from_defaults() {
  let res = AppConfig::load_from_str("pinned_output = \"DP-2\"\n[playback]\nmanual_wpm = 165\n");
  assert!(res.warning.is_none());
  assert_eq!(res.config.pinned_output.as_deref(), Some("DP-2"));
  assert_eq!(res.config.playback.manual_wpm, 165);
  assert_eq!(res.config.shell_mode, ShellMode::LayerShell);
  assert_eq!(res.config.playback.countdown_seconds, 3);
}

#[test]
fn malformed_toml_returns_defaults_with_warning() {
  let res = AppConfig::load_from_str("shell_mode = [broken");
  assert!(res.warning.is_some());
  assert_eq!(res.config, AppConfig::default());
}

#[test]
fn toml_roundtrip_preserves_all_fields() {
  let dir = std::env::temp_dir().join(format!("kprompter_cfg_test_{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  let path = dir.join("config.toml");
  let mut cfg = AppConfig {
    shell_mode: ShellMode::XdgToplevel,
    pinned_output: Some("HDMI-A-1".into()),
    geometry: OverlayGeometry {
      width: 920,
      height: 300,
      top_margin: 12,
      horizontal_offset: -40,
    },
    ..Default::default()
  };
  cfg.playback.countdown_after_pause = true;
  cfg.save(&path).unwrap();
  let loaded = AppConfig::load_or_default(&path);
  assert!(loaded.warning.is_none());
  assert_eq!(loaded.config, cfg);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_config_file_returns_defaults_without_warning() {
  let path = std::env::temp_dir().join("kprompter_nonexistent_config_123456.toml");
  let _ = std::fs::remove_file(&path);
  let loaded = AppConfig::load_or_default(&path);
  assert!(loaded.warning.is_none());
  assert_eq!(loaded.config, AppConfig::default());
}

#[test]
fn default_path_uses_xdg_kprompter_config_toml() {
  let path = AppConfig::default_path();
  assert!(path.ends_with(Path::new("kprompter/config.toml")));
}

#[test]
fn cli_parses_flags_and_script_sources() {
  let empty = CliArgs::try_parse_from(["kprompter"]).unwrap();
  assert_eq!(empty.script_source(), ScriptSource::None);
  assert!(!empty.setup);
  assert_eq!(empty.shell, None);
  assert_eq!(empty.wpm, None);

  let file = CliArgs::try_parse_from([
    "kprompter",
    "episode-12.md",
    "--setup",
    "--shell",
    "toplevel",
    "--wpm",
    "175",
  ])
  .unwrap();
  assert_eq!(
    file.script_source(),
    ScriptSource::File("episode-12.md".into())
  );
  assert!(file.setup);
  assert_eq!(file.shell, Some(ShellMode::XdgToplevel));
  assert_eq!(file.wpm, Some(175));

  let settings = CliArgs::try_parse_from(["kprompter", "--settings"]).unwrap();
  assert!(settings.setup);

  let stdin = CliArgs::try_parse_from(["kprompter", "-", "--shell", "layer"]).unwrap();
  assert_eq!(stdin.script_source(), ScriptSource::Stdin);
  assert_eq!(stdin.shell, Some(ShellMode::LayerShell));

  assert!(CliArgs::try_parse_from(["kprompter", "--shell", "invalid"]).is_err());
}

#[test]
fn read_stdin_script_validates_utf8_and_non_empty() {
  let ok = read_stdin_script(Cursor::new(b"# Title\nHello world\n")).unwrap();
  assert_eq!(ok, "# Title\nHello world\n");

  let empty_err = read_stdin_script(Cursor::new(b"")).unwrap_err();
  assert!(matches!(empty_err, ScriptInputError::Empty));

  let blank_err = read_stdin_script(Cursor::new(b"   \n\t\n")).unwrap_err();
  assert!(matches!(blank_err, ScriptInputError::Empty));

  let utf8_err = read_stdin_script(Cursor::new(&[0xff_u8, 0xfe, 0x00])).unwrap_err();
  assert!(matches!(utf8_err, ScriptInputError::InvalidUtf8(_)));
}
