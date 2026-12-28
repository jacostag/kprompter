use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use kprompter::config::{AppConfig, PipSide, ThemePreset, WebcamMode};
use kprompter::playback::PlaybackMode;
use kprompter::tray::{TrayStateSnapshot, build_tray_menu_labels};
use kprompter::ui::{
  HudSnapshot, SettingsSection, SetupUiState, UiAction, draw_overlay_hud, draw_setup_ui,
};
use kprompter::video::VideoDeviceInfo;
use kprompter::wayland::blur::should_enable_kwin_blur;
use kprompter::wayland::{OutputInfo, WaylandApp};

fn temp_test_path(prefix: &str, ext: &str) -> PathBuf {
  let nanos = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map_or(0, |d| d.as_nanos());
  std::env::temp_dir().join(format!("{prefix}-{}-{nanos}.{ext}", std::process::id()))
}

fn collect_egui_shapes(mut output: egui::FullOutput) -> (Vec<(String, egui::Rect)>, egui::Rect) {
  fn walk(shape: &egui::epaint::Shape, out: &mut Vec<(String, egui::Rect)>) {
    match shape {
      egui::epaint::Shape::Text(t) => {
        out.push((t.galley.text().to_owned(), shape.visual_bounding_rect()));
      }
      egui::epaint::Shape::Vec(v) => {
        for child in v {
          walk(child, out);
        }
      }
      _ => {}
    }
  }

  let mut texts = Vec::new();
  let mut bounds = egui::Rect::NOTHING;
  for clipped in &output.shapes {
    bounds = bounds.union(clipped.shape.visual_bounding_rect());
    walk(&clipped.shape, &mut texts);
  }
  output.textures_delta.clear();
  (texts, bounds)
}

fn click_egui_text(
  ctx: &egui::Context,
  screen_size: egui::Vec2,
  label: &str,
  mut render: impl FnMut(&egui::Context) -> Vec<UiAction>,
) -> (Vec<(String, egui::Rect)>, egui::Rect, Vec<UiAction>) {
  let base_input = egui::RawInput {
    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen_size)),
    ..Default::default()
  };

  let mut first_actions = Vec::new();
  let out = ctx.run_pass(base_input.clone(), |egui_ctx| {
    first_actions = render(egui_ctx);
  });
  let (items, bounds) = collect_egui_shapes(out);
  let target = items
    .iter()
    .find(|(text, _)| text == label)
    .map(|(_, rect)| rect.center())
    .unwrap_or_else(|| panic!("expected UI element '{label}' to be rendered"));

  let press_input = egui::RawInput {
    events: vec![
      egui::Event::PointerMoved(target),
      egui::Event::PointerButton {
        pos: target,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
      },
    ],
    ..base_input.clone()
  };
  ctx
    .run_pass(press_input, |egui_ctx| {
      let _ = render(egui_ctx);
    })
    .drop_without_applying_deltas();

  let release_input = egui::RawInput {
    events: vec![egui::Event::PointerButton {
      pos: target,
      button: egui::PointerButton::Primary,
      pressed: false,
      modifiers: egui::Modifiers::NONE,
    }],
    ..base_input
  };
  let mut release_actions = Vec::new();
  ctx
    .run_pass(release_input, |egui_ctx| {
      release_actions = render(egui_ctx);
    })
    .drop_without_applying_deltas();

  (items, bounds, release_actions)
}

