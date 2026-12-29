use std::collections::HashSet;
use std::io::Read as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use wl_clipboard_rs::copy::{
  MimeType as CopyMimeType, Options as CopyOptions, Source as CopySource,
};
use wl_clipboard_rs::paste::{ClipboardType, MimeType as PasteMimeType, Seat, get_contents};

use crate::audio::{AudioDeviceInfo, VuLevels};
use crate::config::{
  AppConfig, CustomModelConfig, PipSide, ShellMode, SpeechLanguage, ThemePreset, WebcamMode,
};
use crate::playback::{MAX_WPM, MIN_WPM, PlaybackMode};
use crate::render::overlay::theme_palette;
use crate::speech::{
  AsrArchitecture, DownloadProgress, DownloadStage, ModelKind, ModelManager, validate_download_url,
};
use crate::ui::UiAction;
use crate::video::VideoDeviceInfo;
use crate::wayland::OutputInfo;

const STATUS_BANNER_TIMEOUT: Duration = Duration::from_secs(5);
const KIRIGAMI_COMPACT_BREAKPOINT_PX: f32 = 660.0;
const KIRIGAMI_FORM_MAX_WIDTH_PX: f32 = 680.0;
const SIDEBAR_WIDTH_PX: f32 = 208.0;

// KDE Plasma 6 Breeze Dark palette tokens.
const BREEZE_SIDEBAR_BG: egui::Color32 = egui::Color32::from_rgb(27, 30, 32); // #1b1e20
const BREEZE_WINDOW_BG: egui::Color32 = egui::Color32::from_rgb(35, 38, 41); // #232629
const BREEZE_CARD_BG: egui::Color32 = egui::Color32::from_rgb(42, 46, 50); // #2a2e32
const BREEZE_WIDGET_BG: egui::Color32 = egui::Color32::from_rgb(49, 54, 59); // #31363b
const BREEZE_WIDGET_HOVER: egui::Color32 = egui::Color32::from_rgb(59, 64, 69); // #3b4045
const BREEZE_BORDER: egui::Color32 = egui::Color32::from_rgb(61, 67, 73); // #3d4349
const BREEZE_ACCENT: egui::Color32 = egui::Color32::from_rgb(61, 174, 233); // #3daee9
const BREEZE_ACCENT_DARK: egui::Color32 = egui::Color32::from_rgb(41, 128, 185); // #2980b9
const BREEZE_ACCENT_TINT: egui::Color32 = egui::Color32::from_rgba_premultiplied(12, 35, 47, 255);
const BREEZE_TEXT: egui::Color32 = egui::Color32::from_rgb(239, 240, 241); // #eff0f1
const BREEZE_SUBTEXT: egui::Color32 = egui::Color32::from_rgb(161, 169, 177); // #a1a9b1
const BREEZE_POSITIVE: egui::Color32 = egui::Color32::from_rgb(46, 204, 113); // #2ecc71
const BREEZE_NEUTRAL: egui::Color32 = egui::Color32::from_rgb(253, 188, 75); // #fdbc4b
const BREEZE_NEGATIVE: egui::Color32 = egui::Color32::from_rgb(218, 68, 83); // #da4453

/// Active navigation section inside the KDE Plasma 6 / Kirigami-style `Kprompter Settings` window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
  #[default]
  Script,
  Playback,
  Appearance,
  Microphone,
  VoiceModels,
  Webcam,
  ShortcutsIpc,
}

impl SettingsSection {
  /// All sidebar navigation sections in display order.
  pub const ALL: [Self; 7] = [
    Self::Script,
    Self::Playback,
    Self::Appearance,
    Self::Microphone,
    Self::VoiceModels,
    Self::Webcam,
    Self::ShortcutsIpc,
  ];

  /// Short sidebar navigation label.
  pub fn label(self) -> &'static str {
    match self {
      Self::Script => "Script",
      Self::Playback => "Playback",
      Self::Appearance => "Appearance & Window",
      Self::Microphone => "Microphone",
      Self::VoiceModels => "Voice Sync & Models",
      Self::Webcam => "Webcam",
      Self::ShortcutsIpc => "Shortcuts & IPC",
    }
  }

  /// Header subtitle describing the current section.
  pub fn subtitle(self) -> &'static str {
    match self {
      Self::Script => "Load, paste, or edit your Markdown teleprompter script.",
      Self::Playback => "Configure manual scroll speed, start/pause countdowns, and controls.",
      Self::Appearance => "Monitor pinning, Wayland shell mode, KWin blur, theme, and typography.",
      Self::Microphone => "Select your PipeWire input device and monitor live levels.",
      Self::VoiceModels => "Real-time Silero VAD, local speech models, and voice alignment.",
      Self::Webcam => "OBS-safe PipeWire camera underlay, docked PiP, or detached monitor window.",
      Self::ShortcutsIpc => "XDG GlobalShortcuts portal bindings and D-Bus / CLI remote control.",
    }
  }
}

/// Broadcast-style VU meter ballistics with fast attack, smooth exponential release,
/// and a peak-hold marker that rests briefly before gliding back to zero.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VuMeterBallistics {
  smoothed_rms: f32,
  peak_hold: f32,
  peak_hold_remaining: f32,
  stepped: bool,
}

impl VuMeterBallistics {
  const ATTACK_TAU_SECS: f32 = 0.035;
  const RELEASE_TAU_SECS: f32 = 0.220;
  const PEAK_HOLD_SECS: f32 = 0.500;
  const PEAK_DECAY_PER_SEC: f32 = 0.55;
  const ACTIVE_EPSILON: f32 = 0.002;

  /// Advances the smoothed RMS bar and peak-hold indicator by `dt_secs` toward `levels`.
  pub fn step(&mut self, levels: VuLevels, muted: bool, dt_secs: f32) -> (f32, f32) {
    self.stepped = true;
    let dt = if dt_secs.is_finite() && dt_secs > 0.0 {
      dt_secs.clamp(0.001, 0.5)
    } else {
      0.033
    };
    let target_rms = if muted {
      0.0
    } else {
      amplitude_to_meter(levels.rms)
    };
    let target_peak = if muted {
      0.0
    } else {
      amplitude_to_meter(levels.peak)
    };

    let tau = if target_rms >= self.smoothed_rms {
      Self::ATTACK_TAU_SECS
    } else {
      Self::RELEASE_TAU_SECS
    };
    let alpha = 1.0 - (-dt / tau).exp();
    self.smoothed_rms += (target_rms - self.smoothed_rms) * alpha;
    if self.smoothed_rms < Self::ACTIVE_EPSILON && target_rms <= 0.0 {
      self.smoothed_rms = 0.0;
    }

    if target_peak >= self.peak_hold {
      self.peak_hold = target_peak;
      self.peak_hold_remaining = Self::PEAK_HOLD_SECS;
    } else if self.peak_hold_remaining > 0.0 {
      self.peak_hold_remaining = (self.peak_hold_remaining - dt).max(0.0);
    } else {
      self.peak_hold = (self.peak_hold - Self::PEAK_DECAY_PER_SEC * dt)
        .max(target_peak)
        .max(0.0);
      if self.peak_hold < Self::ACTIVE_EPSILON && target_peak <= 0.0 {
        self.peak_hold = 0.0;
      }
    }

    (self.smoothed_rms, self.peak_hold)
  }

  /// Returns the current smoothed `(rms_norm, peak_norm)` in `0.0..=1.0`.
  pub fn display_levels(&self) -> (f32, f32) {
    (self.smoothed_rms, self.peak_hold)
  }

  /// Returns `true` while the meter or peak hold is still gliding back to zero.
  pub fn is_active(&self) -> bool {
    self.smoothed_rms >= Self::ACTIVE_EPSILON || self.peak_hold >= Self::ACTIVE_EPSILON
  }
}

/// Mutable UI state for the on-demand `Kprompter Settings` window.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupUiState {
  pub active_section: SettingsSection,
  pub script_text: String,
  pub script_path: Option<PathBuf>,
  pub script_dirty: bool,
  pub draft_config: AppConfig,
  pub status_message: Option<String>,
  pub status_message_expires_at: Option<Instant>,
  pub playback_mode: PlaybackMode,
  pub audio_sources: Vec<AudioDeviceInfo>,
  pub vu_levels: VuLevels,
  pub vu_ballistics: VuMeterBallistics,
  pub installed_models: HashSet<String>,
  pub active_download: Option<DownloadProgress>,
  pub custom_model_draft: CustomModelConfig,
  pub voice_status: Option<String>,
  pub video_devices: Vec<VideoDeviceInfo>,
  pub webcam_status: Option<String>,
  pub shortcuts_status: Option<String>,
  pub dbus_available: bool,
}

impl SetupUiState {
  /// Builds an initial [`SetupUiState`] snapshot from active runtime configuration and script buffer.
  pub fn from_app(config: &AppConfig, script_text: String, script_path: Option<PathBuf>) -> Self {
    Self {
      active_section: SettingsSection::Script,
      script_text,
      script_path,
      script_dirty: false,
      draft_config: config.clone(),
      status_message: None,
      status_message_expires_at: None,
      playback_mode: PlaybackMode::ManualWpm,
      audio_sources: Vec::new(),
      vu_levels: VuLevels::default(),
      vu_ballistics: VuMeterBallistics::default(),
      installed_models: HashSet::new(),
      active_download: None,
      custom_model_draft: CustomModelConfig::default(),
      voice_status: None,
      video_devices: Vec::new(),
      webcam_status: None,
      shortcuts_status: None,
      dbus_available: false,
    }
  }
}

