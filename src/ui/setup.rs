use std::collections::HashSet;
use std::io::Read as _;
use std::path::PathBuf;

use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use wl_clipboard_rs::copy::{
  MimeType as CopyMimeType, Options as CopyOptions, Source as CopySource,
};
use wl_clipboard_rs::paste::{ClipboardType, MimeType as PasteMimeType, Seat, get_contents};

use crate::audio::{AudioDeviceInfo, VuLevels};
use crate::config::{AppConfig, PipCorner, ShellMode, SpeechLanguage, ThemePreset, WebcamMode};
use crate::playback::{MAX_WPM, MIN_WPM, PlaybackMode};
use crate::speech::{DownloadProgress, DownloadStage, ModelKind, ModelManager};
use crate::ui::UiAction;
use crate::video::VideoDeviceInfo;
use crate::wayland::OutputInfo;

/// Active tab inside the on-demand `Kprompter Settings` window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
  #[default]
  Script,
  Configuration,
}

/// Mutable UI state for the on-demand `Kprompter Settings` window.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupUiState {
  pub active_tab: SettingsTab,
  pub script_text: String,
  pub script_path: Option<PathBuf>,
  pub script_dirty: bool,
  pub draft_config: AppConfig,
  pub status_message: Option<String>,
  pub playback_mode: PlaybackMode,
  pub audio_sources: Vec<AudioDeviceInfo>,
  pub vu_levels: VuLevels,
  pub installed_models: HashSet<String>,
  pub active_download: Option<DownloadProgress>,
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
      active_tab: SettingsTab::Script,
      script_text,
      script_path,
      script_dirty: false,
      draft_config: config.clone(),
      status_message: None,
      playback_mode: PlaybackMode::ManualWpm,
      audio_sources: Vec::new(),
      vu_levels: VuLevels::default(),
      installed_models: HashSet::new(),
      active_download: None,
      voice_status: None,
      video_devices: Vec::new(),
      webcam_status: None,
      shortcuts_status: None,
      dbus_available: false,
    }
  }
}

/// Draws the on-demand `Kprompter Settings` window contents and returns emitted [`UiAction`]s.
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
        ui.heading("Kprompter Settings");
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

      ui.add_space(4.0);
      ui.horizontal(|ui| {
        ui.selectable_value(&mut state.active_tab, SettingsTab::Script, "Script");
        ui.selectable_value(
          &mut state.active_tab,
          SettingsTab::Configuration,
          "Configuration",
        );
      });
      ui.separator();

      match state.active_tab {
        SettingsTab::Script => draw_script_tab(ui, state, &mut actions),
        SettingsTab::Configuration => draw_configuration_tab(ui, state, outputs, &mut actions),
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

fn draw_script_tab(ui: &mut egui::Ui, state: &mut SetupUiState, actions: &mut Vec<UiAction>) {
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

  ui.add_space(4.0);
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

  ui.add_space(6.0);
  let editor_height = ui.available_height().max(200.0);
  egui::ScrollArea::vertical()
    .id_salt("kprompter_settings_script_scroll")
    .show(ui, |ui| {
      let edit_resp = ui.add_sized(
        egui::vec2(ui.available_width(), editor_height),
        egui::TextEdit::multiline(&mut state.script_text)
          .desired_width(f32::INFINITY)
          .desired_rows(20),
      );
      if edit_resp.changed() {
        state.script_dirty = true;
      }
    });
}

fn draw_configuration_tab(
  ui: &mut egui::Ui,
  state: &mut SetupUiState,
  outputs: &[OutputInfo],
  actions: &mut Vec<UiAction>,
) {
  egui::ScrollArea::vertical()
    .id_salt("kprompter_settings_config_scroll")
    .show(ui, |ui| {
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

        ui.checkbox(
          &mut state.draft_config.frosted_blur,
          "Frosted Blur (KDE Plasma)",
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
            .small()
            .weak(),
          );
        }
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
          &mut state.draft_config.playback.show_progress_eta,
          "Show Progress & ETA",
        );
      });

      ui.add_space(6.0);
      draw_audio_section(ui, state, actions);

      ui.add_space(6.0);
      draw_voice_sync_section(ui, state, actions);

      ui.add_space(6.0);
      draw_webcam_section(ui, state, actions);

      ui.add_space(6.0);
      draw_shortcuts_ipc_section(ui, state, actions);
    });
}

