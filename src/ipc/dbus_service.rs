use std::path::PathBuf;
use std::sync::Arc;

use crate::cli::CtlSubcommand;
use crate::config::WebcamMode;
use crate::ipc::{DBUS_OBJECT_PATH, DBUS_SERVICE_NAME, IpcError, IpcWorker, SharedAppStatus};
use crate::ui::UiAction;

/// Parses a webcam mode string (`"off"`, `"underlay"`, `"pip"`, or `"detached"`) for D-Bus control calls.
pub fn parse_webcam_mode(mode: &str) -> Result<WebcamMode, IpcError> {
  match mode {
    "off" => Ok(WebcamMode::Off),
    "underlay" => Ok(WebcamMode::Underlay),
    "pip" => Ok(WebcamMode::Pip),
    "detached" => Ok(WebcamMode::Detached),
    other => Err(IpcError::InvalidArgument(format!(
      "invalid webcam mode '{other}' (expected off, underlay, pip, or detached)"
    ))),
  }
}

/// Formats a [`WebcamMode`] into its canonical wire string (`"off"`, `"underlay"`, `"pip"`, or `"detached"`).
pub fn webcam_mode_str(mode: WebcamMode) -> &'static str {
  match mode {
    WebcamMode::Off => "off",
    WebcamMode::Underlay => "underlay",
    WebcamMode::Pip => "pip",
    WebcamMode::Detached => "detached",
  }
}

/// Validates and translates a `SetWebcamMode` argument into [`UiAction::SetWebcamMode`].
pub fn translate_set_webcam_mode(mode: &str) -> Result<UiAction, IpcError> {
  Ok(UiAction::SetWebcamMode(parse_webcam_mode(mode)?))
}

/// Validates and translates a 1-based `JumpHeading` index into [`UiAction::JumpHeading`].
pub fn translate_jump_heading(index: usize) -> Result<UiAction, IpcError> {
  if index == 0 {
    return Err(IpcError::InvalidArgument(
      "heading index must be >= 1".to_string(),
    ));
  }
  Ok(UiAction::JumpHeading(index))
}

/// Validates and translates a `LoadScript` path string into [`UiAction::LoadScriptFile`].
pub fn translate_load_script(path: &str) -> Result<UiAction, IpcError> {
  if path.trim().is_empty() {
    return Err(IpcError::InvalidArgument(
      "script path cannot be empty".to_string(),
    ));
  }
  Ok(UiAction::LoadScriptFile(PathBuf::from(path)))
}

/// Translates an `AdjustWpm` delta into [`UiAction::AdjustWpm`].
pub fn translate_adjust_wpm(delta: i16) -> UiAction {
  UiAction::AdjustWpm(delta)
}

/// D-Bus service object exposed at `/org/kprompter/Control` implementing `org.kprompter.Control`.
#[derive(Debug, Clone)]
pub struct ControlInterface {
  tx: calloop::channel::Sender<UiAction>,
  status: Arc<SharedAppStatus>,
}

impl ControlInterface {
  /// Creates a new [`ControlInterface`] dispatching actions on `tx` and reading `status`.
  pub fn new(tx: calloop::channel::Sender<UiAction>, status: Arc<SharedAppStatus>) -> Self {
    Self { tx, status }
  }

  fn dispatch(&self, action: UiAction) -> zbus::fdo::Result<()> {
    self
      .tx
      .send(action)
      .map_err(|err| zbus::fdo::Error::Failed(format!("failed to dispatch UI action: {err}")))
  }
}