#[test]
fn wayland_app_jump_heading_advances_cursor_bumps_epoch_and_ignores_out_of_range() {
  let mut app = WaylandApp::new_headless(AppConfig::default());
  let md = "# Intro\n\nOpening words for the episode.\n\n## Main Beat\n\nSecond section content here.\n\n### Closing\n\nFinal thoughts.";
  app.load_script_text(md.to_string(), None);

  let h2_tok = app
    .script_document()
    .heading_token_index(2)
    .expect("heading 2 must exist");
  let epoch_before = app.speech_epoch();
  assert!(!app.is_spring_settling());

  app.handle_ui_action(UiAction::JumpHeading(2));
  assert_eq!(app.playback().current_token_idx(), h2_tok);
  assert!(
    app.speech_epoch() > epoch_before,
    "JumpHeading(2) must bump speech_epoch"
  );
  assert!(
    app.is_spring_settling(),
    "JumpHeading(2) must mark spring settling"
  );

  let epoch_after_h2 = app.speech_epoch();
  app.handle_ui_action(UiAction::JumpHeading(0));
  assert_eq!(app.playback().current_token_idx(), h2_tok);
  assert_eq!(app.speech_epoch(), epoch_after_h2);

  app.handle_ui_action(UiAction::JumpHeading(99));
  assert_eq!(app.playback().current_token_idx(), h2_tok);
  assert_eq!(app.speech_epoch(), epoch_after_h2);
}

#[test]
fn wayland_app_load_script_file_loads_disk_markdown_and_reports_missing_file() {
  struct TempFileGuard(PathBuf);
  impl Drop for TempFileGuard {
    fn drop(&mut self) {
      let _ = std::fs::remove_file(&self.0);
    }
  }

  let valid_path = temp_test_path("kprompter-phase3-script", "md");
  let _guard = TempFileGuard(valid_path.clone());
  let script_body = "# Episode 42\n\nWelcome back to the studio.\n";
  std::fs::write(&valid_path, script_body).expect("temp script write must succeed");

  let mut app = WaylandApp::new_headless(AppConfig::default());
  app.handle_ui_action(UiAction::LoadScriptFile(valid_path.clone()));

  assert_eq!(app.raw_script_text(), script_body);
  assert_eq!(app.script_path(), Some(valid_path.as_path()));
  assert_eq!(
    app.app_status_snapshot().script_path,
    Some(valid_path.clone())
  );
  let loaded_status = app
    .status_message()
    .expect("loading valid script should update status message");
  assert!(
    loaded_status.contains("Loaded"),
    "expected 'Loaded' status message, got: {loaded_status}"
  );

  let missing_path = temp_test_path("kprompter-phase3-missing", "md");
  let _ = std::fs::remove_file(&missing_path);
  app.handle_ui_action(UiAction::LoadScriptFile(missing_path.clone()));

  // Existing script remains intact while missing file sets an informative error status.
  assert_eq!(app.raw_script_text(), script_body);
  assert_eq!(app.script_path(), Some(valid_path.as_path()));
  let err_status = app
    .status_message()
    .expect("missing script file must populate status_message");
  assert!(
    err_status.contains("Failed") || err_status.contains("failed"),
    "expected failure status message, got: {err_status}"
  );
}