fn draw_audio_section(ui: &mut egui::Ui, state: &mut SetupUiState, actions: &mut Vec<UiAction>) {
  ui.group(|ui| {
    ui.label(egui::RichText::new("Audio (PipeWire)").strong());

    let selected_mic = match state.draft_config.audio.source_node.as_deref() {
      None => "Default (System)".to_string(),
      Some(node) => state
        .audio_sources
        .iter()
        .find(|dev| dev.node_name == node)
        .map(|dev| dev.description.clone())
        .unwrap_or_else(|| node.to_string()),
    };

    ui.horizontal(|ui| {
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

    ui.horizontal(|ui| {
      ui.label("Input Level:");
      draw_vu_meter(ui, state.vu_levels, state.draft_config.audio.muted);
    });
  });
}

fn draw_vu_meter(ui: &mut egui::Ui, levels: VuLevels, muted: bool) {
  let width = ui.available_width().max(120.0);
  let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 14.0), egui::Sense::hover());
  let painter = ui.painter();

  painter.rect_filled(
    rect,
    egui::CornerRadius::same(4),
    egui::Color32::from_rgb(24, 28, 36),
  );
  painter.rect_stroke(
    rect,
    egui::CornerRadius::same(4),
    egui::Stroke::new(1.0, egui::Color32::from_rgb(60, 68, 82)),
    egui::StrokeKind::Inside,
  );

  if muted {
    return;
  }

  let rms_norm = amplitude_to_meter(levels.rms);
  let peak_norm = amplitude_to_meter(levels.peak);
  let inner = rect.shrink(2.0);
  if inner.width() <= 0.0 || inner.height() <= 0.0 {
    return;
  }

  let segments = [
    (0.0_f32, 0.65_f32, egui::Color32::from_rgb(34, 197, 94)),
    (0.65_f32, 0.85_f32, egui::Color32::from_rgb(250, 204, 21)),
    (0.85_f32, 1.0_f32, egui::Color32::from_rgb(239, 68, 68)),
  ];
  for (start, end, color) in segments {
    if rms_norm <= start {
      break;
    }
    let seg_end = rms_norm.min(end);
    let x0 = inner.min.x + inner.width() * start;
    let x1 = inner.min.x + inner.width() * seg_end;
    if x1 > x0 {
      let seg_rect =
        egui::Rect::from_min_max(egui::pos2(x0, inner.min.y), egui::pos2(x1, inner.max.y));
      painter.rect_filled(seg_rect, egui::CornerRadius::same(2), color);
    }
  }

  if peak_norm > 0.01 {
    let peak_x = (inner.min.x + inner.width() * peak_norm).clamp(inner.min.x, inner.max.x - 1.5);
    let peak_rect = egui::Rect::from_min_max(
      egui::pos2(peak_x, inner.min.y),
      egui::pos2((peak_x + 2.0).min(inner.max.x), inner.max.y),
    );
    let peak_color = if peak_norm >= 0.85 {
      egui::Color32::from_rgb(248, 113, 113)
    } else if peak_norm >= 0.65 {
      egui::Color32::from_rgb(253, 224, 71)
    } else {
      egui::Color32::from_rgb(134, 239, 172)
    };
    painter.rect_filled(peak_rect, egui::CornerRadius::ZERO, peak_color);
  }
}

fn amplitude_to_meter(amp: f32) -> f32 {
  if !amp.is_finite() || amp <= 1e-4 {
    return 0.0;
  }
  let db = 20.0 * amp.clamp(1e-4, 1.0).log10();
  ((db + 54.0) / 54.0).clamp(0.0, 1.0)
}