/// Applies KDE Plasma 6 Breeze Dark visual styling once per `egui_ctx`.
fn apply_plasma_breeze_visuals(egui_ctx: &egui::Context) {
  let flag_id = egui::Id::NULL.with("kprompter_breeze_visuals_applied");
  let already_applied = egui_ctx.data(|d| d.get_temp::<bool>(flag_id).unwrap_or(false));
  if already_applied {
    return;
  }
  let mut visuals = egui::Visuals::dark();
  visuals.panel_fill = BREEZE_WINDOW_BG;
  visuals.window_fill = BREEZE_WINDOW_BG;
  visuals.faint_bg_color = BREEZE_CARD_BG;
  visuals.extreme_bg_color = BREEZE_SIDEBAR_BG;
  visuals.override_text_color = Some(BREEZE_TEXT);
  visuals.hyperlink_color = BREEZE_ACCENT;
  visuals.warn_fg_color = BREEZE_NEUTRAL;
  visuals.error_fg_color = BREEZE_NEGATIVE;

  visuals.selection.bg_fill = BREEZE_ACCENT_DARK;
  visuals.selection.stroke = egui::Stroke::new(1.0, BREEZE_ACCENT);

  let corner = egui::CornerRadius::same(4);
  visuals.widgets.noninteractive.bg_fill = BREEZE_CARD_BG;
  visuals.widgets.noninteractive.weak_bg_fill = BREEZE_CARD_BG;
  visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, BREEZE_BORDER);
  visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, BREEZE_TEXT);
  visuals.widgets.noninteractive.corner_radius = corner;

  visuals.widgets.inactive.bg_fill = BREEZE_WIDGET_BG;
  visuals.widgets.inactive.weak_bg_fill = BREEZE_WIDGET_BG;
  visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, BREEZE_BORDER);
  visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, BREEZE_TEXT);
  visuals.widgets.inactive.corner_radius = corner;

  visuals.widgets.hovered.bg_fill = BREEZE_WIDGET_HOVER;
  visuals.widgets.hovered.weak_bg_fill = BREEZE_WIDGET_HOVER;
  visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, BREEZE_ACCENT);
  visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, BREEZE_TEXT);
  visuals.widgets.hovered.corner_radius = corner;

  visuals.widgets.active.bg_fill = BREEZE_ACCENT_DARK;
  visuals.widgets.active.weak_bg_fill = BREEZE_ACCENT_DARK;
  visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, BREEZE_ACCENT);
  visuals.widgets.active.fg_stroke = egui::Stroke::new(1.5, egui::Color32::WHITE);
  visuals.widgets.active.corner_radius = corner;

  visuals.widgets.open.bg_fill = BREEZE_WIDGET_HOVER;
  visuals.widgets.open.weak_bg_fill = BREEZE_WIDGET_HOVER;
  visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0, BREEZE_ACCENT);
  visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0, BREEZE_TEXT);
  visuals.widgets.open.corner_radius = corner;

  egui_ctx.set_visuals(visuals);
  egui_ctx.data_mut(|d| d.insert_temp(flag_id, true));
}

/// Kirigami-inspired `FormCardPage` scroll container: centered column capped at 680px on wide
/// windows and fluidly shrinking to 100% width on compact windows with zero resize jitter.
fn kirigami_page_scroll(ui: &mut egui::Ui, id_salt: &str, content: impl FnOnce(&mut egui::Ui)) {
  egui::ScrollArea::vertical()
    .id_salt(id_salt)
    .auto_shrink([false, false])
    .show(ui, |ui| {
      let avail_w = ui.available_width().max(200.0);
      let col_w = avail_w.min(KIRIGAMI_FORM_MAX_WIDTH_PX);
      let side_pad = ((avail_w - col_w) * 0.5).max(0.0);
      ui.horizontal(|ui| {
        if side_pad > 0.5 {
          ui.add_space(side_pad);
        }
        ui.allocate_ui_with_layout(
          egui::vec2(col_w, 0.0),
          egui::Layout::top_down(egui::Align::Min),
          |ui| {
            ui.set_max_width(col_w);
            // Quantize slider width to 16px steps to avoid per-pixel layout churn during drag.
            ui.spacing_mut().slider_width =
              ((col_w * 0.40).clamp(110.0, 260.0) / 16.0).round() * 16.0;
            content(ui);
          },
        );
      });
      ui.add_space(12.0);
    });
}

/// Kirigami-inspired `FormCard` container with subtle Breeze border and rounded corners.
fn kirigami_form_card(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
  let card_w = ui.available_width().max(180.0);
  ui.label(
    egui::RichText::new(title)
      .size(13.5)
      .strong()
      .color(BREEZE_TEXT),
  );
  ui.add_space(4.0);
  egui::Frame::NONE
    .fill(BREEZE_CARD_BG)
    .stroke(egui::Stroke::new(1.0, BREEZE_BORDER))
    .corner_radius(egui::CornerRadius::same(8))
    .inner_margin(egui::Margin::symmetric(14, 12))
    .show(ui, |ui| {
      ui.set_width((card_w - 28.0).max(140.0));
      ui.spacing_mut().item_spacing.y = 8.0;
      body(ui);
    });
}

fn breeze_banner(ui: &mut egui::Ui, color: egui::Color32, content: impl FnOnce(&mut egui::Ui)) {
  let fill = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26);
  egui::Frame::NONE
    .fill(fill)
    .stroke(egui::Stroke::new(1.0, color))
    .corner_radius(egui::CornerRadius::same(6))
    .inner_margin(egui::Margin::symmetric(10, 7))
    .show(ui, |ui| {
      ui.set_min_width(ui.available_width());
      content(ui);
    });
}

fn draw_sidebar_nav_item(
  ui: &mut egui::Ui,
  current: &mut SettingsSection,
  section: SettingsSection,
) {
  let selected = *current == section;
  let width = ui.available_width();
  let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 32.0), egui::Sense::click());
  let painter = ui.painter();

  if selected {
    painter.rect_filled(rect, egui::CornerRadius::same(5), BREEZE_ACCENT_TINT);
    painter.rect_stroke(
      rect,
      egui::CornerRadius::same(5),
      egui::Stroke::new(1.0, egui::Color32::from_rgb(44, 108, 146)),
      egui::StrokeKind::Inside,
    );
    let accent_bar = egui::Rect::from_min_max(
      egui::pos2(rect.min.x + 2.0, rect.min.y + 6.0),
      egui::pos2(rect.min.x + 5.0, rect.max.y - 6.0),
    );
    painter.rect_filled(accent_bar, egui::CornerRadius::same(2), BREEZE_ACCENT);
  } else if response.hovered() {
    painter.rect_filled(rect, egui::CornerRadius::same(5), BREEZE_WIDGET_BG);
  }

  let text_color = if selected {
    BREEZE_TEXT
  } else {
    egui::Color32::from_rgb(208, 214, 220)
  };
  painter.text(
    egui::pos2(rect.min.x + 14.0, rect.center().y),
    egui::Align2::LEFT_CENTER,
    section.label(),
    egui::FontId::proportional(13.5),
    text_color,
  );

  if response.clicked() {
    *current = section;
  }
}

