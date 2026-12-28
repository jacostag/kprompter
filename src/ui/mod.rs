pub mod hud;
pub mod setup;

use std::path::PathBuf;

use crate::config::{AppConfig, ThemePreset, WebcamMode};
use crate::playback::PlaybackMode;

pub use hud::{HUD_BAR_HEIGHT, draw_overlay_hud};
pub use setup::{
  SettingsSection, SetupUiState, VuMeterBallistics, copy_clipboard_text, draw_setup_ui,
  file_uri_to_path, open_markdown_file_dialog, read_clipboard_text,
};

/// Semantic UI commands emitted by the overlay HUD, Settings window, and system tray.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum UiAction {
  TogglePlayPause,
  SetPlaying(bool),
  Reset { with_countdown: bool },
  StepScrollLines(i32),
  AdjustWpm(i16),
  ToggleClickThrough,
  ToggleOverlayVisible,
  OpenSetup,
  CloseSetup,
  Quit,
  OpenFileDialog,
  PasteFromClipboard,
  ApplyScriptEdit { text: String, save_to_disk: bool },
  UpdateConfig(AppConfig),
  SetPlaybackMode(PlaybackMode),
  ToggleMicMute,
  RefreshAudioDevices,
  DownloadModel(String),
  VerifyModel(String),
  RemoveModel(String),
  ToggleWebcam,
  SetWebcamMode(WebcamMode),
  RefreshVideoDevices,
  JumpHeading(usize),
  JumpNextHeading,
  JumpPrevHeading,
  RewindSentence,
  LoadScriptFile(PathBuf),
  ConfigureGlobalShortcuts,
}

