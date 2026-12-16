pub mod dbus_service;
pub mod global_shortcuts;

use std::fmt::Write as _;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, PoisonError, RwLock, mpsc};
use std::task::{Poll, Waker};
use std::thread::JoinHandle;

use thiserror::Error;

use crate::config::WebcamMode;
use crate::playback::PlaybackMode;

/// Well-known session D-Bus service name owned by the running Kprompter instance.
pub const DBUS_SERVICE_NAME: &str = "org.kprompter.Control";
/// D-Bus object path exposing `org.kprompter.Control`.
pub const DBUS_OBJECT_PATH: &str = "/org/kprompter/Control";
/// D-Bus interface name for live remote control and status queries.
pub const DBUS_INTERFACE_NAME: &str = "org.kprompter.Control";
/// Reverse-DNS application ID registered with `org.freedesktop.host.portal.Registry` and Wayland.
pub const PORTAL_APP_ID: &str = "org.kprompter.Kprompter";

/// Registers [`PORTAL_APP_ID`] with `org.freedesktop.host.portal.Registry` once per process before
/// any XDG desktop portal call (`GlobalShortcuts`, `Camera`, `FileChooser`).
///
/// Unsandboxed binaries launched directly from a terminal lack a Flatpak/cgroup app ID, which
/// causes KDE Plasma 6's `GlobalShortcuts` portal to reject sessions with "an app id is required".
/// Must be called outside any active `zbus::block_on` / `block_on` context.
pub fn ensure_portal_app_id_registered() {
  static REGISTER_ONCE: Once = Once::new();
  REGISTER_ONCE.call_once(|| {
    let Ok(app_id) = ashpd::AppID::try_from(PORTAL_APP_ID) else {
      return;
    };
    match zbus::block_on(ashpd::register_host_app(app_id)) {
      Ok(()) => {
        tracing::info!(
          app_id = PORTAL_APP_ID,
          "registered host app ID with org.freedesktop.host.portal.Registry"
        );
      }
      Err(err) => {
        tracing::warn!(
          app_id = PORTAL_APP_ID,
          "XDG host portal Register failed (GlobalShortcuts needs a valid .desktop Exec path): {err}"
        );
      }
    }
  });
}

/// Errors produced by D-Bus IPC control, `kprompter ctl` CLI calls, or portal shortcuts.
#[derive(Debug, Error)]
pub enum IpcError {
  #[error("D-Bus error: {0}")]
  Dbus(#[from] zbus::Error),
  #[error("Kprompter is not running or {DBUS_SERVICE_NAME} is unavailable: {0}")]
  ServiceUnavailable(String),
  #[error("XDG GlobalShortcuts portal error: {0}")]
  Portal(String),
  #[error("invalid control argument: {0}")]
  InvalidArgument(String),
  #[error("IPC dispatch channel closed")]
  ChannelClosed,
  #[error("I/O error: {0}")]
  Io(#[from] std::io::Error),
}

/// Point-in-time runtime status snapshot exposed via `org.kprompter.Control.Status`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppStatusSnapshot {
  pub overlay_visible: bool,
  pub is_playing: bool,
  pub playback_mode: PlaybackMode,
  pub wpm: u16,
  pub click_through: bool,
  pub mic_muted: bool,
  pub webcam_mode: WebcamMode,
  pub current_token_idx: usize,
  pub script_path: Option<PathBuf>,
}

impl AppStatusSnapshot {
  /// Serializes this snapshot as a compact RFC 8259 JSON object.
  pub fn to_json(&self) -> String {
    let playback_mode = match self.playback_mode {
      PlaybackMode::ManualWpm => "manual_wpm",
      PlaybackMode::VoiceSync => "voice_sync",
    };
    let webcam_mode = match self.webcam_mode {
      WebcamMode::Off => "off",
      WebcamMode::Underlay => "underlay",
      WebcamMode::Pip => "pip",
      WebcamMode::Detached => "detached",
    };

    let mut out = String::with_capacity(224);
    let _ = write!(
      out,
      "{{\"overlay_visible\":{},\"is_playing\":{},\"playback_mode\":\"{}\",\"wpm\":{},\"click_through\":{},\"mic_muted\":{},\"webcam_mode\":\"{}\",\"current_token_idx\":{},\"script_path\":",
      self.overlay_visible,
      self.is_playing,
      playback_mode,
      self.wpm,
      self.click_through,
      self.mic_muted,
      webcam_mode,
      self.current_token_idx,
    );
    match &self.script_path {
      Some(path) => write_json_string(&mut out, &path.to_string_lossy()),
      None => out.push_str("null"),
    }
    out.push('}');
    out
  }
}

/// Thread-safe shared status store updated by the Wayland loop and read by D-Bus handlers.
#[derive(Debug, Default)]
pub struct SharedAppStatus {
  inner: RwLock<AppStatusSnapshot>,
}

impl SharedAppStatus {
  /// Creates a new [`SharedAppStatus`] initialized with `initial`.
  pub fn new(initial: AppStatusSnapshot) -> Self {
    Self {
      inner: RwLock::new(initial),
    }
  }

  /// Replaces the stored runtime status snapshot.
  pub fn update(&self, snapshot: AppStatusSnapshot) {
    let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
    *guard = snapshot;
  }

