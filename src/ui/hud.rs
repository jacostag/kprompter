use crate::config::ThemePreset;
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
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 0.0);
        ui.spacing_mut().button_padding = egui::vec2(7.0, 3.0);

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

              if ui.button("Reset").clicked() {
                actions.push(UiAction::Reset {
                  with_countdown: true,
                });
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

              let ct_label = if snapshot.click_through {
                "Click-Through (On)"
              } else {
                "Click-Through"
              };
              if ui
                .selectable_label(snapshot.click_through, ct_label)
                .clicked()
              {
                actions.push(UiAction::ToggleClickThrough);
              }

              if ui.selectable_label(snapshot.setup_open, "Setup").clicked() {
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