#[zbus::interface(name = "org.kprompter.Control")]
impl ControlInterface {
  /// Starts or resumes teleprompter playback idempotently.
  pub fn play(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::SetPlaying(true))
  }

  /// Pauses teleprompter playback idempotently.
  pub fn pause(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::SetPlaying(false))
  }

  /// Toggles between playing and paused playback states.
  pub fn toggle_play(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::TogglePlayPause)
  }

  /// Resets scroll position to the top of the script with countdown.
  pub fn reset(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::Reset {
      with_countdown: true,
    })
  }

  /// Toggles overlay pointer click-through mode.
  #[zbus(name = "ToggleClickThrough")]
  pub fn toggle_click_through(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::ToggleClickThrough)
  }

  /// Toggles overlay surface visibility.
  pub fn toggle_overlay(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::ToggleOverlayVisible)
  }

  /// Toggles webcam overlay visibility/mode.
  pub fn toggle_webcam(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::ToggleWebcam)
  }

  /// Sets the active webcam mode (`"off"`, `"underlay"`, or `"pip"`).
  pub fn set_webcam_mode(&self, mode: &str) -> zbus::fdo::Result<()> {
    let action = translate_set_webcam_mode(mode).map_err(ipc_error_to_fdo)?;
    self.dispatch(action)
  }

  /// Adjusts manual WPM scroll speed by a signed delta.
  pub fn adjust_wpm(&self, delta: i16) -> zbus::fdo::Result<()> {
    self.dispatch(translate_adjust_wpm(delta))
  }

  /// Jumps scroll position to a 1-based Markdown heading index.
  pub fn jump_heading(&self, index: u32) -> zbus::fdo::Result<()> {
    let action = translate_jump_heading(index as usize).map_err(ipc_error_to_fdo)?;
    self.dispatch(action)
  }

  /// Jumps scroll position to the next Markdown heading.
  pub fn next_heading(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::JumpNextHeading)
  }

  /// Jumps scroll position to the previous Markdown heading.
  pub fn prev_heading(&self) -> zbus::fdo::Result<()> {
    self.dispatch(UiAction::JumpPrevHeading)
  }

  /// Loads a Markdown script file from disk into the running instance.
  pub fn load_script(&self, path: &str) -> zbus::fdo::Result<()> {
    let action = translate_load_script(path).map_err(ipc_error_to_fdo)?;
    self.dispatch(action)
  }

  /// Returns the current runtime state snapshot encoded as JSON.
  pub fn status(&self) -> String {
    self.status.to_json()
  }
}

#[zbus::proxy(
  interface = "org.kprompter.Control",
  default_service = "org.kprompter.Control",
  default_path = "/org/kprompter/Control",
  assume_defaults = true
)]
trait Control {
  async fn play(&self) -> zbus::Result<()>;
  async fn pause(&self) -> zbus::Result<()>;
  async fn toggle_play(&self) -> zbus::Result<()>;
  async fn reset(&self) -> zbus::Result<()>;
  #[zbus(name = "ToggleClickThrough")]
  async fn toggle_click_through(&self) -> zbus::Result<()>;
  async fn toggle_overlay(&self) -> zbus::Result<()>;
  async fn toggle_webcam(&self) -> zbus::Result<()>;
  async fn set_webcam_mode(&self, mode: &str) -> zbus::Result<()>;
  async fn adjust_wpm(&self, delta: i16) -> zbus::Result<()>;
  async fn jump_heading(&self, index: u32) -> zbus::Result<()>;
  async fn next_heading(&self) -> zbus::Result<()>;
  async fn prev_heading(&self) -> zbus::Result<()>;
  async fn load_script(&self, path: &str) -> zbus::Result<()>;
  async fn status(&self) -> zbus::Result<String>;
}

/// Owned background handle keeping the `org.kprompter.Control` D-Bus service alive.
///
/// Dropping this handle cleanly wakes the background loop, closes the bus connection, and joins
/// the `"kprompter-dbus"` thread without hanging.
#[derive(Debug)]
pub struct DbusControlHandle {
  _worker: IpcWorker,
}

impl DbusControlHandle {
  /// Starts the `org.kprompter.Control` D-Bus service on a dedicated `"kprompter-dbus"` thread.
  pub fn spawn(
    tx: calloop::channel::Sender<UiAction>,
    status: Arc<SharedAppStatus>,
  ) -> Result<Self, IpcError> {
    Self::spawn_with_service_name(tx, status, DBUS_SERVICE_NAME)
  }