/// Draws the on-demand `Kprompter Settings` window contents and returns emitted [`UiAction`]s.
pub fn draw_setup_ui(
  egui_ctx: &egui::Context,
  state: &mut SetupUiState,
  outputs: &[OutputInfo],
) -> Vec<UiAction> {
  let mut actions = Vec::new();
  apply_plasma_breeze_visuals(egui_ctx);

  if state
    .status_message_expires_at
    .is_some_and(|deadline| Instant::now() >= deadline)
  {
    state.status_message = None;
    state.status_message_expires_at = None;
  }

  let before_cfg = state.draft_config.clone();

  egui_ctx.root_ui(|ui| {
    let viewport_w = ui.available_width();
    let compact = viewport_w < KIRIGAMI_COMPACT_BREAKPOINT_PX;

    if compact {
      egui::Panel::top("kprompter_settings_compact_nav")
        .resizable(false)
        .frame(
          egui::Frame::NONE
            .fill(BREEZE_SIDEBAR_BG)
            .stroke(egui::Stroke::new(1.0, BREEZE_BORDER))
            .inner_margin(egui::Margin::symmetric(12, 10)),
        )
        .show(ui, |ui| {
          ui.horizontal_wrapped(|ui| {
            ui.label(
              egui::RichText::new("Kprompter Settings")
                .size(14.5)
                .strong()
                .color(BREEZE_TEXT),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
              if ui
                .button(egui::RichText::new("Quit").color(BREEZE_NEGATIVE))
                .clicked()
              {
                actions.push(UiAction::Quit);
              }
              if ui.button("Close").clicked() {
                actions.push(UiAction::CloseSetup);
              }
              if ui.button("Show/Hide Overlay").clicked() {
                actions.push(UiAction::ToggleOverlayVisible);
              }
            });
          });
          ui.add_space(6.0);
          ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
            for section in SettingsSection::ALL {
              ui.selectable_value(&mut state.active_section, section, section.label());
            }
          });
        });
    } else {
      egui::Panel::left("kprompter_settings_sidebar")
        .exact_size(SIDEBAR_WIDTH_PX)
        .resizable(false)
        .frame(
          egui::Frame::NONE
            .fill(BREEZE_SIDEBAR_BG)
            .stroke(egui::Stroke::new(1.0, BREEZE_BORDER))
            .inner_margin(egui::Margin::symmetric(10, 14)),
        )
        .show(ui, |ui| {
          ui.label(
            egui::RichText::new("Kprompter Settings")
              .size(15.5)
              .strong()
              .color(BREEZE_TEXT),
          );
          ui.label(
            egui::RichText::new("KDE Plasma 6 Teleprompter")
              .size(11.0)
              .color(BREEZE_SUBTEXT),
          );
          ui.add_space(10.0);
          ui.separator();
          ui.add_space(6.0);

          ui.spacing_mut().item_spacing.y = 4.0;
          for section in SettingsSection::ALL {
            draw_sidebar_nav_item(ui, &mut state.active_section, section);
          }

          ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
              let half = ((ui.available_width() - 6.0) * 0.5).max(60.0);
              if ui
                .add_sized(egui::vec2(half, 28.0), egui::Button::new("Close"))
                .clicked()
              {
                actions.push(UiAction::CloseSetup);
              }
              if ui
                .add_sized(
                  egui::vec2(half, 28.0),
                  egui::Button::new(egui::RichText::new("Quit").color(BREEZE_NEGATIVE)),
                )
                .clicked()
              {
                actions.push(UiAction::Quit);
              }
            });
            if ui
              .add_sized(
                egui::vec2(ui.available_width(), 28.0),
                egui::Button::new("Show/Hide Overlay"),
              )
              .clicked()
            {
              actions.push(UiAction::ToggleOverlayVisible);
            }
            ui.separator();
            let mode_badge = match state.playback_mode {
              PlaybackMode::ManualWpm => "Mode: Manual WPM",
              PlaybackMode::VoiceSync => "Mode: Voice Sync",
            };
            ui.label(
              egui::RichText::new(mode_badge)
                .size(11.5)
                .color(BREEZE_SUBTEXT),
            );
          });
        });
    }

    let content_margin = if compact { 12 } else { 18 };
    egui::CentralPanel::default()
      .frame(
        egui::Frame::NONE
          .fill(BREEZE_WINDOW_BG)
          .inner_margin(egui::Margin::symmetric(content_margin, 14)),
      )
      .show(ui, |ui| {
        // Kirigami page header.
        ui.horizontal(|ui| {
          ui.vertical(|ui| {
            ui.label(
              egui::RichText::new(state.active_section.label())
                .size(19.0)
                .strong()
                .color(BREEZE_TEXT),
            );
            ui.label(
              egui::RichText::new(state.active_section.subtitle())
                .size(12.0)
                .color(BREEZE_SUBTEXT),
            );
          });
          ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
              .button("Reset Defaults")
              .on_hover_text("Restore recommended studio defaults (keeps recent scripts)")
              .clicked()
            {
              let recent = std::mem::take(&mut state.draft_config.recent_scripts);
              state.draft_config = AppConfig::default();
              state.draft_config.recent_scripts = recent;
              state.status_message = Some("Restored recommended default settings.".to_string());
              state.status_message_expires_at = Some(Instant::now() + STATUS_BANNER_TIMEOUT);
            }
          });
        });
        ui.add_space(6.0);
        ui.separator();
        ui.add_space(8.0);

        if let Some(status) = state.status_message.clone() {
          let mut dismiss = false;
          breeze_banner(ui, BREEZE_ACCENT, |ui| {
            ui.horizontal(|ui| {
              ui.label(egui::RichText::new(&status).color(BREEZE_TEXT));
              ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("×").clicked() {
                  dismiss = true;
                }
              });
            });
          });
          if dismiss {
            state.status_message = None;
            state.status_message_expires_at = None;
          }
          ui.add_space(8.0);
        }

        match state.active_section {
          SettingsSection::Script => draw_script_section(ui, state, &mut actions),
          SettingsSection::Playback => draw_playback_section(ui, state),
          SettingsSection::Appearance => draw_appearance_section(ui, state, outputs, &mut actions),
          SettingsSection::Microphone => draw_microphone_section(ui, state, &mut actions),
          SettingsSection::VoiceModels => draw_voice_models_section(ui, state, &mut actions),
          SettingsSection::Webcam => draw_webcam_section(ui, state, &mut actions),
          SettingsSection::ShortcutsIpc => draw_shortcuts_ipc_section(ui, state, &mut actions),
        }
      });
  });

  if config_meaningfully_changed(&before_cfg, &state.draft_config) {
    actions.push(UiAction::UpdateConfig(state.draft_config.clone()));
  } else {
    state.draft_config = before_cfg;
  }

  actions
}

fn draw_script_section(ui: &mut egui::Ui, state: &mut SetupUiState, actions: &mut Vec<UiAction>) {
  let path_label = state
    .script_path
    .as_ref()
    .map(|p| p.display().to_string())
    .unwrap_or_else(|| "Buffer (no backing file)".to_string());

  let word_count = state.script_text.split_whitespace().count();
  let wpm = state.draft_config.playback.manual_wpm.max(1) as usize;
  let est_secs = ((word_count as f32 / wpm as f32) * 60.0).round() as u32;
  let est_mm = est_secs / 60;
  let est_ss = est_secs % 60;

  egui::Frame::NONE
    .fill(BREEZE_CARD_BG)
    .stroke(egui::Stroke::new(1.0, BREEZE_BORDER))
    .corner_radius(egui::CornerRadius::same(8))
    .inner_margin(egui::Margin::symmetric(12, 10))
    .show(ui, |ui| {
      ui.set_min_width(ui.available_width());
      ui.horizontal_wrapped(|ui| {
        ui.label(
          egui::RichText::new(format!("Source: {path_label}"))
            .size(12.5)
            .color(BREEZE_SUBTEXT),
        );
        ui.label(
          egui::RichText::new(format!(
            "• {word_count} words • ~{est_mm}:{est_ss:02} @ {wpm} WPM"
          ))
          .size(12.0)
          .color(BREEZE_SUBTEXT),
        );
        if state.script_dirty {
          ui.colored_label(BREEZE_NEUTRAL, "(unsaved)");
        }
      });

      ui.add_space(6.0);
      ui.horizontal_wrapped(|ui| {
        if ui.button("Open .md…").clicked() {
          actions.push(UiAction::OpenFileDialog);
        }
        if !state.draft_config.recent_scripts.is_empty() {
          egui::ComboBox::from_id_salt("kprompter_recent_scripts")
            .selected_text("Recent…")
            .show_ui(ui, |ui| {
              let recents = state.draft_config.recent_scripts.clone();
              for p in recents {
                let label = p
                  .file_name()
                  .map(|n| n.to_string_lossy().into_owned())
                  .unwrap_or_else(|| p.display().to_string());
                if ui
                  .selectable_label(false, label)
                  .on_hover_text(p.display().to_string())
                  .clicked()
                {
                  actions.push(UiAction::LoadScriptFile(p));
                }
              }
            });
        }
        if ui.button("Paste from Clipboard").clicked() {
          actions.push(UiAction::PasteFromClipboard);
        }
        let apply_btn = egui::Button::new(egui::RichText::new("Apply").color(egui::Color32::WHITE))
          .fill(BREEZE_ACCENT_DARK);
        if ui.add(apply_btn).clicked() {
          state.script_dirty = false;
          actions.push(UiAction::ApplyScriptEdit {
            text: state.script_text.clone(),
            save_to_disk: false,
          });
        }
        let can_save = state.script_path.is_some();
        if ui
          .add_enabled(can_save, egui::Button::new("Save to File"))
          .clicked()
        {
          state.script_dirty = false;
          actions.push(UiAction::ApplyScriptEdit {
            text: state.script_text.clone(),
            save_to_disk: true,
          });
        }
        ui.separator();
        if ui
          .button("Prev Section")
          .on_hover_text("Jump to previous heading ([ or Ctrl+Up)")
          .clicked()
        {
          actions.push(UiAction::JumpPrevHeading);
        }
        if ui
          .button("Next Section")
          .on_hover_text("Jump to next heading (] or Ctrl+Down)")
          .clicked()
        {
          actions.push(UiAction::JumpNextHeading);
        }
      });
    });

  ui.add_space(10.0);
  let editor_height = ui.available_height().max(220.0);
  egui::Frame::NONE
    .fill(BREEZE_SIDEBAR_BG)
    .stroke(egui::Stroke::new(1.0, BREEZE_BORDER))
    .corner_radius(egui::CornerRadius::same(8))
    .inner_margin(egui::Margin::same(8))
    .show(ui, |ui| {
      egui::ScrollArea::vertical()
        .id_salt("kprompter_settings_script_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
          let edit_resp = ui.add_sized(
            egui::vec2(ui.available_width(), (editor_height - 20.0).max(180.0)),
            egui::TextEdit::multiline(&mut state.script_text)
              .frame(egui::Frame::NONE)
              .desired_width(f32::INFINITY)
              .desired_rows(20),
          );
          if edit_resp.changed() {
            state.script_dirty = true;
          }
        });
    });
}

const OVERLAY_SHORTCUTS: [(&str, &str); 14] = [
  ("Space", "Play / Pause"),
  ("Up / Down", "Adjust Manual WPM (±10)"),
  ("Left / Right", "Rewind / Forward 3 lines"),
  ("PageUp / PageDown", "Rewind / Forward 6 lines"),
  ("Backspace", "Rewind previous sentence"),
  ("[ / ] or Ctrl+Up/Down", "Previous / Next heading"),
  ("1-9", "Jump to heading 1-9"),
  ("R / Home", "Restart from top with countdown"),
  ("Ctrl+Scroll / Ctrl±", "Adjust font size"),
  ("Alt+Scroll", "Adjust background opacity"),
  ("C", "Toggle Click-Through"),
  ("S", "Open / Close Settings"),
  ("Esc", "Hide Overlay"),
  ("Ctrl+Q", "Quit"),
];

fn keycap_badge(ui: &mut egui::Ui, label: &str) {
  egui::Frame::NONE
    .fill(BREEZE_WIDGET_BG)
    .stroke(egui::Stroke::new(1.0, BREEZE_BORDER))
    .corner_radius(egui::CornerRadius::same(4))
    .inner_margin(egui::Margin::symmetric(6, 2))
    .show(ui, |ui| {
      ui.label(
        egui::RichText::new(label)
          .size(11.0)
          .monospace()
          .color(BREEZE_TEXT),
      );
    });
}

