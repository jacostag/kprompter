use std::io::Read as _;
use std::path::PathBuf;

use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use wl_clipboard_rs::copy::{
  MimeType as CopyMimeType, Options as CopyOptions, Source as CopySource,
};
use wl_clipboard_rs::paste::{ClipboardType, MimeType as PasteMimeType, Seat, get_contents};

use crate::config::{AppConfig, ShellMode, ThemePreset};
use crate::playback::{MAX_WPM, MIN_WPM};
use crate::ui::UiAction;
use crate::wayland::OutputInfo;

/// Mutable UI state for the on-demand `Kprompter Setup` window.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupUiState {
  pub script_text: String,
  pub script_path: Option<PathBuf>,
  pub script_dirty: bool,
  pub draft_config: AppConfig,
  pub status_message: Option<String>,
}

impl SetupUiState {
  /// Builds an initial [`SetupUiState`] snapshot from active runtime configuration and script buffer.
  pub fn from_app(config: &AppConfig, script_text: String, script_path: Option<PathBuf>) -> Self {
    Self {
      script_text,
      script_path,
      script_dirty: false,
      draft_config: config.clone(),
      status_message: None,
    }
  }
}

/// Draws the on-demand `Kprompter Setup` window contents and returns emitted [`UiAction`]s.
pub fn draw_setup_ui(
  egui_ctx: &egui::Context,
  state: &mut SetupUiState,
  outputs: &[OutputInfo],
) -> Vec<UiAction> {
  let mut actions = Vec::new();
  egui_ctx.set_visuals(egui::Visuals::dark());

  let before_cfg = state.draft_config.clone();

  egui_ctx.root_ui(|ui| {
    egui::CentralPanel::default().show(ui, |ui| {
      ui.horizontal(|ui| {
        ui.heading("Kprompter Setup");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
          if ui.button("Quit").clicked() {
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

      if let Some(status) = &state.status_message {
        ui.colored_label(egui::Color32::from_rgb(130, 210, 255), status);
      }

      ui.separator();

      egui::ScrollArea::vertical()
        .id_salt("kprompter_setup_scroll")
        .show(ui, |ui| {
          ui.group(|ui| {
            ui.label(egui::RichText::new("Script").strong());
            let path_label = state
              .script_path
              .as_ref()
              .map(|p| p.display().to_string())
              .unwrap_or_else(|| "Buffer (no backing file)".to_string());
            ui.horizontal_wrapped(|ui| {
              ui.label(format!("Source: {path_label}"));
              if state.script_dirty {
                ui.colored_label(egui::Color32::from_rgb(255, 209, 102), "(unsaved)");
              }
            });

            ui.horizontal(|ui| {
              if ui.button("Open .md…").clicked() {
                actions.push(UiAction::OpenFileDialog);
              }
              if ui.button("Paste from Clipboard").clicked() {
                actions.push(UiAction::PasteFromClipboard);
              }
              if ui.button("Apply").clicked() {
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
            });

            let edit_resp = ui.add(
              egui::TextEdit::multiline(&mut state.script_text)
                .desired_width(f32::INFINITY)
                .desired_rows(7),
            );
            if edit_resp.changed() {
              state.script_dirty = true;
            }
          });

          ui.add_space(6.0);

          ui.group(|ui| {
            ui.label(egui::RichText::new("Overlay Window & Monitor").strong());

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

            ui.horizontal(|ui| {
              ui.label("Shell Mode:");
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

            ui.horizontal(|ui| {
              ui.checkbox(
                &mut state.draft_config.overlay_interactive_default,
                "Start interactive on launch",
              );
              if ui.button("Toggle Click-Through").clicked() {
                actions.push(UiAction::ToggleClickThrough);
              }
            });
          });

          ui.add_space(6.0);

          ui.group(|ui| {
            ui.label(egui::RichText::new("Appearance & Typography").strong());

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
              egui::Slider::new(&mut state.draft_config.background_opacity, 0.1..=1.0)
                .step_by(0.02)
                .text("Background Opacity"),
            );
            ui.add(
              egui::Slider::new(&mut state.draft_config.reading_line_ratio, 0.1..=0.8)
                .step_by(0.02)
                .text("Reading Line"),
            );

            ui.horizontal_wrapped(|ui| {
              ui.checkbox(
                &mut state.draft_config.blockquotes_are_cues,
                "Blockquotes as cues",
              );
              ui.checkbox(&mut state.draft_config.mirror_horizontal, "Mirror H");
              ui.checkbox(&mut state.draft_config.mirror_vertical, "Mirror V");
            });
          });

          ui.add_space(6.0);

          ui.group(|ui| {
            ui.label(egui::RichText::new("Playback & Countdown").strong());

            ui.add(
              egui::Slider::new(
                &mut state.draft_config.playback.manual_wpm,
                MIN_WPM..=MAX_WPM,
              )
              .text("Manual Speed (WPM)"),
            );
            ui.checkbox(
              &mut state.draft_config.playback.countdown_enabled,
              "Enable Countdown",
            );
            ui.add_enabled(
              state.draft_config.playback.countdown_enabled,
              egui::Slider::new(&mut state.draft_config.playback.countdown_seconds, 1..=10)
                .text("Countdown Seconds"),
            );
            ui.checkbox(
              &mut state.draft_config.playback.show_progress_eta,
              "Show Progress & ETA",
            );
          });
        });
    });
  });

  if config_meaningfully_changed(&before_cfg, &state.draft_config) {
    actions.push(UiAction::UpdateConfig(state.draft_config.clone()));
  } else {
    state.draft_config = before_cfg;
  }

  actions
}

fn config_meaningfully_changed(a: &AppConfig, b: &AppConfig) -> bool {
  const EPS: f32 = 1e-4;
  a.shell_mode != b.shell_mode
    || a.overlay_interactive_default != b.overlay_interactive_default
    || a.pinned_output != b.pinned_output
    || a.geometry != b.geometry
    || a.theme != b.theme
    || (a.background_opacity - b.background_opacity).abs() > EPS
    || (a.reading_line_ratio - b.reading_line_ratio).abs() > EPS
    || a.frosted_blur != b.frosted_blur
    || a.blockquotes_are_cues != b.blockquotes_are_cues
    || a.mirror_horizontal != b.mirror_horizontal
    || a.mirror_vertical != b.mirror_vertical
    || a.font.family != b.font.family
    || (a.font.base_size_px - b.font.base_size_px).abs() > EPS
    || (a.font.line_height - b.font.line_height).abs() > EPS
    || (a.font.padding_x - b.font.padding_x).abs() > EPS
    || a.playback != b.playback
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