/// Read-only runtime snapshot passed to [`draw_overlay_hud`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HudSnapshot {
  pub is_playing: bool,
  pub is_countdown: bool,
  pub wpm: u16,
  pub click_through: bool,
  pub setup_open: bool,
  pub theme: ThemePreset,
  pub playback_mode: PlaybackMode,
  pub mic_muted: bool,
  pub voice_speaking: bool,
  pub voice_locked: bool,
  pub voice_ready: bool,
  pub webcam_mode: WebcamMode,
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use crate::config::{AppConfig, ShellMode, ThemePreset};
  use crate::playback::{PlaybackMode, PlaybackState};
  use crate::wayland::{OutputInfo, WaylandApp};

  use super::hud::draw_overlay_hud;
  use super::setup::{SetupUiState, draw_setup_ui, file_uri_to_path};
  use super::{HudSnapshot, UiAction};

  fn collect_shapes_info(mut output: egui::FullOutput) -> (Vec<(String, egui::Rect)>, egui::Rect) {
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

  fn run_hud_frame(
    ctx: &egui::Context,
    snapshot: &HudSnapshot,
    extra_events: Vec<egui::Event>,
  ) -> (egui::FullOutput, Vec<UiAction>) {
    let mut actions = Vec::new();
    let input = egui::RawInput {
      screen_rect: Some(egui::Rect::from_min_size(
        egui::Pos2::ZERO,
        egui::vec2(780.0, 260.0),
      )),
      events: extra_events,
      ..Default::default()
    };
    let output = ctx.run_pass(input, |egui_ctx| {
      actions = draw_overlay_hud(egui_ctx, snapshot);
    });
    (output, actions)
  }

  #[test]
  fn draw_overlay_hud_renders_interactive_and_click_through_states_within_44px() {
    let ctx = egui::Context::default();

    let interactive = HudSnapshot {
      is_playing: false,
      is_countdown: false,
      wpm: 140,
      click_through: false,
      setup_open: false,
      theme: ThemePreset::DarkTranslucent,
      playback_mode: PlaybackMode::ManualWpm,
      mic_muted: false,
      voice_speaking: false,
      voice_locked: true,
      voice_ready: false,
      webcam_mode: crate::config::WebcamMode::Off,
    };
    let (out_a, actions_a) = run_hud_frame(&ctx, &interactive, Vec::new());
    assert!(actions_a.is_empty());
    let (text_items_a, bar_rect) = collect_shapes_info(out_a);
    let texts_a: String = text_items_a
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      texts_a.contains("Play"),
      "expected Play button in: {texts_a}"
    );
    assert!(
      texts_a.contains("<<"),
      "expected rewind button in: {texts_a}"
    );
    assert!(
      texts_a.contains("Reset"),
      "expected Reset button in: {texts_a}"
    );
    assert!(
      texts_a.contains("140 WPM"),
      "expected WPM readout in: {texts_a}"
    );
    assert!(
      texts_a.contains("Pass"),
      "expected Pass (Click-Through) button in: {texts_a}"
    );
    assert!(
      texts_a.contains("Settings"),
      "expected Settings button in: {texts_a}"
    );
    assert!(
      texts_a.contains("Hide"),
      "expected Hide button in: {texts_a}"
    );

    assert!(
      bar_rect.max.y <= 44.0,
      "HUD bar height {} must stay <= 44px",
      bar_rect.max.y
    );

    // Clicking the Play button emits UiAction::TogglePlayPause.
    let play_center = text_items_a
      .iter()
      .find(|(t, _)| t == "Play")
      .map(|(_, rect)| rect.center())
      .expect("Play button rect must exist");
    let (press_out, press_actions) = run_hud_frame(
      &ctx,
      &interactive,
      vec![
        egui::Event::PointerMoved(play_center),
        egui::Event::PointerButton {
          pos: play_center,
          button: egui::PointerButton::Primary,
          pressed: true,
          modifiers: egui::Modifiers::NONE,
        },
      ],
    );
    press_out.drop_without_applying_deltas();
    assert!(press_actions.is_empty());
    let (release_out, release_actions) = run_hud_frame(
      &ctx,
      &interactive,
      vec![egui::Event::PointerButton {
        pos: play_center,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
      }],
    );
    release_out.drop_without_applying_deltas();
    assert_eq!(release_actions, vec![UiAction::TogglePlayPause]);

    let click_through = HudSnapshot {
      is_playing: true,
      is_countdown: false,
      wpm: 175,
      click_through: true,
      setup_open: true,
      theme: ThemePreset::ChromaGreen,
      playback_mode: PlaybackMode::ManualWpm,
      mic_muted: false,
      voice_speaking: false,
      voice_locked: true,
      voice_ready: false,
      webcam_mode: crate::config::WebcamMode::Off,
    };
    let (out_b, actions_b) = run_hud_frame(&ctx, &click_through, Vec::new());
    assert!(actions_b.is_empty());
    let (text_items_b, _) = collect_shapes_info(out_b);
    let texts_b: String = text_items_b
      .into_iter()
      .map(|(t, _)| t)
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      texts_b.contains("Pause"),
      "expected Pause button in: {texts_b}"
    );
    assert!(
      texts_b.contains("175 WPM"),
      "expected 175 WPM readout in: {texts_b}"
    );
  }

  #[test]
  fn draw_setup_ui_renders_all_controls_without_panic() {
    let ctx = egui::Context::default();
    let mut state = SetupUiState::from_app(
      &AppConfig::default(),
      "# Intro\n\nHello **world**.\n".to_string(),
      Some(PathBuf::from("/tmp/script.md")),
    );
    let outputs = vec![
      OutputInfo {
        name: "eDP-1".to_string(),
        description: "Built-in Display".to_string(),
        logical_size: (1920, 1080),
      },
      OutputInfo {
        name: "DP-2".to_string(),
        description: "Studio Monitor".to_string(),
        logical_size: (2560, 1440),
      },
    ];

    let mut actions = Vec::new();
    let input = egui::RawInput {
      screen_rect: Some(egui::Rect::from_min_size(
        egui::Pos2::ZERO,
        egui::vec2(860.0, 720.0),
      )),
      ..Default::default()
    };
    assert_eq!(state.active_section, super::SettingsSection::Script);
    let output = ctx.run_pass(input.clone(), |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
    });
    assert!(actions.is_empty());

    let (text_items, _) = collect_shapes_info(output);
    let texts: String = text_items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      texts.contains("Kprompter Settings"),
      "expected Settings heading in: {texts}"
    );
    for nav_label in [
      "Script",
      "Playback",
      "Appearance & Window",
      "Microphone",
      "Voice Sync & Models",
      "Webcam",
      "Shortcuts & IPC",
    ] {
      assert!(
        texts.contains(nav_label),
        "expected Kirigami sidebar section '{nav_label}' in: {texts}"
      );
    }
    assert!(
      texts.contains("Hello"),
      "expected script edit text on main Script section in: {texts}"
    );

    // Clicking Apply on the Script tab emits ApplyScriptEdit with the current text buffer.
    let apply_center = text_items
      .iter()
      .find(|(t, _)| t == "Apply")
      .map(|(_, rect)| rect.center())
      .expect("Apply button rect must exist");
    ctx
      .run_pass(
        egui::RawInput {
          events: vec![
            egui::Event::PointerMoved(apply_center),
            egui::Event::PointerButton {
              pos: apply_center,
              button: egui::PointerButton::Primary,
              pressed: true,
              modifiers: egui::Modifiers::NONE,
            },
          ],
          ..input.clone()
        },
        |egui_ctx| {
          actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
        },
      )
      .drop_without_applying_deltas();
    ctx
      .run_pass(
        egui::RawInput {
          events: vec![egui::Event::PointerButton {
            pos: apply_center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
          }],
          ..input.clone()
        },
        |egui_ctx| {
          actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
        },
      )
      .drop_without_applying_deltas();
    assert_eq!(
      actions,
      vec![UiAction::ApplyScriptEdit {
        text: "# Intro\n\nHello **world**.\n".to_string(),
        save_to_disk: false,
      }]
    );

    // Switching to Appearance & Window renders window, monitor, and typography controls.
    state.active_section = super::SettingsSection::Appearance;
    let cfg_output = ctx.run_pass(input.clone(), |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
    });
    assert!(actions.is_empty());
    let (cfg_items, _) = collect_shapes_info(cfg_output);
    let cfg_texts: String = cfg_items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      cfg_texts.contains("Layer Shell"),
      "expected LayerShell radio in: {cfg_texts}"
    );
    assert!(
      cfg_texts.contains("Floating Window"),
      "expected XdgToplevel radio in: {cfg_texts}"
    );
    assert!(
      cfg_texts.contains("Monitor"),
      "expected Monitor dropdown in: {cfg_texts}"
    );
    assert!(
      cfg_texts.contains("Font Size"),
      "expected font size control in: {cfg_texts}"
    );
    assert!(
      cfg_texts.contains("Background Opacity"),
      "expected opacity control in: {cfg_texts}"
    );
    assert!(
      cfg_texts.contains("Reading Line"),
      "expected reading-line control in: {cfg_texts}"
    );
    assert!(
      cfg_texts.contains("Frosted Blur"),
      "expected KWin frosted blur option in: {cfg_texts}"
    );

    // Switching to Playback renders WPM, countdown-after-pause, and keyboard shortcuts.
    state.active_section = super::SettingsSection::Playback;
    let pb_output = ctx.run_pass(input.clone(), |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
    });
    assert!(actions.is_empty());
    let (pb_items, _) = collect_shapes_info(pb_output);
    let pb_texts: String = pb_items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      pb_texts.contains("Countdown after manual pause"),
      "expected countdown-after-pause option in: {pb_texts}"
    );
    assert!(
      pb_texts.contains("Manual Speed (WPM)"),
      "expected Manual Speed slider in: {pb_texts}"
    );

    // Switching to Webcam renders Docked PiP, Detached Window, and Left/Right dock options.
    state.active_section = super::SettingsSection::Webcam;
    let cam_output = ctx.run_pass(input.clone(), |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
    });
    assert!(actions.is_empty());
    let (cam_items, _) = collect_shapes_info(cam_output);
    let cam_texts: String = cam_items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      cam_texts.contains("Docked PiP") && cam_texts.contains("Detached Window"),
      "expected Docked PiP & Detached Window modes in: {cam_texts}"
    );
    assert!(
      cam_texts.contains("Left of Script") && cam_texts.contains("Right of Script"),
      "expected Docked PiP side choices in: {cam_texts}"
    );

    // Switching to Shortcuts & IPC renders GlobalShortcuts and copyable kprompter ctl reference.
    state.active_section = super::SettingsSection::ShortcutsIpc;
    let ipc_output = ctx.run_pass(input, |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
    });
    assert!(actions.is_empty());
    let (ipc_items, _) = collect_shapes_info(ipc_output);
    let ipc_texts: String = ipc_items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      ipc_texts.contains("Configure Shortcuts")
        && ipc_texts.contains("org.kprompter.Control")
        && ipc_texts.contains("kprompter ctl webcam detached"),
      "expected Shortcuts & IPC reference in: {ipc_texts}"
    );
  }

  #[test]
  fn ui_actions_drive_wayland_app_state_transitions() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());

    app.handle_ui_action(UiAction::TogglePlayPause);
    assert!(matches!(
      app.playback().state(),
      PlaybackState::Countdown { .. }
    ));

    app.handle_ui_action(UiAction::TogglePlayPause);
    assert_eq!(app.playback().state(), PlaybackState::Paused);

    app.handle_ui_action(UiAction::AdjustWpm(20));
    assert_eq!(app.playback().manual_wpm(), 160);
    assert_eq!(app.config().playback.manual_wpm, 160);

    app.handle_ui_action(UiAction::Reset {
      with_countdown: true,
    });
    assert!(matches!(
      app.playback().state(),
      PlaybackState::Countdown { .. }
    ));

    app.handle_ui_action(UiAction::ToggleClickThrough);
    assert!(app.input_region_state().is_click_through());

    app.handle_ui_action(UiAction::OpenSetup);
    assert!(app.is_setup_open());

    app.handle_ui_action(UiAction::ApplyScriptEdit {
      text: "# Updated\n\nNew lines here.".to_string(),
      save_to_disk: false,
    });
    assert_eq!(app.raw_script_text(), "# Updated\n\nNew lines here.");

    let mut updated_cfg = app.config().clone();
    updated_cfg.shell_mode = ShellMode::XdgToplevel;
    updated_cfg.background_opacity = 0.65;
    updated_cfg.font.base_size_px = 42.0;
    app.handle_ui_action(UiAction::UpdateConfig(updated_cfg));
    assert_eq!(app.config().shell_mode, ShellMode::XdgToplevel);
    assert!((app.config().background_opacity - 0.65).abs() < 1e-5);
    assert!((app.config().font.base_size_px - 42.0).abs() < 1e-5);

    app.handle_ui_action(UiAction::ToggleOverlayVisible);
    assert!(!app.is_overlay_visible());

    app.handle_ui_action(UiAction::CloseSetup);
    assert!(!app.is_setup_open());

    app.handle_ui_action(UiAction::Quit);
    assert!(app.should_exit());
  }

  #[test]
  fn file_uri_to_path_decodes_portal_uris() {
    assert_eq!(
      file_uri_to_path("file:///home/user/My%20Script.md"),
      Some(PathBuf::from("/home/user/My Script.md"))
    );
    assert_eq!(
      file_uri_to_path("file://localhost/tmp/notes.md"),
      Some(PathBuf::from("/tmp/notes.md"))
    );
    assert_eq!(file_uri_to_path("https://example.com/a.md"), None);
  }

  #[test]
  fn overlay_hud_setup_button_toggles_open_and_close() {
    fn click_setup(ctx: &egui::Context, setup_open: bool) -> Vec<UiAction> {
      let snapshot = HudSnapshot {
        is_playing: false,
        is_countdown: false,
        wpm: 140,
        click_through: false,
        setup_open,
        theme: ThemePreset::DarkTranslucent,
        playback_mode: PlaybackMode::ManualWpm,
        mic_muted: false,
        voice_speaking: false,
        voice_locked: true,
        voice_ready: false,
        webcam_mode: crate::config::WebcamMode::Off,
      };
      let (out, _) = run_hud_frame(ctx, &snapshot, Vec::new());
      let (text_items, _) = collect_shapes_info(out);
      let setup_center = text_items
        .iter()
        .find(|(t, _)| t == "Settings")
        .map(|(_, rect)| rect.center())
        .expect("Settings button rect must exist");
      let (press_out, _) = run_hud_frame(
        ctx,
        &snapshot,
        vec![
          egui::Event::PointerMoved(setup_center),
          egui::Event::PointerButton {
            pos: setup_center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
          },
        ],
      );
      press_out.drop_without_applying_deltas();
      let (release_out, actions) = run_hud_frame(
        ctx,
        &snapshot,
        vec![egui::Event::PointerButton {
          pos: setup_center,
          button: egui::PointerButton::Primary,
          pressed: false,
          modifiers: egui::Modifiers::NONE,
        }],
      );
      release_out.drop_without_applying_deltas();
      actions
    }

    let ctx = egui::Context::default();
    assert_eq!(click_setup(&ctx, false), vec![UiAction::OpenSetup]);
    assert_eq!(click_setup(&ctx, true), vec![UiAction::CloseSetup]);
  }

  #[test]
  fn draw_overlay_hud_renders_voice_toggle_mic_mute_and_speaking_indicator_within_44px() {
    use crate::playback::PlaybackMode;

    let ctx = egui::Context::default();
    let manual_snap = HudSnapshot {
      is_playing: false,
      is_countdown: false,
      wpm: 140,
      click_through: false,
      setup_open: false,
      theme: ThemePreset::DarkTranslucent,
      playback_mode: PlaybackMode::ManualWpm,
      mic_muted: false,
      voice_speaking: false,
      voice_locked: true,
      voice_ready: false,
      webcam_mode: crate::config::WebcamMode::Off,
    };
    let (out_m, _) = run_hud_frame(&ctx, &manual_snap, Vec::new());
    let (items_m, rect_m) = collect_shapes_info(out_m);
    assert!(
      rect_m.max.y <= 44.0,
      "HUD bar height {} must stay <= 44px",
      rect_m.max.y
    );
    let mode_center = items_m
      .iter()
      .find(|(t, _)| t == "Manual")
      .map(|(_, r)| r.center())
      .expect("Manual mode toggle button must exist");
    let (p_out, _) = run_hud_frame(
      &ctx,
      &manual_snap,
      vec![
        egui::Event::PointerMoved(mode_center),
        egui::Event::PointerButton {
          pos: mode_center,
          button: egui::PointerButton::Primary,
          pressed: true,
          modifiers: egui::Modifiers::NONE,
        },
      ],
    );
    p_out.drop_without_applying_deltas();
    let (r_out, mode_actions) = run_hud_frame(
      &ctx,
      &manual_snap,
      vec![egui::Event::PointerButton {
        pos: mode_center,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
      }],
    );
    r_out.drop_without_applying_deltas();
    assert_eq!(
      mode_actions,
      vec![UiAction::SetPlaybackMode(PlaybackMode::VoiceSync)]
    );

    let voice_snap = HudSnapshot {
      is_playing: true,
      is_countdown: false,
      wpm: 162,
      click_through: false,
      setup_open: false,
      theme: ThemePreset::DarkTranslucent,
      playback_mode: PlaybackMode::VoiceSync,
      mic_muted: false,
      voice_speaking: true,
      voice_locked: true,
      voice_ready: true,
      webcam_mode: crate::config::WebcamMode::Off,
    };
    let (out_v, _) = run_hud_frame(&ctx, &voice_snap, Vec::new());
    let (items_v, rect_v) = collect_shapes_info(out_v);
    assert!(
      rect_v.max.y <= 44.0,
      "HUD bar height {} in VoiceSync must stay <= 44px",
      rect_v.max.y
    );
    let texts_v: String = items_v
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      texts_v.contains("Voice"),
      "expected Voice toggle: {texts_v}"
    );
    assert!(texts_v.contains("Mic"), "expected Mic button: {texts_v}");

    let mic_center = items_v
      .iter()
      .find(|(t, _)| t == "Mic")
      .map(|(_, r)| r.center())
      .expect("Mic button rect must exist");
    let (pm_out, _) = run_hud_frame(
      &ctx,
      &voice_snap,
      vec![
        egui::Event::PointerMoved(mic_center),
        egui::Event::PointerButton {
          pos: mic_center,
          button: egui::PointerButton::Primary,
          pressed: true,
          modifiers: egui::Modifiers::NONE,
        },
      ],
    );
    pm_out.drop_without_applying_deltas();
    let (rm_out, mic_actions) = run_hud_frame(
      &ctx,
      &voice_snap,
      vec![egui::Event::PointerButton {
        pos: mic_center,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
      }],
    );
    rm_out.drop_without_applying_deltas();
    assert_eq!(mic_actions, vec![UiAction::ToggleMicMute]);

    // Muted state displays "Muted" and clicking "Voice" returns to ManualWpm.
    let muted_snap = HudSnapshot {
      mic_muted: true,
      voice_speaking: false,
      ..voice_snap
    };
    let (out_muted, _) = run_hud_frame(&ctx, &muted_snap, Vec::new());
    let (items_muted, rect_muted) = collect_shapes_info(out_muted);
    assert!(rect_muted.max.y <= 44.0);
    let voice_center = items_muted
      .iter()
      .find(|(t, _)| t == "Voice")
      .map(|(_, r)| r.center())
      .expect("Voice button rect must exist");
    assert!(
      items_muted.iter().any(|(t, _)| t == "Muted"),
      "expected Muted label when mic_muted=true"
    );
    let (pv_out, _) = run_hud_frame(
      &ctx,
      &muted_snap,
      vec![
        egui::Event::PointerMoved(voice_center),
        egui::Event::PointerButton {
          pos: voice_center,
          button: egui::PointerButton::Primary,
          pressed: true,
          modifiers: egui::Modifiers::NONE,
        },
      ],
    );
    pv_out.drop_without_applying_deltas();
    let (rv_out, voice_actions) = run_hud_frame(
      &ctx,
      &muted_snap,
      vec![egui::Event::PointerButton {
        pos: voice_center,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
      }],
    );
    rv_out.drop_without_applying_deltas();
    assert_eq!(
      voice_actions,
      vec![UiAction::SetPlaybackMode(PlaybackMode::ManualWpm)]
    );
  }

  #[test]
  fn draw_setup_ui_renders_audio_vu_and_model_manager_controls() {
    use std::collections::HashSet;

    use crate::audio::{AudioDeviceInfo, VuLevels};
    use crate::config::SpeechLanguage;
    use crate::playback::PlaybackMode;
    use crate::speech::{DownloadProgress, DownloadStage};

    let ctx = egui::Context::default();
    let mut state = SetupUiState::from_app(
      &AppConfig::default(),
      "# Episode\n\nTesting voice sync setup.".to_string(),
      None,
    );
    state.active_section = super::SettingsSection::Microphone;
    state.playback_mode = PlaybackMode::ManualWpm;
    state.audio_sources = vec![
      AudioDeviceInfo {
        node_name: "alsa_input.usb-mic".to_string(),
        description: "USB Studio Microphone".to_string(),
        is_default: true,
      },
      AudioDeviceInfo {
        node_name: "alsa_input.built-in".to_string(),
        description: "Built-in Audio".to_string(),
        is_default: false,
      },
    ];
    state.vu_levels = VuLevels {
      rms: 0.14,
      peak: 0.42,
    };
    state.installed_models = HashSet::from(["silero-vad".to_string()]);
    state.active_download = Some(DownloadProgress {
      model_id: "zipformer-en-int8".to_string(),
      downloaded_bytes: 35 * 1024 * 1024,
      total_bytes: Some(70 * 1024 * 1024),
      stage: DownloadStage::Downloading,
    });
    state.voice_status = Some("Voice Sync requires downloading 'zipformer-en-int8'.".to_string());

    let mut actions = Vec::new();
    let input = egui::RawInput {
      screen_rect: Some(egui::Rect::from_min_size(
        egui::Pos2::ZERO,
        egui::vec2(860.0, 900.0),
      )),
      ..Default::default()
    };
    let output = ctx.run_pass(input.clone(), |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &[]);
    });
    assert!(actions.is_empty());

    let (text_items, _) = collect_shapes_info(output);
    let texts: String = text_items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      texts.contains("PipeWire Input Device"),
      "expected Microphone PipeWire card in: {texts}"
    );
    assert!(
      texts.contains("Microphone"),
      "expected Microphone selector in: {texts}"
    );
    assert!(
      texts.contains("Refresh"),
      "expected Refresh button in: {texts}"
    );
    assert!(
      texts.contains("-24 dB") && texts.contains("0 dB"),
      "expected VU meter dB scale in: {texts}"
    );

    // Clicking Refresh emits UiAction::RefreshAudioDevices.
    let refresh_center = text_items
      .iter()
      .find(|(t, _)| t == "Refresh")
      .map(|(_, rect)| rect.center())
      .expect("Refresh button rect must exist");
    ctx
      .run_pass(
        egui::RawInput {
          events: vec![
            egui::Event::PointerMoved(refresh_center),
            egui::Event::PointerButton {
              pos: refresh_center,
              button: egui::PointerButton::Primary,
              pressed: true,
              modifiers: egui::Modifiers::NONE,
            },
          ],
          ..input.clone()
        },
        |egui_ctx| {
          actions = draw_setup_ui(egui_ctx, &mut state, &[]);
        },
      )
      .drop_without_applying_deltas();
    ctx
      .run_pass(
        egui::RawInput {
          events: vec![egui::Event::PointerButton {
            pos: refresh_center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
          }],
          ..input.clone()
        },
        |egui_ctx| {
          actions = draw_setup_ui(egui_ctx, &mut state, &[]);
        },
      )
      .drop_without_applying_deltas();
    assert_eq!(actions, vec![UiAction::RefreshAudioDevices]);

    // Switch to Voice Sync & Models section to verify Silero VAD, ASR models, and download bar.
    state.active_section = super::SettingsSection::VoiceModels;
    let voice_out = ctx.run_pass(input.clone(), |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &[]);
    });
    assert!(actions.is_empty());
    let (voice_items, _) = collect_shapes_info(voice_out);
    let voice_texts: String = voice_items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      voice_texts.contains("Voice Sync Engine"),
      "expected Voice Sync Engine card in: {voice_texts}"
    );
    assert!(
      voice_texts.contains("ASR Language"),
      "expected ASR Language selector in: {voice_texts}"
    );
    assert!(
      voice_texts.contains("Silero VAD"),
      "expected silero-vad in model list: {voice_texts}"
    );
    assert!(
      voice_texts.contains("[Active — Always On]"),
      "expected Silero VAD always-on active badge: {voice_texts}"
    );
    assert!(
      voice_texts.contains("Streaming Zipformer English"),
      "expected English Zipformer in model list: {voice_texts}"
    );
    assert!(
      voice_texts.contains("35.0 / 70.0 MB"),
      "expected download MB readout in: {voice_texts}"
    );

    // When no download is active, clicking the banner "Download Model" emits DownloadModel for missing active model.
    state.active_download = None;
    let out_idle = ctx.run_pass(input.clone(), |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &[]);
    });
    let (idle_items, _) = collect_shapes_info(out_idle);
    let dl_center = idle_items
      .iter()
      .find(|(t, _)| t == "Download Model")
      .map(|(_, r)| r.center())
      .expect("Download Model banner button must exist when active model is missing");
    ctx
      .run_pass(
        egui::RawInput {
          events: vec![
            egui::Event::PointerMoved(dl_center),
            egui::Event::PointerButton {
              pos: dl_center,
              button: egui::PointerButton::Primary,
              pressed: true,
              modifiers: egui::Modifiers::NONE,
            },
          ],
          ..input.clone()
        },
        |egui_ctx| {
          actions = draw_setup_ui(egui_ctx, &mut state, &[]);
        },
      )
      .drop_without_applying_deltas();
    ctx
      .run_pass(
        egui::RawInput {
          events: vec![egui::Event::PointerButton {
            pos: dl_center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
          }],
          ..input
        },
        |egui_ctx| {
          actions = draw_setup_ui(egui_ctx, &mut state, &[]);
        },
      )
      .drop_without_applying_deltas();
    assert_eq!(
      actions,
      vec![UiAction::DownloadModel("zipformer-en-int8".to_string())]
    );

    // Audio, Speech, Webcam (including pip_side), & Shortcuts config diffs trigger UpdateConfig.
    let base = AppConfig::default();
    let mut audio_changed = base.clone();
    audio_changed.audio.muted = true;
    assert!(super::setup::config_meaningfully_changed(
      &base,
      &audio_changed
    ));

    let mut speech_changed = base.clone();
    speech_changed.speech.language = SpeechLanguage::Spanish;
    speech_changed.speech.asr_threads = 4;
    assert!(super::setup::config_meaningfully_changed(
      &base,
      &speech_changed
    ));

    let mut webcam_changed = base.clone();
    webcam_changed.webcam.mode = crate::config::WebcamMode::Detached;
    assert!(super::setup::config_meaningfully_changed(
      &base,
      &webcam_changed
    ));

    let mut pip_side_changed = base.clone();
    pip_side_changed.webcam.pip_side = crate::config::PipSide::Left;
    assert!(super::setup::config_meaningfully_changed(
      &base,
      &pip_side_changed
    ));

    let mut shortcuts_changed = base.clone();
    shortcuts_changed.shortcuts.enabled = false;
    assert!(super::setup::config_meaningfully_changed(
      &base,
      &shortcuts_changed
    ));
  }

  #[test]
  fn vu_meter_ballistics_attacks_smoothly_holds_peak_and_decays_gently() {
    use crate::audio::VuLevels;

    let mut vu = super::VuMeterBallistics::default();
    assert!(!vu.is_active());

    // Fast attack rises smoothly over several 33 ms frames instead of snapping chaotically.
    let burst = VuLevels {
      rms: 0.25,
      peak: 0.65,
    };
    let (rms1, peak1) = vu.step(burst, false, 0.033);
    let (rms2, peak2) = vu.step(burst, false, 0.033);
    assert!(
      rms1 > 0.2 && rms2 > rms1,
      "expected smooth rise: {rms1} -> {rms2}"
    );
    assert!(peak1 > 0.8 && (peak2 - peak1).abs() < 1e-4);
    assert!(vu.is_active());

    // Sudden silence decays gradually (~220 ms tau) while peak holds for 500 ms.
    let silence = VuLevels::default();
    let (after_one_silent, peak_held) = vu.step(silence, false, 0.033);
    assert!(
      after_one_silent > rms2 * 0.7 && after_one_silent < rms2,
      "expected gentle release instead of instant drop: {rms2} -> {after_one_silent}"
    );
    assert!(
      (peak_held - peak1).abs() < 1e-4,
      "expected peak hold during first 500 ms: {peak_held} vs {peak1}"
    );

    // After peak hold expires (> 0.5 s), peak marker glides downward smoothly.
    for _ in 0..16 {
      vu.step(silence, false, 0.033);
    }
    let (rms_low, peak_decaying) = vu.step(silence, false, 0.1);
    assert!(rms_low < after_one_silent * 0.2);
    assert!(
      peak_decaying < peak1 && peak_decaying > 0.0,
      "expected peak gravity decay: {peak_decaying} < {peak1}"
    );

    // Muting drives the meter smoothly all the way to inactive zero.
    for _ in 0..60 {
      vu.step(burst, true, 0.05);
    }
    assert_eq!(vu.display_levels(), (0.0, 0.0));
    assert!(!vu.is_active());
  }

  #[test]
  fn set_playing_action_is_idempotent_across_paused_countdown_and_playing() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    assert_eq!(app.playback().state(), PlaybackState::Paused);

    // Pause while already paused stays paused.
    app.handle_ui_action(UiAction::SetPlaying(false));
    assert_eq!(app.playback().state(), PlaybackState::Paused);

    // Play from paused enters countdown (or playing when countdown is disabled).
    app.handle_ui_action(UiAction::SetPlaying(true));
    assert!(matches!(
      app.playback().state(),
      PlaybackState::Countdown { .. }
    ));

    // Play again while already active must NOT toggle back to paused.
    app.handle_ui_action(UiAction::SetPlaying(true));
    assert!(matches!(
      app.playback().state(),
      PlaybackState::Countdown { .. }
    ));

    // Pause transitions cleanly to paused.
    app.handle_ui_action(UiAction::SetPlaying(false));
    assert_eq!(app.playback().state(), PlaybackState::Paused);
  }

  #[test]
  fn settings_text_color_wpm_10_compact_resize_and_status_auto_dismiss() {
    use std::time::{Duration, Instant};

    use crate::render::overlay::theme_palette_with_text_color;

    // 1. Custom text_color overrides theme palette and roundtrips in TOML + config diff.
    let base = AppConfig::default();
    let mut custom = base.clone();
    custom.text_color = Some([0xFF, 0xD1, 0x66]);
    assert!(super::setup::config_meaningfully_changed(&base, &custom));
    let encoded = toml::to_string_pretty(&custom).unwrap();
    let decoded = AppConfig::load_from_str(&encoded);
    assert_eq!(decoded.config.text_color, Some([0xFF, 0xD1, 0x66]));

    let palette =
      theme_palette_with_text_color(ThemePreset::DarkTranslucent, 0.78, custom.text_color);
    assert_eq!(palette.text_rgba, [0xFF, 0xD1, 0x66, 0xFF]);

    // 2. Settings renders Text Color controls, WPM (±10), compact Kirigami nav (< 660px), and auto-dismisses expired status banners.
    let ctx = egui::Context::default();
    let mut state = SetupUiState::from_app(&custom, "# Script".to_string(), None);
    state.active_section = super::SettingsSection::Appearance;
    state.status_message = Some("Voice Sync active".to_string());
    state.status_message_expires_at = Some(Instant::now() - Duration::from_millis(10));

    let compact_input = egui::RawInput {
      screen_rect: Some(egui::Rect::from_min_size(
        egui::Pos2::ZERO,
        egui::vec2(520.0, 560.0),
      )),
      ..Default::default()
    };
    let mut actions = Vec::new();
    let out = ctx.run_pass(compact_input.clone(), |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &[]);
    });
    assert!(actions.is_empty());
    assert_eq!(state.status_message, None);
    let (items, _) = collect_shapes_info(out);
    let texts: String = items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      texts.contains("Text Color:") && texts.contains("Theme Default"),
      "expected text color picker & reset in Appearance: {texts}"
    );
    assert!(
      !texts.contains("Voice Sync active"),
      "expired status banner must not render: {texts}"
    );

    state.active_section = super::SettingsSection::Playback;
    let pb_out = ctx.run_pass(compact_input, |egui_ctx| {
      actions = draw_setup_ui(egui_ctx, &mut state, &[]);
    });
    let (pb_items, _) = collect_shapes_info(pb_out);
    let pb_texts: String = pb_items
      .iter()
      .map(|(t, _)| t.as_str())
      .collect::<Vec<_>>()
      .join(" | ");
    assert!(
      pb_texts.contains("Adjust Manual WPM (±10)"),
      "expected WPM (±10) shortcut label in Playback: {pb_texts}"
    );
  }
}