fn draw_shortcuts_grid(ui: &mut egui::Ui, id: &str) {
  egui::Grid::new(id)
    .num_columns(4)
    .spacing([10.0, 6.0])
    .show(ui, |ui| {
      for pair in OVERLAY_SHORTCUTS.chunks(2) {
        keycap_badge(ui, pair[0].0);
        ui.label(
          egui::RichText::new(pair[0].1)
            .size(11.5)
            .color(BREEZE_SUBTEXT),
        );
        if let Some((keys, desc)) = pair.get(1) {
          keycap_badge(ui, keys);
          ui.label(egui::RichText::new(*desc).size(11.5).color(BREEZE_SUBTEXT));
        }
        ui.end_row();
      }
    });
}

fn draw_playback_section(ui: &mut egui::Ui, state: &mut SetupUiState) {
  kirigami_page_scroll(ui, "kprompter_settings_playback_scroll", |ui| {
    kirigami_form_card(ui, "Scrolling & Countdown", |ui| {
      ui.add(
        egui::Slider::new(
          &mut state.draft_config.playback.manual_wpm,
          MIN_WPM..=MAX_WPM,
        )
        .text("Manual Speed (WPM)"),
      );
      ui.separator();
      ui.checkbox(
        &mut state.draft_config.playback.countdown_enabled,
        "Countdown on start (restart always counts down)",
      );
      ui.checkbox(
        &mut state.draft_config.playback.countdown_after_pause,
        "Countdown after manual pause",
      );
      ui.add(
        egui::Slider::new(&mut state.draft_config.playback.countdown_seconds, 1..=10)
          .text("Countdown Seconds"),
      );
      ui.checkbox(
        &mut state.draft_config.playback.countdown_flash,
        "Flash border when countdown ends",
      );
      ui.separator();
      ui.checkbox(
        &mut state.draft_config.playback.show_progress_eta,
        "Show Progress & ETA in Overlay Footer",
      );
    });

    ui.add_space(12.0);
    kirigami_form_card(ui, "Overlay Keyboard Controls", |ui| {
      draw_shortcuts_grid(ui, "kprompter_playback_keys_grid");
    });
  });
}

fn draw_appearance_section(
  ui: &mut egui::Ui,
  state: &mut SetupUiState,
  outputs: &[OutputInfo],
  actions: &mut Vec<UiAction>,
) {
  kirigami_page_scroll(ui, "kprompter_settings_appearance_scroll", |ui| {
    kirigami_form_card(ui, "Window & Monitor", |ui| {
      let selected_monitor = state
        .draft_config
        .pinned_output
        .as_deref()
        .unwrap_or("Auto (Primary)");
      egui::ComboBox::from_label("Monitor")
        .selected_text(selected_monitor)
        .show_ui(ui, |ui| {
          ui.selectable_value(
            &mut state.draft_config.pinned_output,
            None,
            "Auto (Primary)",
          );
          for output in outputs {
            let label = if output.description.is_empty() {
              format!(
                "{} ({}×{})",
                output.name, output.logical_size.0, output.logical_size.1
              )
            } else {
              format!(
                "{} — {} ({}×{})",
                output.name, output.description, output.logical_size.0, output.logical_size.1
              )
            };
            ui.selectable_value(
              &mut state.draft_config.pinned_output,
              Some(output.name.clone()),
              label,
            );
          }
        });

      ui.horizontal_wrapped(|ui| {
        ui.label("Window Type:");
        ui.radio_value(
          &mut state.draft_config.shell_mode,
          ShellMode::LayerShell,
          "Layer Shell (wlr-layer-shell)",
        );
        ui.radio_value(
          &mut state.draft_config.shell_mode,
          ShellMode::XdgToplevel,
          "Floating Window (xdg_toplevel)",
        );
      });

      ui.horizontal_wrapped(|ui| {
        ui.checkbox(
          &mut state.draft_config.overlay_interactive_default,
          "Start interactive on launch",
        );
        if ui.button("Toggle Click-Through").clicked() {
          actions.push(UiAction::ToggleClickThrough);
        }
      });

      ui.checkbox(
        &mut state.draft_config.frosted_blur,
        "Frosted Blur (KDE Plasma KWin)",
      );
      let blur_effective = matches!(
        state.draft_config.theme,
        ThemePreset::DarkTranslucent | ThemePreset::Light
      ) && state.draft_config.background_opacity < 0.99
        && state.draft_config.webcam.mode != WebcamMode::Underlay;
      if state.draft_config.frosted_blur && !blur_effective {
        ui.label(
          egui::RichText::new(
            "Note: KWin blur pauses automatically for Chroma/opaque themes or Webcam Underlay.",
          )
          .size(11.5)
          .color(BREEZE_SUBTEXT),
        );
      }
    });

    ui.add_space(12.0);
    kirigami_form_card(ui, "Theme & Typography", |ui| {
      egui::ComboBox::from_label("Theme")
        .selected_text(theme_label(state.draft_config.theme))
        .show_ui(ui, |ui| {
          for preset in [
            ThemePreset::DarkTranslucent,
            ThemePreset::Light,
            ThemePreset::ChromaGreen,
            ThemePreset::ChromaBlue,
          ] {
            ui.selectable_value(&mut state.draft_config.theme, preset, theme_label(preset));
          }
        });

      ui.horizontal_wrapped(|ui| {
        ui.label("Text Color:");
        let default_rgba = theme_palette(state.draft_config.theme, 1.0).text_rgba;
        let mut rgb = state.draft_config.text_color.unwrap_or([
          default_rgba[0],
          default_rgba[1],
          default_rgba[2],
        ]);
        if ui.color_edit_button_srgb(&mut rgb).changed() {
          state.draft_config.text_color = Some(rgb);
        }

        let swatches: &[([u8; 3], &str)] = &[
          ([0xF5, 0xF5, 0xF5], "Crisp White"),
          ([0xFF, 0xF3, 0xC4], "Warm Cream"),
          ([0xFF, 0xD1, 0x66], "Amber Yellow"),
          ([0xA7, 0xF3, 0xD0], "Soft Mint"),
          ([0xBA, 0xE6, 0xFD], "Sky Blue"),
          ([0x11, 0x18, 0x27], "Charcoal"),
        ];
        for &(swatch, tip) in swatches {
          let color = egui::Color32::from_rgb(swatch[0], swatch[1], swatch[2]);
          let selected = state.draft_config.text_color == Some(swatch);
          let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
          let painter = ui.painter();
          painter.rect_filled(rect, egui::CornerRadius::same(4), color);
          let stroke_color = if selected {
            BREEZE_ACCENT
          } else {
            BREEZE_BORDER
          };
          painter.rect_stroke(
            rect,
            egui::CornerRadius::same(4),
            egui::Stroke::new(if selected { 2.0 } else { 1.0 }, stroke_color),
            egui::StrokeKind::Inside,
          );
          if resp.on_hover_text(tip).clicked() {
            state.draft_config.text_color = Some(swatch);
          }
        }

        if ui
          .add_enabled(
            state.draft_config.text_color.is_some(),
            egui::Button::new("Theme Default"),
          )
          .clicked()
        {
          state.draft_config.text_color = None;
        }
      });

      let base_palette = theme_palette(state.draft_config.theme, 1.0);
      let body_fallback = state.draft_config.text_color.unwrap_or([
        base_palette.text_rgba[0],
        base_palette.text_rgba[1],
        base_palette.text_rgba[2],
      ]);
      let heading_fallback = [
        base_palette.heading_rgba[0],
        base_palette.heading_rgba[1],
        base_palette.heading_rgba[2],
      ];

      egui::Grid::new("markdown_style_colors_grid")
        .num_columns(3)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
          type StyleColorRow<'a> = (&'static str, &'a mut Option<[u8; 3]>, [u8; 3]);
          let rows: [StyleColorRow<'_>; 5] = [
            (
              "Heading (H1)",
              &mut state.draft_config.heading_color,
              heading_fallback,
            ),
            (
              "Subheading (H2–H6)",
              &mut state.draft_config.subheading_color,
              heading_fallback,
            ),
            (
              "Bold (**text**)",
              &mut state.draft_config.bold_color,
              body_fallback,
            ),
            (
              "Italic (*text*)",
              &mut state.draft_config.italic_color,
              body_fallback,
            ),
            (
              "Bold-Italic (***text***)",
              &mut state.draft_config.bold_italic_color,
              body_fallback,
            ),
          ];
          for (label, color_opt, fallback) in rows {
            ui.label(label);
            let mut rgb = color_opt.unwrap_or(fallback);
            if ui.color_edit_button_srgb(&mut rgb).changed() {
              *color_opt = Some(rgb);
            }
            if ui
              .add_enabled(color_opt.is_some(), egui::Button::new("Default"))
              .clicked()
            {
              *color_opt = None;
            }
            ui.end_row();
          }
        });

      ui.horizontal(|ui| {
        ui.label("Font Family:");
        ui.text_edit_singleline(&mut state.draft_config.font.family);
      });

      ui.add(
        egui::Slider::new(&mut state.draft_config.font.base_size_px, 16.0..=96.0)
          .step_by(1.0)
          .text("Font Size (px)"),
      );
      ui.add(
        egui::Slider::new(&mut state.draft_config.font.line_height, 1.0..=2.5)
          .step_by(0.05)
          .text("Line Height"),
      );
      ui.add(
        egui::Slider::new(&mut state.draft_config.font.padding_x, 0.0..=120.0)
          .step_by(2.0)
          .text("Horizontal Padding (px)"),
      );
      ui.add(
        egui::Slider::new(&mut state.draft_config.reading_max_width_px, 0..=1400)
          .step_by(20.0)
          .text("Max Reading Width (0 = Full)"),
      );
      ui.add(
        egui::Slider::new(&mut state.draft_config.background_opacity, 0.1..=1.0)
          .step_by(0.02)
          .text("Background Opacity"),
      );
      ui.add(
        egui::Slider::new(&mut state.draft_config.reading_line_ratio, 0.1..=0.8)
          .step_by(0.02)
          .text("Reading Line Position"),
      );

      ui.separator();
      ui.horizontal_wrapped(|ui| {
        ui.checkbox(
          &mut state.draft_config.blockquotes_are_cues,
          "Blockquotes as cues",
        );
        ui.checkbox(&mut state.draft_config.eyeline_guide, "Eyeline guide");
        ui.checkbox(&mut state.draft_config.mirror_horizontal, "Mirror H");
        ui.checkbox(&mut state.draft_config.mirror_vertical, "Mirror V");
      });

      ui.add_space(6.0);
      let preview_alpha = (state.draft_config.background_opacity.clamp(0.1, 1.0) * 255.0) as u8;
      let preview_bg = egui::Color32::from_rgba_unmultiplied(15, 23, 42, preview_alpha);
      let preview_fg = state
        .draft_config
        .text_color
        .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b))
        .unwrap_or(BREEZE_TEXT);
      let preview_heading = state
        .draft_config
        .heading_color
        .map(|[r, g, b]| egui::Color32::from_rgb(r, g, b))
        .unwrap_or(egui::Color32::from_rgb(248, 250, 252));
      egui::Frame::NONE
        .fill(preview_bg)
        .stroke(egui::Stroke::new(1.0, BREEZE_BORDER))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
          ui.set_min_width(ui.available_width());
          ui.label(
            egui::RichText::new("Preview — Episode Intro")
              .size((state.draft_config.font.base_size_px * 0.55).clamp(13.0, 24.0))
              .strong()
              .color(preview_heading),
          );
          ui.label(
            egui::RichText::new(
              "Speak naturally toward the lens [PAUSE 1s] and keep your pace steady.",
            )
            .size((state.draft_config.font.base_size_px * 0.45).clamp(11.0, 18.0))
            .color(preview_fg),
          );
        });
    });
  });
}