  /// Returns a cloned copy of the latest runtime status snapshot.
  pub fn snapshot(&self) -> AppStatusSnapshot {
    self
      .inner
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .clone()
  }

  /// Serializes the latest runtime status snapshot as RFC 8259 JSON.
  pub fn to_json(&self) -> String {
    self.snapshot().to_json()
  }
}

fn write_json_string(out: &mut String, raw: &str) {
  out.push('"');
  for ch in raw.chars() {
    match ch {
      '"' => out.push_str("\\\""),
      '\\' => out.push_str("\\\\"),
      '\x08' => out.push_str("\\b"),
      '\x0c' => out.push_str("\\f"),
      '\n' => out.push_str("\\n"),
      '\r' => out.push_str("\\r"),
      '\t' => out.push_str("\\t"),
      c if (c as u32) < 0x20 => {
        let _ = write!(out, "\\u{:04x}", c as u32);
      }
      c => out.push(c),
    }
  }
  out.push('"');
}

#[derive(Debug, Default)]
struct WakeControlState {
  shutdown: bool,
  configure_requested: bool,
  waker: Option<Waker>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WakeEvent {
  Shutdown,
  Configure,
}

#[derive(Debug, Default)]
pub(crate) struct WakeControl {
  state: Mutex<WakeControlState>,
}

impl WakeControl {
  pub(crate) fn trigger_shutdown(&self) {
    let waker = {
      let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
      guard.shutdown = true;
      guard.waker.take()
    };
    if let Some(waker) = waker {
      waker.wake();
    }
  }

  pub(crate) fn request_configure(&self) {
    let waker = {
      let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
      guard.configure_requested = true;
      guard.waker.take()
    };
    if let Some(waker) = waker {
      waker.wake();
    }
  }

  pub(crate) fn is_shutdown(&self) -> bool {
    self
      .state
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .shutdown
  }

  pub(crate) fn wait_shutdown(&self) -> impl Future<Output = ()> + '_ {
    std::future::poll_fn(|cx| {
      let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
      if guard.shutdown {
        return Poll::Ready(());
      }
      guard.waker = Some(cx.waker().clone());
      Poll::Pending
    })
  }

  pub(crate) fn next_event(&self) -> impl Future<Output = WakeEvent> + '_ {
    std::future::poll_fn(|cx| {
      let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
      if guard.shutdown {
        return Poll::Ready(WakeEvent::Shutdown);
      }
      if guard.configure_requested {
        guard.configure_requested = false;
        return Poll::Ready(WakeEvent::Configure);
      }
      guard.waker = Some(cx.waker().clone());
      Poll::Pending
    })
  }
}

#[derive(Debug)]
pub(crate) struct IpcWorker {
  control: Arc<WakeControl>,
  thread: Option<JoinHandle<()>>,
}

impl IpcWorker {
  pub(crate) fn spawn<F>(thread_name: &str, f: F) -> Result<Self, IpcError>
  where
    F: FnOnce(Arc<WakeControl>, mpsc::SyncSender<Result<(), IpcError>>) + Send + 'static,
  {
    let control = Arc::new(WakeControl::default());
    let worker_control = Arc::clone(&control);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), IpcError>>(1);

    let thread = std::thread::Builder::new()
      .name(thread_name.to_string())
      .spawn(move || f(worker_control, ready_tx))?;

    match ready_rx.recv() {
      Ok(Ok(())) => Ok(Self {
        control,
        thread: Some(thread),
      }),
      Ok(Err(err)) => {
        let _ = thread.join();
        Err(err)
      }
      Err(_) => {
        let _ = thread.join();
        Err(IpcError::ChannelClosed)
      }
    }
  }

  pub(crate) fn control(&self) -> &WakeControl {
    &self.control
  }
}

impl Drop for IpcWorker {
  fn drop(&mut self) {
    self.control.trigger_shutdown();
    if let Some(thread) = self.thread.take() {
      let _ = thread.join();
    }
  }
}

#[cfg(test)]
mod tests {
  use std::sync::Arc;
  use std::time::Duration;

  use super::*;

  #[test]
  fn wake_control_delivers_configure_and_shutdown_without_hanging() {
    let control = Arc::new(WakeControl::default());
    let worker_control = Arc::clone(&control);
    let (ack_tx, ack_rx) = std::sync::mpsc::sync_channel::<()>(0);
    let handle = std::thread::spawn(move || {
      zbus::block_on(async move {
        let first = worker_control.next_event().await;
        assert_eq!(first, WakeEvent::Configure);
        let _ = ack_tx.send(());
        worker_control.wait_shutdown().await;
      });
    });

    control.request_configure();
    ack_rx
      .recv_timeout(Duration::from_secs(5))
      .expect("worker must receive WakeEvent::Configure before shutdown");
    control.trigger_shutdown();
    handle.join().expect("WakeControl worker must join cleanly");
  }

  #[test]
  fn json_string_escapes_control_characters() {
    let snap = AppStatusSnapshot {
      script_path: Some(PathBuf::from("a\x08\x0c\t\r\x01b")),
      ..AppStatusSnapshot::default()
    };
    let json = snap.to_json();
    assert!(json.contains("\"script_path\":\"a\\b\\f\\t\\r\\u0001b\""));
  }
}