#[test]
fn wayland_app_webcam_toggle_clears_slot_on_off_and_falls_back_when_unavailable() {
  let mut pip_cfg = AppConfig::default();
  pip_cfg.webcam.mode = WebcamMode::Pip;

  let mut app = WaylandApp::new_headless(pip_cfg);
  assert!(app.webcam_active());
  assert!(app.tray_snapshot().webcam_active);
  assert_eq!(app.app_status_snapshot().webcam_mode, WebcamMode::Pip);

  // Simulate buffered frame data in VideoFrameSlot while active, then toggle Off.
  let rgba = vec![128u8; 16 * 16 * 4];
  assert!(app.video_frame_slot().write_rgba(16, 16, &rgba, 16 * 4));
  assert!(app.video_frame_slot().latest_seq() > 0);
  assert!(app.video_frame_slot().backing_capacity_bytes() > 0);

  app.handle_ui_action(UiAction::ToggleWebcam);
  assert_eq!(app.config().webcam.mode, WebcamMode::Off);
  assert!(!app.webcam_active());
  assert!(!app.tray_snapshot().webcam_active);
  assert_eq!(app.video_frame_slot().latest_seq(), 0);
  assert_eq!(app.video_frame_slot().backing_capacity_bytes(), 0);

  // Simulate another frame and verify explicit SetWebcamMode(Off) also clears everything.
  assert!(app.video_frame_slot().write_rgba(16, 16, &rgba, 16 * 4));
  app.handle_ui_action(UiAction::SetWebcamMode(WebcamMode::Off));
  assert!(!app.webcam_active());
  assert_eq!(app.video_frame_slot().latest_seq(), 0);
  assert_eq!(app.video_frame_slot().backing_capacity_bytes(), 0);

  // Force unavailable PipeWire remote so fallback triggers deterministically even on hosts with a camera.
  app.set_webcam_remote_override(Some("kprompter-nonexistent-pipewire-remote".to_string()));
  app.handle_ui_action(UiAction::SetWebcamMode(WebcamMode::Underlay));
  assert_eq!(app.config().webcam.mode, WebcamMode::Off);
  assert!(!app.webcam_active());
  let banner = app
    .webcam_status()
    .expect("unavailable camera/PipeWire must set actionable webcam_status banner");
  assert!(
    banner.contains("Webcam") || banner.contains("PipeWire") || banner.contains("unavailable"),
    "expected actionable webcam status banner, got: {banner}"
  );

  // Toggling webcam from Off with unavailable PipeWire also falls back cleanly.
  app.handle_ui_action(UiAction::ToggleWebcam);
  assert_eq!(app.config().webcam.mode, WebcamMode::Off);
  assert!(!app.webcam_active());
  assert!(app.webcam_status().is_some());

  // ConfigureGlobalShortcuts while disabled/unavailable surfaces clear status without crashing.
  app.config_mut().shortcuts.enabled = false;
  app.handle_ui_action(UiAction::ConfigureGlobalShortcuts);
  assert!(app.status_message().is_some());

  // Hiding overlay or Quitting tears down buffered webcam frames cleanly while blur policy guards Underlay.
  let mut underlay_cfg = AppConfig {
    frosted_blur: true,
    theme: ThemePreset::DarkTranslucent,
    ..AppConfig::default()
  };
  underlay_cfg.webcam.mode = WebcamMode::Underlay;
  let mut hide_app = WaylandApp::new_headless(underlay_cfg);
  assert!(!should_enable_kwin_blur(
    hide_app.config().frosted_blur,
    hide_app.config().theme,
    hide_app.config().background_opacity,
    hide_app.config().webcam.mode,
  ));
  assert!(
    hide_app
      .video_frame_slot()
      .write_rgba(16, 16, &rgba, 16 * 4)
  );
  hide_app.handle_ui_action(UiAction::OpenSetup); // keep alive on hide
  hide_app.set_overlay_visible(false);
  assert_eq!(hide_app.video_frame_slot().latest_seq(), 0);
  assert_eq!(hide_app.video_frame_slot().backing_capacity_bytes(), 0);
  assert_eq!(hide_app.config().webcam.mode, WebcamMode::Underlay);

  assert!(
    hide_app
      .video_frame_slot()
      .write_rgba(16, 16, &rgba, 16 * 4)
  );
  hide_app.handle_ui_action(UiAction::Quit);
  assert!(hide_app.should_exit());
  assert_eq!(hide_app.video_frame_slot().latest_seq(), 0);
  assert_eq!(hide_app.video_frame_slot().backing_capacity_bytes(), 0);
}

