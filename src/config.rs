use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Wayland shell mode used to host the teleprompter overlay surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellMode {
  #[default]
  LayerShell,
  XdgToplevel,
}

/// Visual color theme preset for the teleprompter overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
  #[default]
  DarkTranslucent,
  Light,
  ChromaGreen,
  ChromaBlue,
}

/// Logical pixel geometry and positioning margins for the overlay window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayGeometry {
  pub width: u32,
  pub height: u32,
  pub top_margin: i32,
  pub horizontal_offset: i32,
}

impl Default for OverlayGeometry {
  fn default() -> Self {
    Self {
      width: 820,
      height: 300,
      top_margin: 8,
      horizontal_offset: 0,
    }
  }
}

/// Typography configuration for Markdown script rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontConfig {
  pub family: String,
  pub base_size_px: f32,
  pub line_height: f32,
  pub padding_x: f32,
}

impl Default for FontConfig {
  fn default() -> Self {
    Self {
      family: "Sans".to_string(),
      base_size_px: 34.0,
      line_height: 1.45,
      padding_x: 32.0,
    }
  }
}

/// Playback speed, countdown, and progress readout configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
  pub manual_wpm: u16,
  pub countdown_enabled: bool,
  pub countdown_after_pause: bool,
  pub countdown_seconds: u8,
  pub countdown_flash: bool,
  pub show_progress_eta: bool,
}

impl Default for PlaybackConfig {
  fn default() -> Self {
    Self {
      manual_wpm: 140,
      countdown_enabled: true,
      countdown_after_pause: false,
      countdown_seconds: 3,
      countdown_flash: true,
      show_progress_eta: true,
    }
  }
}

/// PipeWire / microphone audio input configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
  pub source_node: Option<String>,
  pub muted: bool,
}

/// Language mode for spoken-form text normalization and ASR model matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechLanguage {
  #[default]
  English,
  Spanish,
  Multilingual,
}

/// User-defined ASR model entry or URL override for a built-in model ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomModelConfig {
  pub id: String,
  pub display_name: String,
  pub url: String,
  pub architecture: String,
  pub language: SpeechLanguage,
  pub sha256: String,
}

impl Default for CustomModelConfig {
  fn default() -> Self {
    Self {
      id: String::new(),
      display_name: String::new(),
      url: String::new(),
      architecture: "online_transducer".to_string(),
      language: SpeechLanguage::English,
      sha256: String::new(),
    }
  }
}

/// Real-time speech recognition, VAD, and hotword biasing configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpeechConfig {
  pub active_model: String,
  pub language: SpeechLanguage,
  pub asr_threads: u8,
  pub vad_silence_ms: u16,
  pub hotwords_enabled: bool,
  pub custom_models: Vec<CustomModelConfig>,
}

impl Default for SpeechConfig {
  fn default() -> Self {
    Self {
      active_model: "zipformer-en-int8".to_string(),
      language: SpeechLanguage::English,
      asr_threads: 2,
      vad_silence_ms: 300,
      hotwords_enabled: true,
      custom_models: Vec::new(),
    }
  }
}

/// Webcam background, docked Picture-in-Picture, or standalone window mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebcamMode {
  #[default]
  Off,
  Underlay,
  Pip,
  Detached,
}

/// Horizontal side where the non-blocking docked Picture-in-Picture webcam panel sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipSide {
  Left,
  #[default]
  Right,
}

/// PipeWire / portal webcam capture and rendering configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebcamConfig {
  pub mode: WebcamMode,
  pub source_node: Option<String>,
  pub width: u32,
  pub height: u32,
  pub fps: u32,
  pub mirror_self_view: bool,
  pub dim_opacity: f32,
  pub blur_strength: f32,
  pub pip_side: PipSide,
  pub pip_scale: f32,
}

impl Default for WebcamConfig {
  fn default() -> Self {
    Self {
      mode: WebcamMode::Off,
      source_node: None,
      width: 1280,
      height: 720,
      fps: 30,
      mirror_self_view: true,
      dim_opacity: 0.40,
      blur_strength: 0.25,
      pip_side: PipSide::Right,
      pip_scale: 0.30,
    }
  }
}

/// Wayland GlobalShortcuts portal integration configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShortcutsConfig {
  pub enabled: bool,
}

impl Default for ShortcutsConfig {
  fn default() -> Self {
    Self { enabled: true }
  }
}

/// Result of loading configuration, preserving defaults alongside any non-fatal warning.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigLoadResult {
  pub config: AppConfig,
  pub warning: Option<String>,
}

