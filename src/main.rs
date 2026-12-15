use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser as _;
use kprompter::cli::{CliArgs, ScriptSource, read_stdin_script};
use kprompter::config::AppConfig;
use kprompter::wayland::WaylandApp;
use tracing_subscriber::EnvFilter;

fn init_tracing() {
  let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
  let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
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

fn main() -> ExitCode {
  init_tracing();

  let args = CliArgs::parse();
  let config_path = AppConfig::default_path();
  let load_result = AppConfig::load_or_default(&config_path);
  if let Some(warning) = &load_result.warning {
    tracing::warn!("{warning}");
  }

  let mut config = load_result.config;
  args.apply_overrides(&mut config);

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
    has_script = initial_script.is_some(),
    "starting kprompter Wayland session"
  );

  if let Err(err) = WaylandApp::run(config, initial_script, args.setup) {
    eprintln!("kprompter: {err}");
    return ExitCode::FAILURE;
  }

  ExitCode::SUCCESS
}