#[test]
fn phase3_setup_hud_and_tray_render_expected_controls_and_constraints() {
  let ctx = egui::Context::default();
  let mut state = SetupUiState::from_app(
    &AppConfig::default(),
    "# Intro\n\nTesting Phase 3 controls.".to_string(),
    None,
  );
  state.active_section = SettingsSection::Appearance;
  state.video_devices = vec![VideoDeviceInfo {
    node_name: "v4l2_input.usb-cam".to_string(),
    description: "Logitech Brio 4K".to_string(),
    is_default: true,
  }];
  state.webcam_status = Some("Camera ready".to_string());
  state.shortcuts_status = Some("Active (XDG GlobalShortcuts portal)".to_string());
  state.dbus_available = true;

  let outputs = vec![OutputInfo {
    name: "eDP-1".to_string(),
    description: "Built-in".to_string(),
    logical_size: (1920, 1080),
  }];
  let window_size = egui::vec2(860.0, 900.0);
  let input = egui::RawInput {
    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, window_size)),
    ..Default::default()
  };

  let mut setup_actions = Vec::new();
  let output = ctx.run_pass(input.clone(), |egui_ctx| {
    setup_actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
  });
  let (items, _) = collect_egui_shapes(output);
  assert!(
    setup_actions.is_empty(),
    "unexpected initial Setup actions: {setup_actions:?}"
  );
  let texts: String = items
    .iter()
    .map(|(t, _)| t.as_str())
    .collect::<Vec<_>>()
    .join(" | ");
  assert!(
    texts.contains("Frosted Blur (KDE Plasma KWin)"),
    "expected Frosted Blur checkbox in: {texts}"
  );

  // Clicking Frosted Blur emits UpdateConfig toggling frosted_blur off from its true default.
  let (_, _, blur_actions) = click_egui_text(
    &ctx,
    window_size,
    "Frosted Blur (KDE Plasma KWin)",
    |egui_ctx| draw_setup_ui(egui_ctx, &mut state, &outputs),
  );
  assert!(matches!(
    blur_actions.as_slice(),
    [UiAction::UpdateConfig(cfg)] if !cfg.frosted_blur
  ));

  // Switch to Webcam section and verify all webcam modes + docked PiP options.
  state.active_section = SettingsSection::Webcam;
  let cam_output = ctx.run_pass(input.clone(), |egui_ctx| {
    setup_actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
  });
  assert!(setup_actions.is_empty());
  let (cam_items, _) = collect_egui_shapes(cam_output);
  let cam_texts: String = cam_items
    .iter()
    .map(|(t, _)| t.as_str())
    .collect::<Vec<_>>()
    .join(" | ");
  assert!(
    cam_texts.contains("Camera Mode & Source (OBS-Safe PipeWire)"),
    "expected Webcam section header in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Off"),
    "expected Off radio in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Underlay"),
    "expected Underlay radio in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Docked PiP"),
    "expected Docked PiP radio in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Detached Window"),
    "expected Detached Window radio in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Camera"),
    "expected Camera selector in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Resolution"),
    "expected Resolution selector in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Mirror Self-View"),
    "expected Mirror toggle in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Underlay Dim"),
    "expected Dim slider in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Underlay Blur"),
    "expected Blur slider in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Left of Script") && cam_texts.contains("Right of Script"),
    "expected Docked PiP side selectors in: {cam_texts}"
  );
  assert!(
    cam_texts.contains("Docked PiP Width"),
    "expected Docked PiP Width slider in: {cam_texts}"
  );

  let (_, _, refresh_actions) = click_egui_text(&ctx, window_size, "Refresh Cameras", |egui_ctx| {
    draw_setup_ui(egui_ctx, &mut state, &outputs)
  });
  assert_eq!(refresh_actions, vec![UiAction::RefreshVideoDevices]);

  let (_, _, pip_actions) = click_egui_text(&ctx, window_size, "Docked PiP", |egui_ctx| {
    draw_setup_ui(egui_ctx, &mut state, &outputs)
  });
  assert!(matches!(
    pip_actions.as_slice(),
    [UiAction::UpdateConfig(cfg)]
      if cfg.webcam.mode == WebcamMode::Pip && cfg.webcam.pip_side == PipSide::Right
  ));

  let (_, _, detached_actions) =
    click_egui_text(&ctx, window_size, "Detached Window", |egui_ctx| {
      draw_setup_ui(egui_ctx, &mut state, &outputs)
    });
  assert!(matches!(
    detached_actions.as_slice(),
    [UiAction::UpdateConfig(cfg)] if cfg.webcam.mode == WebcamMode::Detached
  ));

  // Switch to Shortcuts & IPC section and verify GlobalShortcuts + copyable CLI reference.
  state.active_section = SettingsSection::ShortcutsIpc;
  let ipc_output = ctx.run_pass(input, |egui_ctx| {
    setup_actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
  });
  assert!(setup_actions.is_empty());
  let (ipc_items, _) = collect_egui_shapes(ipc_output);
  let ipc_texts: String = ipc_items
    .iter()
    .map(|(t, _)| t.as_str())
    .collect::<Vec<_>>()
    .join(" | ");
  assert!(
    ipc_texts.contains("Global Shortcuts (XDG Desktop Portal)"),
    "expected Global Shortcuts card in: {ipc_texts}"
  );
  assert!(
    ipc_texts.contains("Configure Shortcuts…"),
    "expected Configure Shortcuts button in: {ipc_texts}"
  );
  assert!(
    ipc_texts.contains("org.kprompter.Control"),
    "expected D-Bus service name in: {ipc_texts}"
  );
  assert!(
    ipc_texts.contains("kprompter ctl webcam detached"),
    "expected detached CLI command in: {ipc_texts}"
  );

  let (_, _, shortcut_actions) =
    click_egui_text(&ctx, window_size, "Configure Shortcuts…", |egui_ctx| {
      draw_setup_ui(egui_ctx, &mut state, &outputs)
    });
  assert_eq!(shortcut_actions, vec![UiAction::ConfigureGlobalShortcuts]);

  // Hover HUD renders "Cam", stays <= 44px tall, and emits ToggleWebcam on click.
  let hud_ctx = egui::Context::default();
  let hud_snap = HudSnapshot {
    is_playing: false,
    is_countdown: false,
    wpm: 140,
    click_through: false,
    setup_open: false,
    theme: kprompter::config::ThemePreset::DarkTranslucent,
    playback_mode: PlaybackMode::ManualWpm,
    mic_muted: false,
    voice_speaking: false,
    voice_locked: true,
    voice_ready: false,
    webcam_mode: WebcamMode::Underlay,
  };
  let (hud_items, hud_bounds, cam_actions) =
    click_egui_text(&hud_ctx, egui::vec2(780.0, 260.0), "Cam", |egui_ctx| {
      draw_overlay_hud(egui_ctx, &hud_snap)
    });
  assert!(
    hud_items.iter().any(|(t, _)| t == "Cam"),
    "HUD must render 'Cam' button"
  );
  assert!(
    hud_bounds.max.y <= 44.0,
    "HUD bar height {} must stay <= 44px",
    hud_bounds.max.y
  );
  assert_eq!(cam_actions, vec![UiAction::ToggleWebcam]);

  // Tray menu labels include webcam toggle label and live checked state.
  let tray_off = build_tray_menu_labels(&TrayStateSnapshot {
    overlay_visible: true,
    is_playing: false,
    click_through: false,
    webcam_active: false,
  });
  assert!(
    tray_off.webcam_label.contains("Webcam"),
    "expected webcam label in tray, got {}",
    tray_off.webcam_label
  );
  assert!(!tray_off.webcam_checked);

  let tray_on = build_tray_menu_labels(&TrayStateSnapshot {
    overlay_visible: true,
    is_playing: true,
    click_through: true,
    webcam_active: true,
  });
  assert!(tray_on.webcam_checked);
}