/// Persistent XDG TOML configuration for Kprompter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
  pub shell_mode: ShellMode,
  pub overlay_interactive_default: bool,
  pub pinned_output: Option<String>,
  pub geometry: OverlayGeometry,
  pub theme: ThemePreset,
  pub text_color: Option<[u8; 3]>,
  pub heading_color: Option<[u8; 3]>,
  pub subheading_color: Option<[u8; 3]>,
  pub bold_color: Option<[u8; 3]>,
  pub italic_color: Option<[u8; 3]>,
  pub bold_italic_color: Option<[u8; 3]>,
  pub background_opacity: f32,
  pub reading_line_ratio: f32,
  pub frosted_blur: bool,
  pub blockquotes_are_cues: bool,
  pub mirror_horizontal: bool,
  pub mirror_vertical: bool,
  pub eyeline_guide: bool,
  pub reading_max_width_px: u32,
  pub recent_scripts: Vec<PathBuf>,
  pub font: FontConfig,
  pub playback: PlaybackConfig,
  pub audio: AudioConfig,
  pub speech: SpeechConfig,
  pub webcam: WebcamConfig,
  pub shortcuts: ShortcutsConfig,
}

impl Default for AppConfig {
  fn default() -> Self {
    Self {
      shell_mode: ShellMode::default(),
      overlay_interactive_default: true,
      pinned_output: None,
      geometry: OverlayGeometry::default(),
      theme: ThemePreset::default(),
      text_color: None,
      heading_color: None,
      subheading_color: None,
      bold_color: None,
      italic_color: None,
      bold_italic_color: None,
      background_opacity: 0.80,
      reading_line_ratio: 0.28,
      frosted_blur: true,
      blockquotes_are_cues: false,
      mirror_horizontal: false,
      mirror_vertical: false,
      eyeline_guide: false,
      reading_max_width_px: 0,
      recent_scripts: Vec::new(),
      font: FontConfig::default(),
      playback: PlaybackConfig::default(),
      audio: AudioConfig::default(),
      speech: SpeechConfig::default(),
      webcam: WebcamConfig::default(),
      shortcuts: ShortcutsConfig::default(),
    }
  }
}

impl AppConfig {
  /// Records `path` as the most recently opened script, deduplicating and capping to 8 entries.
  pub fn push_recent_script(&mut self, path: PathBuf) {
    self.recent_scripts.retain(|p| p != &path);
    self.recent_scripts.insert(0, path);
    self.recent_scripts.truncate(8);
  }

  /// Returns the XDG-compliant configuration file path (`~/.config/kprompter/config.toml`).
  pub fn default_path() -> PathBuf {
    directories::BaseDirs::new()
      .map(|dirs| dirs.config_dir().join("kprompter").join("config.toml"))
      .unwrap_or_else(|| PathBuf::from(".config/kprompter/config.toml"))
  }

  /// Returns the XDG-compliant speech model directory (`~/.local/share/kprompter/models`).
  pub fn models_dir() -> PathBuf {
    directories::BaseDirs::new()
      .map(|dirs| dirs.data_local_dir().join("kprompter").join("models"))
      .unwrap_or_else(|| PathBuf::from(".local/share/kprompter/models"))
  }

  /// Parses configuration from a TOML string, falling back to defaults with a warning on error.
  pub fn load_from_str(raw: &str) -> ConfigLoadResult {
    match toml::from_str::<Self>(raw) {
      Ok(config) => ConfigLoadResult {
        config,
        warning: None,
      },
      Err(err) => ConfigLoadResult {
        config: Self::default(),
        warning: Some(format!("Invalid configuration TOML, using defaults: {err}")),
      },
    }
  }

  /// Loads configuration from disk or returns defaults; missing files do not emit a warning.
  pub fn load_or_default(path: &Path) -> ConfigLoadResult {
    match std::fs::read_to_string(path) {
      Ok(raw) => Self::load_from_str(&raw),
      Err(err) if err.kind() == std::io::ErrorKind::NotFound => ConfigLoadResult {
        config: Self::default(),
        warning: None,
      },
      Err(err) => ConfigLoadResult {
        config: Self::default(),
        warning: Some(format!(
          "Failed to read config at {}, using defaults: {err}",
          path.display()
        )),
      },
    }
  }

  /// Persists the configuration as pretty-printed TOML, creating parent directories if needed.
  pub fn save(&self, path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
      && !parent.as_os_str().is_empty()
    {
      std::fs::create_dir_all(parent)?;
    }

    let encoded = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
    let tmp_name = format!(
      ".{}.tmp.{}",
      path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml"),
      std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    if let Err(err) = std::fs::write(&tmp_path, encoded) {
      let _ = std::fs::remove_file(&tmp_path);
      return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
      let _ = std::fs::remove_file(&tmp_path);
      return Err(err);
    }
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn push_recent_script_deduplicates_and_caps_at_eight() {
    let mut cfg = AppConfig::default();
    for i in 0..10 {
      cfg.push_recent_script(PathBuf::from(format!("/tmp/script-{i}.md")));
    }
    assert_eq!(cfg.recent_scripts.len(), 8);
    assert_eq!(cfg.recent_scripts[0], PathBuf::from("/tmp/script-9.md"));
    cfg.push_recent_script(PathBuf::from("/tmp/script-5.md"));
    assert_eq!(cfg.recent_scripts.len(), 8);
    assert_eq!(cfg.recent_scripts[0], PathBuf::from("/tmp/script-5.md"));
    assert_eq!(
      cfg
        .recent_scripts
        .iter()
        .filter(|p| **p == Path::new("/tmp/script-5.md"))
        .count(),
      1
    );
  }
}