  /// Starts the control D-Bus service claiming `service_name` on the session bus.
  pub fn spawn_with_service_name(
    tx: calloop::channel::Sender<UiAction>,
    status: Arc<SharedAppStatus>,
    service_name: &str,
  ) -> Result<Self, IpcError> {
    let owned_service_name = service_name.to_string();
    let worker = IpcWorker::spawn("kprompter-dbus", move |worker_control, ready_tx| {
      zbus::block_on(async move {
        let iface = ControlInterface::new(tx, status);
        let conn = match zbus::connection::Builder::session()
          .name(owned_service_name.as_str())
          .serve_at(DBUS_OBJECT_PATH, iface)
          .build()
          .await
        {
          Ok(conn) => {
            let _ = ready_tx.send(Ok(()));
            conn
          }
          Err(err) => {
            let _ = ready_tx.send(Err(map_zbus_error(err)));
            return;
          }
        };

        worker_control.wait_shutdown().await;
        let _ = conn.close().await;
      });
    })?;

    Ok(Self { _worker: worker })
  }
}

/// Connects to the session D-Bus and invokes the corresponding `org.kprompter.Control` command.
pub fn run_ctl_command(cmd: CtlSubcommand) -> Result<(), IpcError> {
  run_ctl_command_with_service(cmd, DBUS_SERVICE_NAME)
}

/// Connects to the session D-Bus and invokes a control command on `service_name`.
pub fn run_ctl_command_with_service(
  cmd: CtlSubcommand,
  service_name: &str,
) -> Result<(), IpcError> {
  let prepared = prepare_ctl_command(cmd)?;
  let output = zbus::block_on(async move {
    let conn = zbus::Connection::session().await.map_err(map_zbus_error)?;
    let proxy = ControlProxy::builder(&conn)
      .destination(service_name)
      .cache_properties(zbus::proxy::CacheProperties::No)
      .build()
      .await
      .map_err(map_zbus_error)?;

    match prepared {
      PreparedCtlCommand::Play => {
        proxy.play().await.map_err(map_zbus_error)?;
        Ok::<String, IpcError>("Playback started".to_string())
      }
      PreparedCtlCommand::Pause => {
        proxy.pause().await.map_err(map_zbus_error)?;
        Ok("Playback paused".to_string())
      }
      PreparedCtlCommand::TogglePlay => {
        proxy.toggle_play().await.map_err(map_zbus_error)?;
        Ok("Toggled playback".to_string())
      }
      PreparedCtlCommand::Reset => {
        proxy.reset().await.map_err(map_zbus_error)?;
        Ok("Reset to top".to_string())
      }
      PreparedCtlCommand::ToggleClickthrough => {
        proxy.toggle_click_through().await.map_err(map_zbus_error)?;
        Ok("Toggled click-through".to_string())
      }
      PreparedCtlCommand::ToggleOverlay => {
        proxy.toggle_overlay().await.map_err(map_zbus_error)?;
        Ok("Toggled overlay visibility".to_string())
      }
      PreparedCtlCommand::ToggleWebcam => {
        proxy.toggle_webcam().await.map_err(map_zbus_error)?;
        Ok("Toggled webcam".to_string())
      }
      PreparedCtlCommand::Webcam(mode) => {
        let mode_str = webcam_mode_str(mode);
        proxy
          .set_webcam_mode(mode_str)
          .await
          .map_err(map_zbus_error)?;
        Ok(format!("Webcam mode set to {mode_str}"))
      }
      PreparedCtlCommand::Speed(delta) => {
        proxy.adjust_wpm(delta).await.map_err(map_zbus_error)?;
        Ok(format!("Adjusted speed by {delta:+} WPM"))
      }
      PreparedCtlCommand::JumpHeading(index) => {
        proxy.jump_heading(index).await.map_err(map_zbus_error)?;
        Ok(format!("Jumped to heading {index}"))
      }
      PreparedCtlCommand::NextHeading => {
        proxy.next_heading().await.map_err(map_zbus_error)?;
        Ok("Jumped to next heading".to_string())
      }
      PreparedCtlCommand::PrevHeading => {
        proxy.prev_heading().await.map_err(map_zbus_error)?;
        Ok("Jumped to previous heading".to_string())
      }
      PreparedCtlCommand::Load(path) => {
        proxy.load_script(&path).await.map_err(map_zbus_error)?;
        Ok(format!("Loaded script {path}"))
      }
      PreparedCtlCommand::Status => proxy.status().await.map_err(map_zbus_error),
    }
  })?;

  println!("{output}");
  Ok(())
}

