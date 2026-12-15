pub mod hud;
pub mod setup;

use crate::config::{AppConfig, ThemePreset};

pub use hud::{HUD_BAR_HEIGHT, draw_overlay_hud};
pub use setup::{
  SetupUiState, copy_clipboard_text, draw_setup_ui, file_uri_to_path, open_markdown_file_dialog,
  read_clipboard_text,
};

/// Semantic UI commands emitted by the overlay HUD, Setup window, and system tray.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
  TogglePlayPause,
  Reset { with_countdown: bool },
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
}

/// Read-only runtime snapshot passed to [`draw_overlay_hud`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HudSnapshot {
  pub is_playing: bool,
  pub is_countdown: bool,
  pub wpm: u16,
  pub click_through: bool,
  pub overlay_visible: bool,
  pub setup_open: bool,
  pub theme: ThemePreset,
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use crate::config::{AppConfig, ShellMode, ThemePreset};
  use crate::playback::PlaybackState;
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
      overlay_visible: true,
      setup_open: false,
      theme: ThemePreset::DarkTranslucent,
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
      texts_a.contains("Reset"),
      "expected Reset button in: {texts_a}"
    );
    assert!(
      texts_a.contains("140 WPM"),
      "expected WPM readout in: {texts_a}"
    );
    assert!(
      texts_a.contains("Click-Through"),
      "expected Click-Through button in: {texts_a}"
    );
    assert!(
      texts_a.contains("Setup"),
      "expected Setup button in: {texts_a}"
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
      overlay_visible: true,
      setup_open: true,
      theme: ThemePreset::ChromaGreen,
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
        egui::vec2(640.0, 900.0),
      )),
      ..Default::default()
    };
    let output = ctx.run_pass(input, |egui_ctx| {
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
      texts.contains("Hello"),
      "expected script edit text in: {texts}"
    );
    assert!(
      texts.contains("Layer Shell"),
      "expected LayerShell radio in: {texts}"
    );
    assert!(
      texts.contains("Floating Window"),
      "expected XdgToplevel radio in: {texts}"
    );
    assert!(
      texts.contains("Monitor"),
      "expected Monitor dropdown in: {texts}"
    );
    assert!(
      texts.contains("Font Size"),
      "expected font size control in: {texts}"
    );
    assert!(
      texts.contains("Background Opacity"),
      "expected opacity control in: {texts}"
    );
    assert!(
      texts.contains("Reading Line"),
      "expected reading-line control in: {texts}"
    );
    assert!(
      texts.contains("Countdown"),
      "expected countdown control in: {texts}"
    );
    assert!(
      texts.contains("Manual Speed"),
      "expected WPM control in: {texts}"
    );

    // Clicking Apply emits ApplyScriptEdit with the current text buffer.
    let apply_center = text_items
      .iter()
      .find(|(t, _)| t == "Apply")
      .map(|(_, rect)| rect.center())
      .expect("Apply button rect must exist");
    ctx
      .run_pass(
        egui::RawInput {
          screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(640.0, 900.0),
          )),
          events: vec![
            egui::Event::PointerMoved(apply_center),
            egui::Event::PointerButton {
              pos: apply_center,
              button: egui::PointerButton::Primary,
              pressed: true,
              modifiers: egui::Modifiers::NONE,
            },
          ],
          ..Default::default()
        },
        |egui_ctx| {
          actions = draw_setup_ui(egui_ctx, &mut state, &outputs);
        },
      )
      .drop_without_applying_deltas();
    ctx
      .run_pass(
        egui::RawInput {
          screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(640.0, 900.0),
          )),
          events: vec![egui::Event::PointerButton {
            pos: apply_center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
          }],
          ..Default::default()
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
  }

  #[test]
  fn ui_actions_drive_wayland_app_state_transitions() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());

    app.handle_ui_action(UiAction::TogglePlayPause);
    assert_eq!(app.playback().state(), PlaybackState::Playing);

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
        overlay_visible: true,
        setup_open,
        theme: ThemePreset::DarkTranslucent,
      };
      let (out, _) = run_hud_frame(ctx, &snapshot, Vec::new());
      let (text_items, _) = collect_shapes_info(out);
      let setup_center = text_items
        .iter()
        .find(|(t, _)| t == "Setup")
        .map(|(_, rect)| rect.center())
        .expect("Setup button rect must exist");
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
}
