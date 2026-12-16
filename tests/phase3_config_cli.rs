use clap::Parser;
use kprompter::cli::{CliArgs, CliCommand, CtlSubcommand};
use kprompter::config::{AppConfig, PipSide, WebcamMode};
use kprompter::script::parse_markdown;

#[test]
fn phase3_config_defaults_and_toml_roundtrip() {
  let cfg = AppConfig::default();
  assert_eq!(cfg.webcam.mode, WebcamMode::Off);
  assert_eq!(cfg.webcam.width, 1280);
  assert_eq!(cfg.webcam.height, 720);
  assert_eq!(cfg.webcam.fps, 30);
  assert!(cfg.webcam.mirror_self_view);
  assert!((cfg.webcam.dim_opacity - 0.40).abs() < 1e-4);
  assert!((cfg.webcam.blur_strength - 0.25).abs() < 1e-4);
  assert_eq!(cfg.webcam.pip_side, PipSide::Right);
  assert!((cfg.webcam.pip_scale - 0.30).abs() < 1e-4);
  assert!(cfg.shortcuts.enabled);

  let mut custom = cfg;
  custom.webcam.mode = WebcamMode::Detached;
  custom.webcam.pip_side = PipSide::Left;
  custom.webcam.source_node = Some("v4l2_input.pci-0000".into());
  custom.shortcuts.enabled = false;
  let encoded = toml::to_string_pretty(&custom).unwrap();
  let decoded = AppConfig::load_from_str(&encoded);
  assert!(decoded.warning.is_none());
  assert_eq!(decoded.config, custom);

  // Legacy config files with removed `pip_corner` key continue loading without warnings.
  let legacy = AppConfig::load_from_str("[webcam]\nmode = \"pip\"\npip_corner = \"top_left\"\n");
  assert!(legacy.warning.is_none());
  assert_eq!(legacy.config.webcam.mode, WebcamMode::Pip);
  assert_eq!(legacy.config.webcam.pip_side, PipSide::Right);
}

#[test]
fn cli_parses_webcam_flag_and_ctl_subcommands() {
  let with_cam = CliArgs::try_parse_from(["kprompter", "--webcam", "underlay", "ep.md"]).unwrap();
  assert_eq!(with_cam.webcam, Some(WebcamMode::Underlay));
  assert_eq!(with_cam.script.as_deref(), Some("ep.md"));

  let ctl_pause = CliArgs::try_parse_from(["kprompter", "ctl", "pause"]).unwrap();
  assert_eq!(
    ctl_pause.command,
    Some(CliCommand::Ctl(CtlSubcommand::Pause))
  );

  let ctl_jump = CliArgs::try_parse_from(["kprompter", "ctl", "jump-heading", "2"]).unwrap();
  assert_eq!(
    ctl_jump.command,
    Some(CliCommand::Ctl(CtlSubcommand::JumpHeading { index: 2 }))
  );

  let ctl_speed = CliArgs::try_parse_from(["kprompter", "ctl", "speed", "--", "-15"]).unwrap();
  assert_eq!(
    ctl_speed.command,
    Some(CliCommand::Ctl(CtlSubcommand::Speed { delta: -15 }))
  );

  let ctl_speed_direct = CliArgs::try_parse_from(["kprompter", "ctl", "speed", "-15"]).unwrap();
  assert_eq!(
    ctl_speed_direct.command,
    Some(CliCommand::Ctl(CtlSubcommand::Speed { delta: -15 }))
  );

  let ctl_webcam = CliArgs::try_parse_from(["kprompter", "ctl", "webcam", "pip"]).unwrap();
  assert_eq!(
    ctl_webcam.command,
    Some(CliCommand::Ctl(CtlSubcommand::Webcam {
      mode: WebcamMode::Pip
    }))
  );

  let ctl_detached = CliArgs::try_parse_from(["kprompter", "ctl", "webcam", "detached"]).unwrap();
  assert_eq!(
    ctl_detached.command,
    Some(CliCommand::Ctl(CtlSubcommand::Webcam {
      mode: WebcamMode::Detached
    }))
  );

  let with_detached = CliArgs::try_parse_from(["kprompter", "--webcam", "detached"]).unwrap();
  assert_eq!(with_detached.webcam, Some(WebcamMode::Detached));

  let ctl_load = CliArgs::try_parse_from(["kprompter", "ctl", "load", "/tmp/ep.md"]).unwrap();
  assert_eq!(
    ctl_load.command,
    Some(CliCommand::Ctl(CtlSubcommand::Load {
      path: "/tmp/ep.md".into()
    }))
  );

  let ctl_status = CliArgs::try_parse_from(["kprompter", "ctl", "status"]).unwrap();
  assert_eq!(
    ctl_status.command,
    Some(CliCommand::Ctl(CtlSubcommand::Status))
  );

  assert!(CliArgs::try_parse_from(["kprompter", "--webcam", "invalid"]).is_err());

  let mut cfg = AppConfig::default();
  with_cam.apply_overrides(&mut cfg);
  assert_eq!(cfg.webcam.mode, WebcamMode::Underlay);
}

#[test]
fn script_document_resolves_one_based_heading_token_indices() {
  let doc = parse_markdown(
    "# Intro\n\nFirst body.\n\n## Second Beat\n\nMore text.\n",
    false,
  );
  let headings = doc.headings();
  assert_eq!(headings.len(), 2);
  assert_eq!(headings[0].1, "Intro");
  assert_eq!(headings[1].1, "Second Beat");
  assert_eq!(doc.heading_token_index(0), None);
  assert_eq!(doc.heading_token_index(1), Some(headings[0].0));
  assert_eq!(doc.heading_token_index(2), Some(headings[1].0));
  assert_eq!(doc.heading_token_index(3), None);

  let styled = parse_markdown("# **Opening** *Beat*\n\nBody\n", false);
  let styled_headings = styled.headings();
  assert_eq!(styled_headings.len(), 1);
  assert_eq!(styled_headings[0].1, "Opening Beat");
  assert_eq!(styled.heading_token_index(1), Some(0));

  let empty = parse_markdown("Just body text.\n", false);
  assert!(empty.headings().is_empty());
  assert_eq!(empty.heading_token_index(1), None);
}