fn draw_microphone_section(
  ui: &mut egui::Ui,
  state: &mut SetupUiState,
  actions: &mut Vec<UiAction>,
) {
  kirigami_page_scroll(ui, "kprompter_settings_mic_scroll", |ui| {
    kirigami_form_card(ui, "PipeWire Input Device", |ui| {
      let selected_mic = match state.draft_config.audio.source_node.as_deref() {
        None => "Default (System)".to_string(),
        Some(node) => state
          .audio_sources
          .iter()
          .find(|dev| dev.node_name == node)
          .map(|dev| dev.description.clone())
          .unwrap_or_else(|| node.to_string()),
      };

      ui.horizontal_wrapped(|ui| {
        egui::ComboBox::from_label("Microphone")
          .selected_text(selected_mic)
          .show_ui(ui, |ui| {
            ui.selectable_value(
              &mut state.draft_config.audio.source_node,
              None,
              "Default (System)",
            );
            for dev in &state.audio_sources {
              let label = if dev.is_default {
                format!("{} (Default)", dev.description)
              } else {
                dev.description.clone()
              };
              ui.selectable_value(
                &mut state.draft_config.audio.source_node,
                Some(dev.node_name.clone()),
                label,
              );
            }
          });
        if ui.button("Refresh").clicked() {
          actions.push(UiAction::RefreshAudioDevices);
        }
      });

      ui.checkbox(&mut state.draft_config.audio.muted, "Mute Microphone");
    });

    ui.add_space(12.0);
    kirigami_form_card(ui, "Input Level Monitor", |ui| {
      let (display_rms, display_peak) = if state.vu_ballistics.stepped {
        state.vu_ballistics.display_levels()
      } else if state.draft_config.audio.muted {
        (0.0, 0.0)
      } else {
        (
          amplitude_to_meter(state.vu_levels.rms),
          amplitude_to_meter(state.vu_levels.peak),
        )
      };
      ui.horizontal(|ui| {
        ui.label("Input Level:");
        if state.draft_config.audio.muted {
          ui.colored_label(BREEZE_NEGATIVE, "Muted");
        }
      });
      draw_vu_meter(
        ui,
        display_rms,
        display_peak,
        state.draft_config.audio.muted,
      );
      ui.label(
        egui::RichText::new(
          "Smoothed broadcast ballistics (35 ms attack, 220 ms release, 500 ms peak hold).",
        )
        .size(11.5)
        .color(BREEZE_SUBTEXT),
      );
    });
  });
}

fn draw_vu_meter(ui: &mut egui::Ui, rms_norm: f32, peak_norm: f32, muted: bool) {
  let width = ui.available_width().max(160.0);
  let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::hover());
  let painter = ui.painter();

  painter.rect_filled(rect, egui::CornerRadius::same(4), BREEZE_SIDEBAR_BG);
  painter.rect_stroke(
    rect,
    egui::CornerRadius::same(4),
    egui::Stroke::new(1.0, BREEZE_BORDER),
    egui::StrokeKind::Inside,
  );

  let inner = rect.shrink(2.0);
  if inner.width() > 0.0 && inner.height() > 0.0 && !muted {
    let rms_clamped = rms_norm.clamp(0.0, 1.0);
    let peak_clamped = peak_norm.clamp(0.0, 1.0);

    let segments = [
      (0.0_f32, 0.65_f32, BREEZE_POSITIVE),
      (0.65_f32, 0.85_f32, BREEZE_NEUTRAL),
      (0.85_f32, 1.0_f32, BREEZE_NEGATIVE),
    ];
    for (start, end, color) in segments {
      if rms_clamped <= start {
        break;
      }
      let seg_end = rms_clamped.min(end);
      let x0 = inner.min.x + inner.width() * start;
      let x1 = inner.min.x + inner.width() * seg_end;
      if x1 > x0 {
        let seg_rect =
          egui::Rect::from_min_max(egui::pos2(x0, inner.min.y), egui::pos2(x1, inner.max.y));
        painter.rect_filled(seg_rect, egui::CornerRadius::same(2), color);
      }
    }

    if peak_clamped > 0.01 {
      let peak_x =
        (inner.min.x + inner.width() * peak_clamped).clamp(inner.min.x, inner.max.x - 2.5);
      let peak_rect = egui::Rect::from_min_max(
        egui::pos2(peak_x, inner.min.y),
        egui::pos2((peak_x + 2.5).min(inner.max.x), inner.max.y),
      );
      let peak_color = if peak_clamped >= 0.85 {
        egui::Color32::from_rgb(255, 138, 148)
      } else if peak_clamped >= 0.65 {
        egui::Color32::from_rgb(255, 224, 130)
      } else {
        egui::Color32::from_rgb(134, 239, 172)
      };
      painter.rect_filled(peak_rect, egui::CornerRadius::same(1), peak_color);
    }
  }

  // Subtle dB tick marks along the meter bar.
  for frac in [0.22_f32, 0.55, 0.78, 0.89] {
    let tx = inner.min.x + inner.width() * frac;
    painter.line_segment(
      [egui::pos2(tx, inner.min.y), egui::pos2(tx, inner.max.y)],
      egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(27, 30, 32, 130)),
    );
  }

  let (scale_rect, _) = ui.allocate_exact_size(egui::vec2(width, 14.0), egui::Sense::hover());
  let scale_painter = ui.painter();
  for (frac, label, align) in [
    (0.0_f32, "-54 dB", egui::Align2::LEFT_CENTER),
    (0.55_f32, "-24 dB", egui::Align2::CENTER_CENTER),
    (0.78_f32, "-12 dB", egui::Align2::CENTER_CENTER),
    (0.89_f32, "-6 dB", egui::Align2::CENTER_CENTER),
    (1.0_f32, "0 dB", egui::Align2::RIGHT_CENTER),
  ] {
    scale_painter.text(
      egui::pos2(
        scale_rect.min.x + scale_rect.width() * frac,
        scale_rect.center().y,
      ),
      align,
      label,
      egui::FontId::proportional(10.5),
      BREEZE_SUBTEXT,
    );
  }
}

fn amplitude_to_meter(amp: f32) -> f32 {
  if !amp.is_finite() || amp <= 1e-4 {
    return 0.0;
  }
  let db = 20.0 * amp.clamp(1e-4, 1.0).log10();
  ((db + 54.0) / 54.0).clamp(0.0, 1.0)
}