enum PreparedCtlCommand {
  Play,
  Pause,
  TogglePlay,
  Reset,
  ToggleClickthrough,
  ToggleOverlay,
  ToggleWebcam,
  Webcam(WebcamMode),
  Speed(i16),
  JumpHeading(u32),
  NextHeading,
  PrevHeading,
  Load(String),
  Status,
}

fn prepare_ctl_command(cmd: CtlSubcommand) -> Result<PreparedCtlCommand, IpcError> {
  Ok(match cmd {
    CtlSubcommand::Play => PreparedCtlCommand::Play,
    CtlSubcommand::Pause => PreparedCtlCommand::Pause,
    CtlSubcommand::TogglePlay => PreparedCtlCommand::TogglePlay,
    CtlSubcommand::Reset => PreparedCtlCommand::Reset,
    CtlSubcommand::ToggleClickthrough => PreparedCtlCommand::ToggleClickthrough,
    CtlSubcommand::ToggleOverlay => PreparedCtlCommand::ToggleOverlay,
    CtlSubcommand::ToggleWebcam => PreparedCtlCommand::ToggleWebcam,
    CtlSubcommand::Webcam { mode } => PreparedCtlCommand::Webcam(mode),
    CtlSubcommand::Speed { delta } => PreparedCtlCommand::Speed(delta),
    CtlSubcommand::JumpHeading { index } => {
      if index == 0 {
        return Err(IpcError::InvalidArgument(
          "heading index must be >= 1".to_string(),
        ));
      }
      let index_u32 = u32::try_from(index).map_err(|_| {
        IpcError::InvalidArgument(format!("heading index {index} exceeds maximum u32"))
      })?;
      PreparedCtlCommand::JumpHeading(index_u32)
    }
    CtlSubcommand::NextHeading => PreparedCtlCommand::NextHeading,
    CtlSubcommand::PrevHeading => PreparedCtlCommand::PrevHeading,
    CtlSubcommand::Load { path } => {
      if path.to_string_lossy().trim().is_empty() {
        return Err(IpcError::InvalidArgument(
          "script path cannot be empty".to_string(),
        ));
      }
      let resolved = if path.is_relative() {
        std::env::current_dir()
          .map(|cwd| cwd.join(&path))
          .unwrap_or(path)
      } else {
        path
      };
      let resolved_str = resolved.to_str().ok_or_else(|| {
        IpcError::InvalidArgument("script path must be valid UTF-8 for D-Bus transport".to_string())
      })?;
      PreparedCtlCommand::Load(resolved_str.to_string())
    }
    CtlSubcommand::Status => PreparedCtlCommand::Status,
  })
}

fn ipc_error_to_fdo(err: IpcError) -> zbus::fdo::Error {
  match err {
    IpcError::InvalidArgument(msg) => zbus::fdo::Error::InvalidArgs(msg),
    other => zbus::fdo::Error::Failed(other.to_string()),
  }
}

fn map_zbus_error(err: zbus::Error) -> IpcError {
  match err {
    zbus::Error::FDO(ref fdo) => match fdo.as_ref() {
      zbus::fdo::Error::ServiceUnknown(msg) | zbus::fdo::Error::NameHasNoOwner(msg) => {
        IpcError::ServiceUnavailable(msg.clone())
      }
      zbus::fdo::Error::InvalidArgs(msg) => IpcError::InvalidArgument(msg.clone()),
      _ => IpcError::Dbus(err),
    },
    zbus::Error::Address(_) | zbus::Error::Connection(_, _) | zbus::Error::InputOutput(_) => {
      IpcError::ServiceUnavailable(err.to_string())
    }
    zbus::Error::NameTaken => IpcError::ServiceUnavailable(
      "another Kprompter instance already owns org.kprompter.Control".to_string(),
    ),
    other => IpcError::Dbus(other),
  }
}