#[test]
fn ctrl_q_exits_and_heading_jump_shortcuts_navigate_headings() {
  use smithay_client_toolkit::seat::keyboard::Keysym;

  let mut app = WaylandApp::new_headless(AppConfig::default());
  let md = "# First\n\nIntro words.\n\n## Second\n\nMiddle section.\n\n### Third\n\nClosing words.";
  app.load_script_text(md.to_string(), None);

  let h1 = app.script_document().heading_token_index(1).unwrap();
  let h2 = app.script_document().heading_token_index(2).unwrap();
  let h3 = app.script_document().heading_token_index(3).unwrap();

  // Direct jump with number keys `1`..`9` and relative jump with `[` / `]`.
  app.handle_key_shortcut(Keysym::_2);
  assert_eq!(app.playback().current_token_idx(), h2);

  app.handle_key_shortcut(Keysym::bracketright);
  assert_eq!(app.playback().current_token_idx(), h3);

  app.handle_key_shortcut(Keysym::bracketleft);
  assert_eq!(app.playback().current_token_idx(), h2);

  app.handle_key_shortcut(Keysym::_1);
  assert_eq!(app.playback().current_token_idx(), h1);

  // `q` without Ctrl does not exit; `Ctrl+Q` always exits immediately.
  assert!(!app.handle_key_press_with_modifiers(Keysym::q, false));
  assert!(!app.should_exit());
  assert!(app.handle_key_press_with_modifiers(Keysym::q, true));
  assert!(app.should_exit());
}