fn draw_voice_models_section(
  ui: &mut egui::Ui,
  state: &mut SetupUiState,
  actions: &mut Vec<UiAction>,
) {
  kirigami_page_scroll(ui, "kprompter_settings_voice_scroll", |ui| {
    let mic_ok = !state.audio_sources.is_empty();
    let vad_ok = state.installed_models.contains("silero-vad");
    let asr_ok = state
      .installed_models
      .contains(&state.draft_config.speech.active_model);
    let ready_color = if mic_ok && vad_ok && asr_ok {
      BREEZE_POSITIVE
    } else {
      BREEZE_NEUTRAL
    };
    breeze_banner(ui, ready_color, |ui| {
      ui.horizontal_wrapped(|ui| {
        ui.colored_label(
          if vad_ok && asr_ok {
            BREEZE_POSITIVE
          } else {
            BREEZE_NEUTRAL
          },
          if vad_ok && asr_ok {
            "Models ready"
          } else {
            "Models missing"
          },
        );
        ui.label("•");
        ui.colored_label(
          if mic_ok {
            BREEZE_POSITIVE
          } else {
            BREEZE_NEUTRAL
          },
          if mic_ok {
            "Mic ready"
          } else {
            "No mic detected"
          },
        );
        if !mic_ok && ui.small_button("Open Microphone").clicked() {
          state.active_section = SettingsSection::Microphone;
        }
      });
    });
    ui.add_space(8.0);
    kirigami_form_card(ui, "Voice Sync Engine", |ui| {
      let mut mode = state.playback_mode;
      ui.horizontal(|ui| {
        ui.label("Playback Mode:");
        ui.radio_value(&mut mode, PlaybackMode::ManualWpm, "Manual WPM");
        ui.radio_value(&mut mode, PlaybackMode::VoiceSync, "Voice Sync");
      });
      if mode != state.playback_mode {
        actions.push(UiAction::SetPlaybackMode(mode));
      }

      if let Some(status) = &state.voice_status {
        breeze_banner(ui, BREEZE_NEUTRAL, |ui| {
          ui.horizontal_wrapped(|ui| {
            ui.colored_label(BREEZE_NEUTRAL, status);
            let vad_missing = !state.installed_models.contains("silero-vad");
            let asr_missing = !state
              .installed_models
              .contains(&state.draft_config.speech.active_model);
            if (vad_missing || asr_missing)
              && state.active_download.is_none()
              && ui.button("Download Model").clicked()
            {
              if vad_missing {
                actions.push(UiAction::DownloadModel("silero-vad".to_string()));
              }
              if asr_missing {
                actions.push(UiAction::DownloadModel(
                  state.draft_config.speech.active_model.clone(),
                ));
              }
            }
          });
        });
      }

      let vad_installed = state.installed_models.contains("silero-vad");
      ui.horizontal_wrapped(|ui| {
        ui.label("Voice Activity Detector (VAD):");
        ui.label(egui::RichText::new("Silero VAD (v4)").strong());
        if vad_installed {
          ui.colored_label(BREEZE_POSITIVE, "[Active — Always On]");
        } else {
          ui.colored_label(BREEZE_NEUTRAL, "[Required — Not installed]");
        }
      });

      egui::ComboBox::from_label("ASR Language")
        .selected_text(speech_language_label(state.draft_config.speech.language))
        .show_ui(ui, |ui| {
          for lang in [
            SpeechLanguage::English,
            SpeechLanguage::Spanish,
            SpeechLanguage::Multilingual,
          ] {
            ui.selectable_value(
              &mut state.draft_config.speech.language,
              lang,
              speech_language_label(lang),
            );
          }
        });

      let active_display = ModelManager::find_spec(&state.draft_config.speech.active_model)
        .map(|s| s.display_name)
        .unwrap_or(state.draft_config.speech.active_model.as_str());
      egui::ComboBox::from_label("Active ASR Model")
        .selected_text(active_display)
        .show_ui(ui, |ui| {
          for spec in ModelManager::registry()
            .iter()
            .filter(|s| s.kind.is_asr())
          {
            ui.selectable_value(
              &mut state.draft_config.speech.active_model,
              spec.id.to_string(),
              spec.display_name,
            );
          }
        });

      ui.horizontal(|ui| {
        ui.label("CPU Threads:");
        for threads in 1_u8..=4 {
          ui.selectable_value(
            &mut state.draft_config.speech.asr_threads,
            threads,
            threads.to_string(),
          );
        }
      });

      ui.add(
        egui::Slider::new(&mut state.draft_config.speech.vad_silence_ms, 100..=500)
          .step_by(25.0)
          .text("VAD Silence Pause (ms)"),
      );
      ui.checkbox(
        &mut state.draft_config.speech.hotwords_enabled,
        "Boost script proper nouns & acronyms (hotwords)",
      );
    });

    ui.add_space(12.0);
    kirigami_form_card(ui, "Local Models (~/.local/share/kprompter/models)", |ui| {
      if let Some(progress) = &state.active_download {
        draw_download_progress_bar(ui, progress);
        ui.separator();
      }

      let downloading_any = state.active_download.is_some();
      let registry = ModelManager::registry();
      for (idx, spec) in registry.iter().enumerate() {
        if idx > 0 {
          ui.separator();
        }
        let installed = state.installed_models.contains(spec.id);
        let is_vad_active = spec.kind == ModelKind::Vad && installed;
        let is_asr_active =
          spec.kind.is_asr() && state.draft_config.speech.active_model == spec.id;
        ui.push_id(spec.id, |ui| {
          ui.horizontal_wrapped(|ui| {
            let kind_tag = match (spec.kind, spec.architecture) {
              (ModelKind::Vad, _) => "VAD — Required".to_string(),
              (_, Some(arch)) => format!("{} · {}", arch.label(), speech_language_label(spec.language)),
              (_, None) => speech_language_label(spec.language).to_string(),
            };
            ui.label(
              egui::RichText::new(format!(
                "{} ({kind_tag}, ~{} MB)",
                spec.display_name, spec.approx_size_mb
              ))
              .strong(),
            );
            if is_vad_active {
              ui.colored_label(BREEZE_ACCENT, "[Active — Always On]");
            } else if is_asr_active {
              ui.colored_label(BREEZE_ACCENT, "[Active]");
            }
            if installed {
              ui.colored_label(BREEZE_POSITIVE, "Installed");
            } else {
              ui.colored_label(BREEZE_SUBTEXT, "Not installed");
            }
          });

          ui.horizontal(|ui| {
            if spec.kind.is_asr()
              && !is_asr_active
              && ui.button("Set Active").clicked()
            {
              state.draft_config.speech.active_model = spec.id.to_string();
            }
            if installed {
              if ui.button("Verify").clicked() {
                actions.push(UiAction::VerifyModel(spec.id.to_string()));
              }
              if ui.button("Remove").clicked() {
                actions.push(UiAction::RemoveModel(spec.id.to_string()));
              }
            } else if ui
              .add_enabled(!downloading_any, egui::Button::new("Download"))
              .clicked()
            {
              actions.push(UiAction::DownloadModel(spec.id.to_string()));
            }
          });
        });
      }

      // Display user-configured custom models not already in the built-in registry.
      let mut remove_custom_idx: Option<usize> = None;
      for (idx, custom) in state.draft_config.speech.custom_models.iter().enumerate() {
        if ModelManager::find_spec(&custom.id).is_some() {
          continue;
        }
        ui.separator();
        let installed = state.installed_models.contains(&custom.id);
        let is_active = state.draft_config.speech.active_model == custom.id;
        let arch_label = AsrArchitecture::from_config_str(&custom.architecture)
          .unwrap_or(AsrArchitecture::OnlineTransducer)
          .label();
        let name = if custom.display_name.trim().is_empty() {
          custom.id.as_str()
        } else {
          custom.display_name.as_str()
        };
        ui.push_id(("custom", &custom.id), |ui| {
          ui.horizontal_wrapped(|ui| {
            ui.label(
              egui::RichText::new(format!(
                "{name} ({arch_label} · {} · Custom)",
                speech_language_label(custom.language)
              ))
              .strong(),
            );
            if is_active {
              ui.colored_label(BREEZE_ACCENT, "[Active]");
            }
            if installed {
              ui.colored_label(BREEZE_POSITIVE, "Installed");
            } else {
              ui.colored_label(BREEZE_SUBTEXT, "Not installed");
            }
          });
          ui.horizontal(|ui| {
            if !is_active && ui.button("Set Active").clicked() {
              state.draft_config.speech.active_model = custom.id.clone();
            }
            if installed {
              if ui.button("Verify").clicked() {
                actions.push(UiAction::VerifyModel(custom.id.clone()));
              }
              if ui.button("Remove").clicked() {
                actions.push(UiAction::RemoveModel(custom.id.clone()));
              }
            } else if ui
              .add_enabled(!downloading_any, egui::Button::new("Download"))
              .clicked()
            {
              actions.push(UiAction::DownloadModel(custom.id.clone()));
            }
            if ui.button("Delete Entry").clicked() {
              remove_custom_idx = Some(idx);
            }
          });
        });
      }
      if let Some(idx) = remove_custom_idx {
        let removed = state.draft_config.speech.custom_models.remove(idx);
        state.status_message = Some(format!("Removed custom model entry '{}'", removed.id));
        state.status_message_expires_at = Some(Instant::now() + STATUS_BANNER_TIMEOUT);
      }
    });

    ui.add_space(12.0);
    kirigami_form_card(ui, "Custom Model or URL Override", |ui| {
      ui.label(
        egui::RichText::new(
          "Add any sherpa-onnx model archive or override the HTTPS URL of a built-in model ID.",
        )
        .size(11.5)
        .color(BREEZE_SUBTEXT),
      );
      egui::Grid::new("kprompter_custom_model_grid")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
          ui.label("Model ID:");
          ui.add(
            egui::TextEdit::singleline(&mut state.custom_model_draft.id)
              .hint_text("my-whisper or zipformer-en-int8")
              .desired_width(300.0),
          );
          ui.end_row();

          ui.label("HTTPS URL:");
          ui.add(
            egui::TextEdit::singleline(&mut state.custom_model_draft.url)
              .hint_text("https://.../model.tar.bz2")
              .desired_width(380.0),
          );
          ui.end_row();

          ui.label("Architecture:");
          let mut selected_arch =
            AsrArchitecture::from_config_str(&state.custom_model_draft.architecture)
              .unwrap_or(AsrArchitecture::OnlineTransducer);
          egui::ComboBox::from_id_salt("kprompter_custom_model_arch")
            .selected_text(selected_arch.label())
            .show_ui(ui, |ui| {
              for arch in AsrArchitecture::ALL {
                if ui
                  .selectable_value(&mut selected_arch, arch, arch.label())
                  .changed()
                {
                  state.custom_model_draft.architecture = arch.as_config_str().to_string();
                }
              }
            });
          ui.end_row();

          ui.label("Language:");
          egui::ComboBox::from_id_salt("kprompter_custom_model_lang")
            .selected_text(speech_language_label(state.custom_model_draft.language))
            .show_ui(ui, |ui| {
              for lang in [
                SpeechLanguage::English,
                SpeechLanguage::Spanish,
                SpeechLanguage::Multilingual,
              ] {
                ui.selectable_value(
                  &mut state.custom_model_draft.language,
                  lang,
                  speech_language_label(lang),
                );
              }
            });
          ui.end_row();

          ui.label("SHA-256 (optional):");
          ui.add(
            egui::TextEdit::singleline(&mut state.custom_model_draft.sha256)
              .hint_text("leave blank to skip checksum pin")
              .desired_width(380.0),
          );
          ui.end_row();
        });

      ui.horizontal(|ui| {
        let downloading_any = state.active_download.is_some();
        let save_clicked = ui.button("Save Entry").clicked();
        let save_and_dl = ui
          .add_enabled(!downloading_any, egui::Button::new("Save & Download"))
          .clicked();
        if save_clicked || save_and_dl {
          let id = state.custom_model_draft.id.trim().to_string();
          let url = state.custom_model_draft.url.trim().to_string();
          if id.is_empty() {
            state.status_message = Some("Model ID cannot be empty".to_string());
          } else if let Err(err) = validate_download_url(&url) {
            state.status_message = Some(err.to_string());
          } else {
            let entry = CustomModelConfig {
              id: id.clone(),
              display_name: if state.custom_model_draft.display_name.trim().is_empty() {
                id.clone()
              } else {
                state.custom_model_draft.display_name.trim().to_string()
              },
              url,
              architecture: state.custom_model_draft.architecture.clone(),
              language: state.custom_model_draft.language,
              sha256: state.custom_model_draft.sha256.trim().to_string(),
            };
            if let Some(existing) = state
              .draft_config
              .speech
              .custom_models
              .iter_mut()
              .find(|c| c.id == id)
            {
              *existing = entry;
            } else {
              state.draft_config.speech.custom_models.push(entry);
            }
            state.status_message = Some(format!("Saved custom model '{id}'"));
            if save_and_dl {
              actions.push(UiAction::DownloadModel(id));
            }
          }
          state.status_message_expires_at = Some(Instant::now() + STATUS_BANNER_TIMEOUT);
        }
      });
    });
  });
}

