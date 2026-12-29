use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser as _;
use kprompter::cli::{CliArgs, CliCommand, ModelsSubcommand, ScriptSource, read_stdin_script};
use kprompter::config::AppConfig;
use kprompter::ipc::dbus_service::run_ctl_command;
use kprompter::speech::{AsrArchitecture, DownloadStage, ModelError, ModelKind, ModelManager};
use kprompter::wayland::WaylandApp;
use tracing_subscriber::EnvFilter;

fn init_tracing(default_level: &str) {
  let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));
  let _ = tracing_subscriber::fmt()
    .with_env_filter(filter)
    .with_writer(std::io::stderr)
    .try_init();
}

fn load_initial_script(source: ScriptSource) -> Result<Option<(String, Option<PathBuf>)>, String> {
  match source {
    ScriptSource::None => Ok(None),
    ScriptSource::Stdin => {
      let text = read_stdin_script(std::io::stdin().lock()).map_err(|err| err.to_string())?;
      Ok(Some((text, None)))
    }
    ScriptSource::File(path) => {
      let text = std::fs::read_to_string(&path)
        .map_err(|err| format!("failed to read script file {}: {err}", path.display()))?;
      Ok(Some((text, Some(path))))
    }
  }
}

fn run_models_subcommand(
  subcmd: ModelsSubcommand,
  mgr: &ModelManager,
  active_model: &str,
  custom_models: &[kprompter::config::CustomModelConfig],
) -> ExitCode {
  match subcmd {
    ModelsSubcommand::List => {
      println!("Models directory: {}", mgr.root_dir().display());
      for spec in ModelManager::registry() {
        let status = if mgr.is_installed(spec.id) {
          "installed"
        } else {
          "not installed"
        };
        let kind = match spec.kind {
          ModelKind::Vad => "VAD".to_string(),
          ModelKind::StreamingAsr | ModelKind::OfflineAsr => spec
            .architecture
            .map(|a| a.label().to_string())
            .unwrap_or_else(|| "ASR".to_string()),
        };
        let lang = format!("{:?}", spec.language).to_lowercase();
        let active = if spec.id == active_model {
          " [active]"
        } else {
          ""
        };
        let overridden = if custom_models
          .iter()
          .any(|c| c.id == spec.id && !c.url.trim().is_empty())
        {
          " [custom URL]"
        } else {
          ""
        };
        println!(
          "  {:<32} {:<20} {:<12} {:>4} MB  {}{}{}",
          spec.id, kind, lang, spec.approx_size_mb, status, active, overridden
        );
      }
      for custom in custom_models {
        if ModelManager::find_spec(&custom.id).is_some() {
          continue;
        }
        let status = if mgr.is_installed(&custom.id) {
          "installed"
        } else {
          "not installed"
        };
        let kind = AsrArchitecture::from_config_str(&custom.architecture)
          .unwrap_or(AsrArchitecture::OnlineTransducer)
          .label();
        let lang = format!("{:?}", custom.language).to_lowercase();
        let active = if custom.id == active_model {
          " [active]"
        } else {
          ""
        };
        println!(
          "  {:<32} {:<20} {:<12} {:>4} MB  {}{} [custom]",
          custom.id, kind, lang, 0, status, active
        );
      }
      ExitCode::SUCCESS
    }
    ModelsSubcommand::Download {
      model_id,
      url,
      arch,
      sha256,
    } => {
      let arch_override = match arch.as_deref() {
        Some(raw) => match AsrArchitecture::from_config_str(raw) {
          Some(a) => Some(a),
          None => {
            eprintln!("error: unknown architecture '{raw}'");
            return ExitCode::FAILURE;
          }
        },
        None => None,
      };
      println!("Downloading '{model_id}'...");
      let mut last_stage: Option<DownloadStage> = None;
      let mut last_reported_mb: u64 = 0;
      match mgr.download_model_with_override(
        &model_id,
        custom_models,
        url.as_deref(),
        arch_override,
        sha256.as_deref(),
        |progress| {
          let current_mb = progress.downloaded_bytes / (1024 * 1024);
          let stage_changed = last_stage != Some(progress.stage);
          match progress.stage {
            DownloadStage::Downloading => {
              if stage_changed || current_mb >= last_reported_mb + 5 {
                last_reported_mb = current_mb;
                if let Some(total) = progress.total_bytes {
                  let total_mb = total / (1024 * 1024);
                  println!("  downloading: {current_mb} / {total_mb} MiB");
                } else {
                  println!("  downloading: {current_mb} MiB");
                }
                let _ = std::io::stdout().flush();
              }
            }
            DownloadStage::Verifying if stage_changed => {
              println!("  verifying SHA-256...");
            }
            DownloadStage::Extracting if stage_changed => {
              println!("  extracting model files...");
            }
            DownloadStage::Completed | DownloadStage::Verifying | DownloadStage::Extracting => {}
          }
          last_stage = Some(progress.stage);
        },
      ) {
        Ok(path) => {
          println!("Installed '{model_id}' to {}", path.display());
          if ModelManager::find_spec(&model_id).is_some_and(|s| s.kind.is_asr())
            && !mgr.is_installed("silero-vad")
          {
            println!(
              "Note: 'silero-vad' is also required for Voice Sync (run: kprompter models download silero-vad)"
            );
          }
          ExitCode::SUCCESS
        }
        Err(err) => {
          eprintln!("kprompter: {err}");
          if matches!(err, ModelError::UnknownModel(_)) {
            let ids = ModelManager::registry()
              .iter()
              .map(|spec| spec.id)
              .collect::<Vec<_>>()
              .join(", ");
            eprintln!("Available models: {ids}");
          }
          ExitCode::FAILURE
        }
      }
    }
    ModelsSubcommand::Verify { model_id } => match model_id {
      Some(id) => match mgr.verify_installed(&id) {
        Ok(true) => {
          println!("{id}: OK");
          ExitCode::SUCCESS
        }
        Ok(false) => {
          eprintln!("kprompter: {id}: FAILED verification");
          ExitCode::FAILURE
        }
        Err(err) => {
          eprintln!("kprompter: {err}");
          ExitCode::FAILURE
        }
      },
      None => {
        let mut checked = 0_usize;
        let mut all_ok = true;
        for spec in ModelManager::registry() {
          if !mgr.model_dir(spec.id).exists() {
            continue;
          }
          checked += 1;
          match mgr.verify_installed(spec.id) {
            Ok(true) => println!("{}: OK", spec.id),
            Ok(false) => {
              eprintln!("kprompter: {}: FAILED verification", spec.id);
              all_ok = false;
            }
            Err(err) => {
              eprintln!("kprompter: {}: {err}", spec.id);
              all_ok = false;
            }
          }
        }
        if checked == 0 {
          println!("No models installed in {}", mgr.root_dir().display());
          return ExitCode::SUCCESS;
        }
        if all_ok {
          ExitCode::SUCCESS
        } else {
          ExitCode::FAILURE
        }
      }
    },
    ModelsSubcommand::Remove { model_id } => match mgr.remove_model(&model_id) {
      Ok(()) => {
        println!("Removed model '{model_id}'");
        ExitCode::SUCCESS
      }
      Err(err) => {
        eprintln!("kprompter: {err}");
        ExitCode::FAILURE
      }
    },
  }
}