#[test]
fn markdown_style_colors_precedence_and_portal_error_and_window_icon() {
  use kprompter::ipc::global_shortcuts::format_shortcuts_portal_error_for_desktop;
  use kprompter::render::overlay::{resolve_span_color, theme_palette_for_config};
  use kprompter::script::StyleFlags;
  use kprompter::tray::render_app_icon_argb8888_premul;

  let cfg = AppConfig {
    text_color: Some([0xEE, 0xEE, 0xEE]),
    heading_color: Some([0xFF, 0x11, 0x22]),
    subheading_color: Some([0x22, 0xCC, 0x88]),
    bold_color: Some([0xFF, 0xAA, 0x00]),
    italic_color: Some([0x66, 0xCC, 0xFF]),
    bold_italic_color: Some([0xCC, 0x66, 0xFF]),
    ..Default::default()
  };

  let palette = theme_palette_for_config(&cfg);
  // Precedence: Cue > Heading (H1) / Subheading (H2-H6) > Bold-Italic > Bold / Italic > Body.
  let cue = StyleFlags {
    bold: true,
    italic: true,
    is_cue: true,
    is_heading: false,
  };
  assert_eq!(resolve_span_color(cue, None, &palette), palette.cue_rgba);

  let bold_heading = StyleFlags {
    bold: true,
    italic: true,
    is_cue: false,
    is_heading: true,
  };
  assert_eq!(
    resolve_span_color(bold_heading, Some(1), &palette),
    [0xFF, 0x11, 0x22, 0xFF]
  );
  assert_eq!(
    resolve_span_color(bold_heading, Some(2), &palette),
    [0x22, 0xCC, 0x88, 0xFF]
  );

  let body_bi = StyleFlags {
    bold: true,
    italic: true,
    is_cue: false,
    is_heading: false,
  };
  let body_b = StyleFlags {
    bold: true,
    italic: false,
    is_cue: false,
    is_heading: false,
  };
  let body_i = StyleFlags {
    bold: false,
    italic: true,
    is_cue: false,
    is_heading: false,
  };
  assert_eq!(
    resolve_span_color(body_bi, None, &palette),
    [0xCC, 0x66, 0xFF, 0xFF]
  );
  assert_eq!(
    resolve_span_color(body_b, None, &palette),
    [0xFF, 0xAA, 0x00, 0xFF]
  );
  assert_eq!(
    resolve_span_color(body_i, None, &palette),
    [0x66, 0xCC, 0xFF, 0xFF]
  );
  assert_eq!(
    resolve_span_color(StyleFlags::default(), None, &palette),
    [0xEE, 0xEE, 0xEE, 0xFF]
  );

  // Desktop-aware portal error formatting.
  let raw = r#"ZBus Error: org.freedesktop.DBus.Error.InvalidArgs: No such interface "org.freedesktop.portal.GlobalShortcuts""#;
  let kde_msg = format_shortcuts_portal_error_for_desktop(raw, "KDE");
  assert!(kde_msg.contains("plasma-xdg-desktop-portal-kde"));
  assert!(!kde_msg.contains("ZBus Error"));

  let hypr_msg = format_shortcuts_portal_error_for_desktop(raw, "Hyprland");
  assert!(hypr_msg.contains("xdg-desktop-portal-hyprland"));

  // Premultiplied ARGB8888 window icon buffer has expected byte length and non-zero pixels.
  let icon_buf = render_app_icon_argb8888_premul(64);
  assert_eq!(icon_buf.len(), 64 * 64 * 4);
  assert!(icon_buf.iter().any(|&b| b != 0));
}