fn draw_download_progress_bar(ui: &mut egui::Ui, progress: &DownloadProgress) {
  let dl_mb = progress.downloaded_bytes as f64 / (1024.0 * 1024.0);
  let stage_label = match progress.stage {
    DownloadStage::Downloading => "Downloading",
    DownloadStage::Verifying => "Verifying SHA-256",
    DownloadStage::Extracting => "Extracting",
    DownloadStage::Completed => "Completed",
  };
  let (frac, mb_text) = match progress.total_bytes {
    Some(total) if total > 0 => {
      let total_mb = total as f64 / (1024.0 * 1024.0);
      let f = (progress.downloaded_bytes as f32 / total as f32).clamp(0.0, 1.0);
      (f, format!("{dl_mb:.1} / {total_mb:.1} MB"))
    }
    _ => (0.0, format!("{dl_mb:.1} MB")),
  };
  ui.label(format!("{stage_label} {}… ({mb_text})", progress.model_id));
  ui.add(egui::ProgressBar::new(frac).text(mb_text));
}

fn speech_language_label(lang: SpeechLanguage) -> &'static str {
  match lang {
    SpeechLanguage::English => "English",
    SpeechLanguage::Spanish => "Spanish",
    SpeechLanguage::Multilingual => "Multilingual",
  }
}

fn draw_webcam_section(ui: &mut egui::Ui, state: &mut SetupUiState, actions: &mut Vec<UiAction>) {
  kirigami_page_scroll(ui, "kprompter_settings_webcam_scroll", |ui| {
    ui.push_id("kprompter_webcam_section", |ui| {
        kirigami_form_card(ui, "Camera Mode & Source (OBS-Safe PipeWire)", |ui| {
          ui.horizontal_wrapped(|ui| {
            ui.label("Mode:");
            ui.radio_value(&mut state.draft_config.webcam.mode, WebcamMode::Off, "Off");
            ui.radio_value(
              &mut state.draft_config.webcam.mode,
              WebcamMode::Underlay,
              "Underlay",
            );
            ui.radio_value(
              &mut state.draft_config.webcam.mode,
              WebcamMode::Pip,
              "Docked PiP",
            );
            ui.radio_value(
              &mut state.draft_config.webcam.mode,
              WebcamMode::Detached,
              "Detached Window",
            );
          });

          let mode_hint = match state.draft_config.webcam.mode {
            WebcamMode::Off => "Camera pipeline is completely stopped (zero CPU/GPU overhead).",
            WebcamMode::Underlay => {
              "Draws the webcam behind your scrolling script with optional dim & blur."
            }
            WebcamMode::Pip => {
              "Docks the camera cleanly beside your script so text automatically reflows without overlap."
            }
            WebcamMode::Detached => {
              "Opens an independent movable 'Kprompter Camera' window you can place anywhere."
            }
          };
          ui.label(
            egui::RichText::new(mode_hint)
              .size(11.5)
              .color(BREEZE_SUBTEXT),
          );

          if let Some(status) = &state.webcam_status {
            breeze_banner(ui, BREEZE_NEUTRAL, |ui| {
              ui.colored_label(BREEZE_NEUTRAL, status);
            });
          }

          ui.separator();
          let selected_cam = match state.draft_config.webcam.source_node.as_deref() {
            None => "Default (Portal / System)".to_string(),
            Some(node) => state
              .video_devices
              .iter()
              .find(|dev| dev.node_name == node)
              .map(|dev| dev.description.clone())
              .unwrap_or_else(|| node.to_string()),
          };

          ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_label("Camera")
              .selected_text(selected_cam)
              .show_ui(ui, |ui| {
                ui.selectable_value(
                  &mut state.draft_config.webcam.source_node,
                  None,
                  "Default (Portal / System)",
                );
                for dev in &state.video_devices {
                  let label = if dev.is_default {
                    format!("{} (Default)", dev.description)
                  } else {
                    dev.description.clone()
                  };
                  ui.selectable_value(
                    &mut state.draft_config.webcam.source_node,
                    Some(dev.node_name.clone()),
                    label,
                  );
                }
              });
            if ui.button("Refresh Cameras").clicked() {
              actions.push(UiAction::RefreshVideoDevices);
            }
          });

          let current_res = (
            state.draft_config.webcam.width,
            state.draft_config.webcam.height,
            state.draft_config.webcam.fps,
          );
          let res_presets: &[(u32, u32, u32, &str)] = &[
            (1280, 720, 30, "1280×720 @ 30 fps (720p30)"),
            (1280, 720, 60, "1280×720 @ 60 fps (720p60)"),
            (1920, 1080, 30, "1920×1080 @ 30 fps (1080p30)"),
            (640, 480, 30, "640×480 @ 30 fps (480p30)"),
          ];
          let current_res_label = res_presets
            .iter()
            .find(|&&(w, h, fps, _)| (w, h, fps) == current_res)
            .map(|&(_, _, _, label)| label.to_string())
            .unwrap_or_else(|| {
              format!(
                "{}×{} @ {} fps",
                current_res.0, current_res.1, current_res.2
              )
            });
          egui::ComboBox::from_label("Resolution")
            .selected_text(current_res_label)
            .show_ui(ui, |ui| {
              for &(w, h, fps, label) in res_presets {
                let selected = current_res == (w, h, fps);
                if ui.selectable_label(selected, label).clicked() {
                  state.draft_config.webcam.width = w;
                  state.draft_config.webcam.height = h;
                  state.draft_config.webcam.fps = fps;
                }
              }
            });

          ui.checkbox(
            &mut state.draft_config.webcam.mirror_self_view,
            "Mirror Self-View (Horizontal)",
          );
        });

        ui.add_space(12.0);
        kirigami_form_card(ui, "Docked PiP Layout", |ui| {
          ui.horizontal(|ui| {
            ui.label("Dock Side:");
            ui.radio_value(
              &mut state.draft_config.webcam.pip_side,
              PipSide::Left,
              "Left of Script",
            );
            ui.radio_value(
              &mut state.draft_config.webcam.pip_side,
              PipSide::Right,
              "Right of Script",
            );
          });
          ui.add(
            egui::Slider::new(&mut state.draft_config.webcam.pip_scale, 0.18..=0.45)
              .step_by(0.02)
              .text("Docked PiP Width"),
          );
          ui.label(
            egui::RichText::new(
              "Docked PiP reserves a dedicated side column so the camera feed never covers your script.",
            )
            .size(11.5)
            .color(BREEZE_SUBTEXT),
          );
        });

        ui.add_space(12.0);
        kirigami_form_card(ui, "Underlay Appearance", |ui| {
          ui.add(
            egui::Slider::new(&mut state.draft_config.webcam.dim_opacity, 0.0..=0.9)
              .step_by(0.05)
              .text("Underlay Dim"),
          );
          ui.add(
            egui::Slider::new(&mut state.draft_config.webcam.blur_strength, 0.0..=1.0)
              .step_by(0.05)
              .text("Underlay Blur"),
          );
        });
      });
  });
}