fn main() -> ExitCode {
  let args = CliArgs::parse();
  let default_level = if matches!(args.command, Some(CliCommand::Ctl(_))) {
    "warn"
  } else {
    "info"
  };
  init_tracing(default_level);

  if let Some(CliCommand::Ctl(cmd)) = args.command {
    return match run_ctl_command(cmd) {
      Ok(()) => ExitCode::SUCCESS,
      Err(err) => {
        eprintln!("kprompter: {err}");
        ExitCode::FAILURE
      }
    };
  }

  let config_path = AppConfig::default_path();
  let load_result = AppConfig::load_or_default(&config_path);
  if let Some(warning) = &load_result.warning {
    tracing::warn!("{warning}");
  }

  let mut config = load_result.config;
  args.apply_overrides(&mut config);

  if let Some(CliCommand::Models(subcmd)) = args.command {
    let mgr = ModelManager::new(AppConfig::models_dir());
    return run_models_subcommand(
      subcmd,
      &mgr,
      &config.speech.active_model,
      &config.speech.custom_models,
    );
  }

  let initial_script = match load_initial_script(args.script_source()) {
    Ok(script) => script,
    Err(err) => {
      eprintln!("kprompter: {err}");
      return ExitCode::FAILURE;
    }
  };

  tracing::info!(
    shell_mode = ?config.shell_mode,
    manual_wpm = config.playback.manual_wpm,
    open_setup = args.setup,
    start_voice = args.voice,
    webcam_mode = ?config.webcam.mode,
    has_script = initial_script.is_some(),
    "starting kprompter Wayland session"
  );

  if let Err(err) = WaylandApp::run_with_options(config, initial_script, args.setup, args.voice) {
    eprintln!("kprompter: {err}");
    return ExitCode::FAILURE;
  }

  ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn models_cli_list_verify_remove_return_expected_exit_codes() {
    let dir = std::env::temp_dir().join(format!("kprompter_cli_models_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mgr = ModelManager::new(dir.clone());

    assert_eq!(
      run_models_subcommand(ModelsSubcommand::List, &mgr, "zipformer-en-int8", &[]),
      ExitCode::SUCCESS
    );
    assert_eq!(
      run_models_subcommand(
        ModelsSubcommand::Verify { model_id: None },
        &mgr,
        "zipformer-en-int8",
        &[],
      ),
      ExitCode::SUCCESS
    );
    assert_eq!(
      run_models_subcommand(
        ModelsSubcommand::Verify {
          model_id: Some("silero-vad".to_string()),
        },
        &mgr,
        "zipformer-en-int8",
        &[],
      ),
      ExitCode::FAILURE
    );

    let vad = ModelManager::find_spec("silero-vad").unwrap();
    let installed = mgr
      .install_from_reader(vad, &b"vad-bytes"[..], None, |_| {})
      .unwrap();
    assert_eq!(
      run_models_subcommand(
        ModelsSubcommand::Verify { model_id: None },
        &mgr,
        "zipformer-en-int8",
        &[],
      ),
      ExitCode::SUCCESS
    );

    std::fs::write(installed.join("silero_vad.onnx"), b"tampered").unwrap();
    assert_eq!(
      run_models_subcommand(
        ModelsSubcommand::Verify {
          model_id: Some("silero-vad".to_string()),
        },
        &mgr,
        "zipformer-en-int8",
        &[],
      ),
      ExitCode::FAILURE
    );
    assert_eq!(
      run_models_subcommand(
        ModelsSubcommand::Remove {
          model_id: "silero-vad".to_string(),
        },
        &mgr,
        "zipformer-en-int8",
        &[],
      ),
      ExitCode::SUCCESS
    );
    assert_eq!(
      run_models_subcommand(
        ModelsSubcommand::Download {
          model_id: "nonexistent".to_string(),
          url: None,
          arch: None,
          sha256: None,
        },
        &mgr,
        "zipformer-en-int8",
        &[],
      ),
      ExitCode::FAILURE
    );

    let _ = std::fs::remove_dir_all(&dir);
  }
}
