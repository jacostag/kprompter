use std::io::Read;
use std::path::PathBuf;

use clap::builder::{PossibleValuesParser, TypedValueParser as _};
use clap::{Parser, Subcommand};

use crate::config::{AppConfig, ShellMode, WebcamMode};

/// Resolved initial script input source from CLI arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptSource {
  None,
  File(PathBuf),
  Stdin,
}

/// Top-level CLI subcommands for `kprompter`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CliCommand {
  /// List, download, verify, or remove local speech recognition and VAD models
  #[command(subcommand)]
  Models(ModelsSubcommand),
  /// Send a live control command to a running Kprompter instance over D-Bus
  #[command(subcommand)]
  Ctl(CtlSubcommand),
}

/// Subcommands under `kprompter ctl`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum CtlSubcommand {
  /// Start or resume teleprompter playback
  Play,
  /// Pause teleprompter playback
  Pause,
  /// Toggle between playing and paused states
  TogglePlay,
  /// Reset scroll position to the top of the script
  Reset,
  /// Toggle overlay pointer click-through mode
  ToggleClickthrough,
  /// Toggle overlay surface visibility
  ToggleOverlay,
  /// Toggle webcam feed visibility/mode
  ToggleWebcam,
  /// Set the active webcam mode (off, underlay, or pip)
  Webcam {
    #[arg(value_name = "MODE", value_parser = webcam_mode_parser())]
    mode: WebcamMode,
  },
  /// Adjust manual scroll speed by a signed WPM delta (e.g. `15` or `-15`)
  Speed {
    #[arg(allow_hyphen_values = true)]
    delta: i16,
  },
  /// Jump to a 1-based Markdown heading index
  JumpHeading { index: usize },
  /// Jump to the next Markdown heading
  NextHeading,
  /// Jump to the previous Markdown heading
  PrevHeading,
  /// Load a Markdown script file into the running instance
  Load { path: PathBuf },
  /// Print the current runtime status as JSON or key/value summary
  Status,
}

/// Subcommands under `kprompter models`.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ModelsSubcommand {
  /// List available models and their installation status
  List,
  /// Download and verify a model by identifier
  Download {
    /// Model identifier (e.g. `zipformer-en-int8` or a custom ID)
    model_id: String,
    /// Optional HTTPS download URL override (or URL for a custom model ID)
    #[arg(long)]
    url: Option<String>,
    /// Optional ASR architecture (`online_transducer`, `offline_transducer`, `offline_whisper`, `offline_moonshine`)
    #[arg(long)]
    arch: Option<String>,
    /// Optional expected SHA-256 hex checksum
    #[arg(long)]
    sha256: Option<String>,
  },
  /// Verify SHA-256 checksums for one or all installed models
  Verify {
    /// Optional model identifier; verifies all installed models if omitted
    model_id: Option<String>,
  },
  /// Remove an installed model from the local cache
  Remove {
    /// Model identifier to remove
    model_id: String,
  },
}

/// Command-line flags and script source options for `kprompter`.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
  name = "kprompter",
  version,
  about = "Native Wayland voice-synced teleprompter",
  subcommand_precedence_over_arg = true
)]
pub struct CliArgs {
  /// Optional Markdown script path, or '-' to read from stdin
  #[arg(value_name = "SCRIPT")]
  pub script: Option<String>,

  /// Open the Settings window on launch
  #[arg(long = "settings", alias = "setup")]
  pub setup: bool,

  /// Override the Wayland overlay shell mode (layer or toplevel)
  #[arg(long, value_name = "SHELL", value_parser = shell_mode_parser())]
  pub shell: Option<ShellMode>,

  /// Override manual WPM scroll speed
  #[arg(long, value_name = "WPM")]
  pub wpm: Option<u16>,

  /// Start in Voice Sync mode on launch when a speech model is installed
  #[arg(long)]
  pub voice: bool,

  /// Override the webcam mode (off, underlay, pip, or detached)
  #[arg(long, value_name = "MODE", value_parser = webcam_mode_parser())]
  pub webcam: Option<WebcamMode>,

  /// Optional management subcommand
  #[command(subcommand)]
  pub command: Option<CliCommand>,
}

fn shell_mode_parser() -> impl clap::builder::TypedValueParser<Value = ShellMode> {
  PossibleValuesParser::new(["layer", "toplevel"]).map(|value| match value.as_str() {
    "layer" => ShellMode::LayerShell,
    "toplevel" => ShellMode::XdgToplevel,
    _ => unreachable!("clap PossibleValuesParser restricts values"),
  })
}

fn webcam_mode_parser() -> impl clap::builder::TypedValueParser<Value = WebcamMode> {
  PossibleValuesParser::new(["off", "underlay", "pip", "detached"]).map(|value| {
    match value.as_str() {
      "off" => WebcamMode::Off,
      "underlay" => WebcamMode::Underlay,
      "pip" => WebcamMode::Pip,
      "detached" => WebcamMode::Detached,
      _ => unreachable!("clap PossibleValuesParser restricts values"),
    }
  })
}