fn draw_voice_sync_section(
  ui: &mut egui::Ui,
  state: &mut SetupUiState,
  actions: &mut Vec<UiAction>,
) {
  ui.group(|ui| {
    ui.label(egui::RichText::new("Voice Sync & ASR Models").strong());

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
      egui::Frame::NONE
        .fill(egui::Color32::from_rgba_unmultiplied(245, 158, 11, 28))
        .stroke(egui::Stroke::new(
          1.0,
          egui::Color32::from_rgb(245, 158, 11),
        ))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
          ui.horizontal_wrapped(|ui| {
            ui.colored_label(egui::Color32::from_rgb(253, 224, 71), status);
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
      ui.label(egui::RichText::new("Silero VAD v5").strong());
      if vad_installed {
        ui.colored_label(
          egui::Color32::from_rgb(74, 222, 128),
          "[Active — Always On]",
        );
      } else {
        ui.colored_label(
          egui::Color32::from_rgb(253, 224, 71),
          "[Required — Not installed]",
        );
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
          .filter(|s| s.kind == ModelKind::StreamingAsr)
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

    if let Some(progress) = &state.active_download {
      draw_download_progress_bar(ui, progress);
    }

    ui.separator();
    ui.label(egui::RichText::new("Local Models (~/.local/share/kprompter/models)").small());

    let downloading_any = state.active_download.is_some();
    for spec in ModelManager::registry() {
      let installed = state.installed_models.contains(spec.id);
      let is_vad_active = spec.kind == ModelKind::Vad && installed;
      let is_asr_active =
        spec.kind == ModelKind::StreamingAsr && state.draft_config.speech.active_model == spec.id;
      ui.push_id(spec.id, |ui| {
        ui.horizontal_wrapped(|ui| {
          let kind_tag = match spec.kind {
            ModelKind::Vad => "VAD — Required",
            ModelKind::StreamingAsr => speech_language_label(spec.language),
          };
          ui.label(
            egui::RichText::new(format!(
              "{} ({kind_tag}, ~{} MB)",
              spec.display_name, spec.approx_size_mb
            ))
            .strong(),
          );
          if is_vad_active {
            ui.colored_label(
              egui::Color32::from_rgb(130, 210, 255),
              "[Active — Always On]",
            );
          } else if is_asr_active {
            ui.colored_label(egui::Color32::from_rgb(130, 210, 255), "[Active]");
          }
          if installed {
            ui.colored_label(egui::Color32::from_rgb(74, 222, 128), "Installed");
          } else {
            ui.colored_label(egui::Color32::from_rgb(148, 163, 184), "Not installed");
          }
        });

        ui.horizontal(|ui| {
          if spec.kind == ModelKind::StreamingAsr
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
  ui.group(|ui| {
    ui.push_id("kprompter_webcam_section", |ui| {
      ui.label(egui::RichText::new("Webcam (OBS-Safe PipeWire)").strong());

      ui.horizontal(|ui| {
        ui.label("Mode:");
        ui.radio_value(&mut state.draft_config.webcam.mode, WebcamMode::Off, "Off");
        ui.radio_value(
          &mut state.draft_config.webcam.mode,
          WebcamMode::Underlay,
          "Underlay",
        );
        ui.radio_value(&mut state.draft_config.webcam.mode, WebcamMode::Pip, "PiP");
      });

      if let Some(status) = &state.webcam_status {
        egui::Frame::NONE
          .fill(egui::Color32::from_rgba_unmultiplied(245, 158, 11, 28))
          .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgb(245, 158, 11),
          ))
          .corner_radius(egui::CornerRadius::same(6))
          .inner_margin(egui::Margin::symmetric(8, 6))
          .show(ui, |ui| {
            ui.colored_label(egui::Color32::from_rgb(253, 224, 71), status);
          });
      }

      let selected_cam = match state.draft_config.webcam.source_node.as_deref() {
        None => "Default (Portal / System)".to_string(),
        Some(node) => state
          .video_devices
          .iter()
          .find(|dev| dev.node_name == node)
          .map(|dev| dev.description.clone())
          .unwrap_or_else(|| node.to_string()),
      };

      ui.horizontal(|ui| {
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

      egui::ComboBox::from_label("PiP Corner")
        .selected_text(pip_corner_label(state.draft_config.webcam.pip_corner))
        .show_ui(ui, |ui| {
          for corner in [
            PipCorner::TopLeft,
            PipCorner::TopRight,
            PipCorner::BottomLeft,
            PipCorner::BottomRight,
          ] {
            ui.selectable_value(
              &mut state.draft_config.webcam.pip_corner,
              corner,
              pip_corner_label(corner),
            );
          }
        });
      ui.add(
        egui::Slider::new(&mut state.draft_config.webcam.pip_scale, 0.16..=0.60)
          .step_by(0.02)
          .text("PiP Scale"),
      );
    });
  });
}

fn pip_corner_label(corner: PipCorner) -> &'static str {
  match corner {
    PipCorner::TopLeft => "Top Left",
    PipCorner::TopRight => "Top Right",
    PipCorner::BottomLeft => "Bottom Left",
    PipCorner::BottomRight => "Bottom Right",
  }
}

fn draw_shortcuts_ipc_section(
  ui: &mut egui::Ui,
  state: &mut SetupUiState,
  actions: &mut Vec<UiAction>,
) {
  ui.group(|ui| {
    ui.push_id("kprompter_shortcuts_ipc_section", |ui| {
      ui.label(egui::RichText::new("Global Shortcuts & IPC").strong());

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
      ui.label(egui::RichText::new(shortcuts_text).small());

      let dbus_text = if state.dbus_available {
        "D-Bus IPC: Active (org.kprompter.Control)"
      } else {
        "D-Bus IPC: Unavailable (org.kprompter.Control)"
      };
      ui.label(egui::RichText::new(dbus_text).small());
      ui.label(
        egui::RichText::new(
          "CLI: kprompter ctl <play|pause|toggle-play|reset|toggle-webcam|status>",
        )
        .small()
        .weak(),
      );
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
    || a.webcam.pip_corner != b.webcam.pip_corner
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