fn draw_shortcuts_ipc_section(
  ui: &mut egui::Ui,
  state: &mut SetupUiState,
  actions: &mut Vec<UiAction>,
) {
  kirigami_page_scroll(ui, "kprompter_settings_shortcuts_scroll", |ui| {
    ui.push_id("kprompter_shortcuts_ipc_section", |ui| {
        kirigami_form_card(ui, "Global Shortcuts (XDG Desktop Portal)", |ui| {
          ui.checkbox(
            &mut state.draft_config.shortcuts.enabled,
            "Enable Global Shortcuts (XDG Portal)",
          );

          ui.horizontal(|ui| {
            if ui.button("Configure Shortcuts…").clicked() {
              actions.push(UiAction::ConfigureGlobalShortcuts);
            }
          });

          let shortcuts_text =
            state
              .shortcuts_status
              .as_deref()
              .unwrap_or(if state.draft_config.shortcuts.enabled {
                "GlobalShortcuts: Ready"
              } else {
                "GlobalShortcuts: Disabled in configuration"
              });
          ui.label(
            egui::RichText::new(shortcuts_text)
              .size(12.0)
              .color(BREEZE_SUBTEXT),
          );
        });

        ui.add_space(12.0);
        kirigami_form_card(ui, "D-Bus IPC & Remote CLI (kprompter ctl)", |ui| {
          ui.horizontal_wrapped(|ui| {
            let (status_text, status_color) = if state.dbus_available {
              ("D-Bus IPC: Active (org.kprompter.Control)", BREEZE_POSITIVE)
            } else {
              (
                "D-Bus IPC: Unavailable (org.kprompter.Control)",
                BREEZE_NEUTRAL,
              )
            };
            ui.colored_label(status_color, status_text);
          });

          ui.label(
            egui::RichText::new(
              "Bus: Session  •  Name: org.kprompter.Control  •  Path: /org/kprompter/Control",
            )
            .size(11.5)
            .monospace()
            .color(BREEZE_SUBTEXT),
          );
          ui.label(
            egui::RichText::new(
              "Bind any command below in KDE System Settings > Keyboard > Shortcuts, Stream Deck, or foot-pedal scripts:",
            )
            .size(12.0)
            .color(BREEZE_SUBTEXT),
          );

          ui.add_space(4.0);
          let commands = [
            ("kprompter ctl toggle-play", "Play / Pause scrolling"),
            ("kprompter ctl reset", "Restart script with countdown"),
            ("kprompter ctl speed +10", "Increase speed by 10 WPM"),
            ("kprompter ctl speed -10", "Decrease speed by 10 WPM"),
            ("kprompter ctl prev-heading", "Jump to previous Markdown heading"),
            ("kprompter ctl next-heading", "Jump to next Markdown heading"),
            ("kprompter ctl jump-heading 1", "Jump to 1st Markdown heading"),
            ("kprompter ctl toggle-webcam", "Toggle camera On / Off"),
            (
              "kprompter ctl webcam detached",
              "Open detached Camera window",
            ),
            (
              "kprompter ctl load /path/to/script.md",
              "Load Markdown script file",
            ),
            ("kprompter ctl status", "Print live JSON telemetry"),
          ];
          egui::Grid::new("kprompter_ipc_commands_grid")
            .num_columns(3)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
              for (cmd, desc) in commands {
                ui.label(
                  egui::RichText::new(cmd)
                    .size(11.5)
                    .monospace()
                    .color(BREEZE_ACCENT),
                );
                ui.label(egui::RichText::new(desc).size(12.0).color(BREEZE_TEXT));
                if ui.small_button("Copy").clicked() {
                  ui.ctx().copy_text(cmd.to_string());
                  state.status_message = Some(format!("Copied `{cmd}` to clipboard"));
                  state.status_message_expires_at = Some(Instant::now() + STATUS_BANNER_TIMEOUT);
                }
                ui.end_row();
              }
            });
        });

        ui.add_space(12.0);
        kirigami_form_card(ui, "In-App Shortcuts & Compositor Snippets", |ui| {
          draw_shortcuts_grid(ui, "kprompter_in_app_keys_grid");
          ui.add_space(4.0);
          ui.separator();
          ui.add_space(4.0);
          let snippets = [
            (
              "KDE Portal Fix",
              "systemctl --user restart plasma-xdg-desktop-portal-kde xdg-desktop-portal",
            ),
            (
              "Hyprland",
              "bind = CTRL ALT, SPACE, exec, kprompter ctl toggle-play\nbind = CTRL ALT, bracketleft, exec, kprompter ctl prev-heading\nbind = CTRL ALT, bracketright, exec, kprompter ctl next-heading",
            ),
            (
              "Sway",
              "bindsym Ctrl+Mod1+space exec kprompter ctl toggle-play\nbindsym Ctrl+Mod1+bracketleft exec kprompter ctl prev-heading\nbindsym Ctrl+Mod1+bracketright exec kprompter ctl next-heading",
            ),
          ];
          ui.horizontal_wrapped(|ui| {
            for (label, snippet) in snippets {
              if ui.button(format!("Copy {label} Snippet")).clicked() {
                ui.ctx().copy_text(snippet.to_string());
                state.status_message = Some(format!("Copied {label} snippet to clipboard"));
                state.status_message_expires_at = Some(Instant::now() + STATUS_BANNER_TIMEOUT);
              }
            }
          });
        });
      });
  });
}

pub(crate) fn config_meaningfully_changed(a: &AppConfig, b: &AppConfig) -> bool {
  const EPS: f32 = 1e-4;
  a.shell_mode != b.shell_mode
    || a.overlay_interactive_default != b.overlay_interactive_default
    || a.pinned_output != b.pinned_output
    || a.geometry != b.geometry
    || a.theme != b.theme
    || a.text_color != b.text_color
    || a.heading_color != b.heading_color
    || a.subheading_color != b.subheading_color
    || a.bold_color != b.bold_color
    || a.italic_color != b.italic_color
    || a.bold_italic_color != b.bold_italic_color
    || (a.background_opacity - b.background_opacity).abs() > EPS
    || (a.reading_line_ratio - b.reading_line_ratio).abs() > EPS
    || a.frosted_blur != b.frosted_blur
    || a.blockquotes_are_cues != b.blockquotes_are_cues
    || a.mirror_horizontal != b.mirror_horizontal
    || a.mirror_vertical != b.mirror_vertical
    || a.eyeline_guide != b.eyeline_guide
    || a.reading_max_width_px != b.reading_max_width_px
    || a.recent_scripts != b.recent_scripts
    || a.font.family != b.font.family
    || (a.font.base_size_px - b.font.base_size_px).abs() > EPS
    || (a.font.line_height - b.font.line_height).abs() > EPS
    || (a.font.padding_x - b.font.padding_x).abs() > EPS
    || a.playback != b.playback
    || a.audio != b.audio
    || a.speech != b.speech
    || a.webcam.mode != b.webcam.mode
    || a.webcam.source_node != b.webcam.source_node
    || a.webcam.width != b.webcam.width
    || a.webcam.height != b.webcam.height
    || a.webcam.fps != b.webcam.fps
    || a.webcam.mirror_self_view != b.webcam.mirror_self_view
    || (a.webcam.dim_opacity - b.webcam.dim_opacity).abs() > EPS
    || (a.webcam.blur_strength - b.webcam.blur_strength).abs() > EPS
    || a.webcam.pip_side != b.webcam.pip_side
    || (a.webcam.pip_scale - b.webcam.pip_scale).abs() > EPS
    || a.shortcuts != b.shortcuts
}

fn theme_label(preset: ThemePreset) -> &'static str {
  match preset {
    ThemePreset::DarkTranslucent => "Dark Translucent",
    ThemePreset::Light => "Light",
    ThemePreset::ChromaGreen => "Chroma Green",
    ThemePreset::ChromaBlue => "Chroma Blue",
  }
}

/// Opens an XDG Desktop Portal file picker for Markdown scripts and returns the chosen path.
pub fn open_markdown_file_dialog() -> Result<Option<PathBuf>, String> {
  crate::ipc::ensure_portal_app_id_registered();
  let response = crate::render::block_on(async {
    let request = SelectedFiles::open_file()
      .title("Open Markdown Script")
      .accept_label("Open")
      .modal(true)
      .multiple(false)
      .filter(
        FileFilter::new("Markdown scripts")
          .glob("*.md")
          .glob("*.markdown"),
      )
      .send()
      .await
      .map_err(|err| err.to_string())?;
    request.response().map_err(|err| err.to_string())
  })?;

  let Some(uri) = response.uris().first() else {
    return Ok(None);
  };
  let path = file_uri_to_path(uri.as_str())
    .ok_or_else(|| format!("unsupported file URI returned by portal: {}", uri.as_str()))?;
  Ok(Some(path))
}

/// Reads plain UTF-8 text from the Wayland regular clipboard using `wl-clipboard-rs`.
pub fn read_clipboard_text() -> Result<String, String> {
  match get_contents(
    ClipboardType::Regular,
    Seat::Unspecified,
    PasteMimeType::Text,
  ) {
    Ok((mut pipe, _mime)) => {
      let mut text = String::new();
      pipe
        .read_to_string(&mut text)
        .map_err(|err| format!("failed to read clipboard stream: {err}"))?;
      Ok(text)
    }
    Err(wl_clipboard_rs::paste::Error::ClipboardEmpty)
    | Err(wl_clipboard_rs::paste::Error::NoMimeType)
    | Err(wl_clipboard_rs::paste::Error::NoSeats) => Err("Clipboard is empty".to_string()),
    Err(err) => Err(format!("clipboard paste failed: {err}")),
  }
}

/// Copies `text` to the Wayland regular clipboard on a background serving thread.
pub fn copy_clipboard_text(text: String) {
  let opts = CopyOptions::new();
  if let Err(err) = opts.copy(
    CopySource::Bytes(text.into_bytes().into_boxed_slice()),
    CopyMimeType::Text,
  ) {
    tracing::warn!("failed to copy text to Wayland clipboard: {err}");
  }
}

/// Decodes a `file://` URI string into a local filesystem [`PathBuf`].
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
  let rest = uri
    .strip_prefix("file://localhost/")
    .or_else(|| uri.strip_prefix("file:///"))?;
  let path_str = format!("/{rest}");
  let decoded = percent_decode(&path_str)?;
  Some(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> Option<String> {
  let bytes = input.as_bytes();
  let mut out = Vec::with_capacity(bytes.len());
  let mut i = 0;
  while i < bytes.len() {
    if bytes[i] == b'%' && i + 2 < bytes.len() {
      let hi = hex_val(bytes[i + 1]);
      let lo = hex_val(bytes[i + 2]);
      if let (Some(h), Some(l)) = (hi, lo) {
        out.push((h << 4) | l);
        i += 3;
        continue;
      }
    }
    out.push(bytes[i]);
    i += 1;
  }
  String::from_utf8(out).ok()
}

fn hex_val(byte: u8) -> Option<u8> {
  match byte {
    b'0'..=b'9' => Some(byte - b'0'),
    b'a'..=b'f' => Some(byte - b'a' + 10),
    b'A'..=b'F' => Some(byte - b'A' + 10),
    _ => None,
  }
}