impl CliArgs {
  /// Determines whether the initial script comes from a file, stdin (`-`), or nowhere.
  pub fn script_source(&self) -> ScriptSource {
    match self.script.as_deref() {
      None => ScriptSource::None,
      Some("-") => ScriptSource::Stdin,
      Some(path) => ScriptSource::File(PathBuf::from(path)),
    }
  }

  /// Applies CLI flag overrides onto a loaded `AppConfig`.
  pub fn apply_overrides(&self, config: &mut AppConfig) {
    if let Some(shell) = self.shell {
      config.shell_mode = shell;
    }
    if let Some(wpm) = self.wpm {
      config.playback.manual_wpm = wpm.clamp(40, 320);
    }
    if let Some(webcam) = self.webcam {
      config.webcam.mode = webcam;
    }
  }
}

/// Errors produced while reading a script from stdin.
#[derive(Debug, thiserror::Error)]
pub enum ScriptInputError {
  #[error("failed to read script from stdin: {0}")]
  Io(#[from] std::io::Error),
  #[error("stdin script is not valid UTF-8: {0}")]
  InvalidUtf8(#[from] std::string::FromUtf8Error),
  #[error("stdin script is empty")]
  Empty,
}

/// Reads a UTF-8 Markdown script from `reader`, failing cleanly on empty or invalid UTF-8 input.
pub fn read_stdin_script(mut reader: impl Read) -> Result<String, ScriptInputError> {
  let mut bytes = Vec::new();
  reader.read_to_end(&mut bytes)?;
  let text = String::from_utf8(bytes)?;
  if text.trim().is_empty() {
    return Err(ScriptInputError::Empty);
  }
  Ok(text)
}

#[cfg(test)]
mod tests {
  use std::io::{self, Cursor, Read};

  use super::*;

  struct FailingReader;

  impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
      Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
    }
  }

  #[test]
  fn cli_parses_defaults_and_overrides() {
    let args = CliArgs::try_parse_from([
      "kprompter",
      "notes.md",
      "--setup",
      "--shell",
      "toplevel",
      "--wpm",
      "185",
    ])
    .unwrap();
    assert_eq!(args.script_source(), ScriptSource::File("notes.md".into()));
    assert!(args.setup);
    assert_eq!(args.shell, Some(ShellMode::XdgToplevel));
    assert_eq!(args.wpm, Some(185));

    let mut cfg = AppConfig::default();
    args.apply_overrides(&mut cfg);
    assert_eq!(cfg.shell_mode, ShellMode::XdgToplevel);
    assert_eq!(cfg.playback.manual_wpm, 185);
  }

  #[test]
  fn cli_clamps_out_of_range_wpm_override() {
    let low = CliArgs::try_parse_from(["kprompter", "--wpm", "10"]).unwrap();
    let mut cfg = AppConfig::default();
    low.apply_overrides(&mut cfg);
    assert_eq!(cfg.playback.manual_wpm, 40);

    let high = CliArgs::try_parse_from(["kprompter", "--wpm", "900"]).unwrap();
    high.apply_overrides(&mut cfg);
    assert_eq!(cfg.playback.manual_wpm, 320);
  }

  #[test]
  fn cli_recognizes_stdin_and_rejects_invalid_shell() {
    let stdin_args = CliArgs::try_parse_from(["kprompter", "-", "--shell", "layer"]).unwrap();
    assert_eq!(stdin_args.script_source(), ScriptSource::Stdin);
    assert_eq!(stdin_args.shell, Some(ShellMode::LayerShell));

    let none_args = CliArgs::try_parse_from(["kprompter"]).unwrap();
    assert_eq!(none_args.script_source(), ScriptSource::None);

    assert!(CliArgs::try_parse_from(["kprompter", "--shell", "x11"]).is_err());
  }

  #[test]
  fn read_stdin_script_handles_valid_utf8() {
    let content = "# Episode 1\nWelcome listeners.\n";
    let result = read_stdin_script(Cursor::new(content.as_bytes())).unwrap();
    assert_eq!(result, content);
  }

  #[test]
  fn read_stdin_script_rejects_empty_and_whitespace() {
    assert!(matches!(
      read_stdin_script(Cursor::new(b"")),
      Err(ScriptInputError::Empty)
    ));
    assert!(matches!(
      read_stdin_script(Cursor::new(b"  \n\t\r\n")),
      Err(ScriptInputError::Empty)
    ));
  }

  #[test]
  fn read_stdin_script_rejects_invalid_utf8() {
    let err = read_stdin_script(Cursor::new(&[0xff_u8, 0xfe, 0x80])).unwrap_err();
    assert!(matches!(err, ScriptInputError::InvalidUtf8(_)));
  }

  #[test]
  fn read_stdin_script_propagates_io_errors() {
    let err = read_stdin_script(FailingReader).unwrap_err();
    assert!(matches!(err, ScriptInputError::Io(_)));
  }
}
