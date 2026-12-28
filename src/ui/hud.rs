use crate::config::{ThemePreset, WebcamMode};
use crate::playback::PlaybackMode;
use crate::ui::{HudSnapshot, UiAction};

/// Maximum logical pixel height of the overlay hover control bar (aligned with `InputRegionState::HUD_HEIGHT`).
pub const HUD_BAR_HEIGHT: f32 = 40.0;

/// Draws the compact top hover control HUD over the overlay and returns any triggered [`UiAction`]s.
pub fn draw_overlay_hud(egui_ctx: &egui::Context, snapshot: &HudSnapshot) -> Vec<UiAction> {
  let mut actions = Vec::new();
  let is_light = snapshot.theme == ThemePreset::Light;
  egui_ctx.set_visuals(if is_light {
    egui::Visuals::light()
  } else {
    egui::Visuals::dark()
  });

  let (bg_fill, border_color) = if is_light {
    (
      egui::Color32::from_rgba_unmultiplied(244, 246, 250, 238),
      egui::Color32::from_rgba_unmultiplied(17, 24, 39, 55),
    )
  } else {
    (
      egui::Color32::from_rgba_unmultiplied(18, 22, 30, 234),
      egui::Color32::from_rgba_unmultiplied(255, 255, 255, 45),
    )
  };

  let frame = egui::Frame::NONE
    .fill(bg_fill)
    .stroke(egui::Stroke::new(1.0, border_color))
    .corner_radius(egui::CornerRadius::same(8))
    .inner_margin(egui::Margin::symmetric(8, 4));

  egui_ctx.root_ui(|ui| {
    egui::Panel::top("kprompter_overlay_hud")
      .exact_size(HUD_BAR_HEIGHT)
      .show_separator_line(false)
      .frame(frame)
      .show(ui, |ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
        ui.spacing_mut().button_padding = egui::vec2(5.0, 3.0);

        egui::ScrollArea::horizontal()
          .id_salt("kprompter_hud_scroll")
          .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
          .max_height(HUD_BAR_HEIGHT - 8.0)
          .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
              let play_label = if snapshot.is_playing || snapshot.is_countdown {
                "Pause"
              } else {
                "Play"
              };
              if ui.button(play_label).clicked() {
                actions.push(UiAction::TogglePlayPause);
              }

              if ui
                .button("<<")
                .on_hover_text("Rewind sentence (Backspace)")
                .clicked()
              {
                actions.push(UiAction::RewindSentence);
              }

              if ui
                .button("Reset")
                .on_hover_text("Restart from top with countdown (R / Home)")
                .clicked()
              {
                actions.push(UiAction::Reset {
                  with_countdown: true,
                });
              }

              ui.separator();

              let is_voice = snapshot.playback_mode == PlaybackMode::VoiceSync;
              let mode_label = if is_voice { "Voice" } else { "Manual" };
              let mode_tooltip = if is_voice {
                "Voice Sync active — click for Manual WPM"
              } else if snapshot.voice_ready {
                "Manual WPM active — click for Voice Sync"
              } else {
                "Manual WPM active — click to set up Voice Sync"
              };
              if ui
                .selectable_label(is_voice, mode_label)
                .on_hover_text(mode_tooltip)
                .clicked()
              {
                actions.push(UiAction::SetPlaybackMode(if is_voice {
                  PlaybackMode::ManualWpm
                } else {
                  PlaybackMode::VoiceSync
                }));
              }

              if is_voice {
                let (dot_color, dot_tip) = if snapshot.mic_muted {
                  (egui::Color32::from_rgb(239, 68, 68), "Microphone muted")
                } else if snapshot.voice_speaking && snapshot.voice_locked {
                  (
                    egui::Color32::from_rgb(52, 211, 153),
                    "Voice Sync locked to script",
                  )
                } else if snapshot.voice_speaking {
                  (
                    egui::Color32::from_rgb(245, 158, 11),
                    "Speaking — holding / searching script",
                  )
                } else {
                  (egui::Color32::from_rgb(148, 163, 184), "Listening (idle)")
                };
                let (dot_rect, dot_resp) =
                  ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                ui.painter()
                  .circle_filled(dot_rect.center(), 4.0, dot_color);
                dot_resp.on_hover_text(dot_tip);
              }

              let mic_label = if snapshot.mic_muted { "Muted" } else { "Mic" };
              let mic_resp = ui
                .add_enabled_ui(is_voice, |ui| {
                  ui.selectable_label(is_voice && snapshot.mic_muted, mic_label)
                })
                .inner;
              if mic_resp.clicked() {
                actions.push(UiAction::ToggleMicMute);
              }

              ui.separator();

              if ui.button("-").clicked() {
                actions.push(UiAction::AdjustWpm(-10));
              }
              ui.label(format!("{} WPM", snapshot.wpm));
              if ui.button("+").clicked() {
                actions.push(UiAction::AdjustWpm(10));
              }

              ui.separator();

              let cam_active = snapshot.webcam_mode != WebcamMode::Off;
              let cam_tooltip = match snapshot.webcam_mode {
                WebcamMode::Off => "Webcam Off — click to enable webcam",
                WebcamMode::Underlay => "Webcam Underlay active — click to turn off",
                WebcamMode::Pip => "Webcam Docked PiP active — click to turn off",
                WebcamMode::Detached => "Detached Camera Window active — click to turn off",
              };
              if ui
                .selectable_label(cam_active, "Cam")
                .on_hover_text(cam_tooltip)
                .clicked()
              {
                actions.push(UiAction::ToggleWebcam);
              }

              let ct_label = if snapshot.click_through {
                "Pass*"
              } else {
                "Pass"
              };
              if ui
                .selectable_label(snapshot.click_through, ct_label)
                .on_hover_text(if snapshot.click_through {
                  "Click-Through ON — click to make overlay interactive (C)"
                } else {
                  "Click-Through OFF — click to let clicks pass through (C)"
                })
                .clicked()
              {
                actions.push(UiAction::ToggleClickThrough);
              }

              if ui
                .selectable_label(snapshot.setup_open, "Settings")
                .clicked()
              {
                actions.push(if snapshot.setup_open {
                  UiAction::CloseSetup
                } else {
                  UiAction::OpenSetup
                });
              }

              if ui.button("Hide").clicked() {
                actions.push(UiAction::ToggleOverlayVisible);
              }
            });
          });
      });
  });

  actions
}
