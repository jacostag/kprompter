use ashpd::desktop::CreateSessionOptions;
use ashpd::desktop::global_shortcuts::{
  BindShortcutsOptions, ConfigureShortcutsOptions, GlobalShortcuts, NewShortcut,
};
use futures_util::StreamExt as _;
use futures_util::future::Either;

use crate::ipc::{IpcError, IpcWorker, WakeControl, WakeEvent};
use crate::ui::UiAction;

/// Static descriptor for a registered XDG `GlobalShortcuts` portal binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutSpec {
  pub id: &'static str,
  pub description: &'static str,
  pub preferred_trigger: &'static str,
}

/// The 10 global shortcuts registered by Kprompter with `org.freedesktop.portal.GlobalShortcuts`.
pub const SHORTCUT_SPECS: &[ShortcutSpec] = &[
  ShortcutSpec {
    id: "toggle-play",
    description: "Play or pause teleprompter playback",
    preferred_trigger: "CTRL+ALT+SPACE",
  },
  ShortcutSpec {
    id: "reset",
    description: "Reset teleprompter to top with countdown",
    preferred_trigger: "CTRL+ALT+R",
  },
  ShortcutSpec {
    id: "rewind",
    description: "Rewind teleprompter 3 lines",
    preferred_trigger: "CTRL+ALT+LEFT",
  },
  ShortcutSpec {
    id: "speed-up",
    description: "Increase manual scroll speed (+10 WPM)",
    preferred_trigger: "CTRL+ALT+UP",
  },
  ShortcutSpec {
    id: "speed-down",
    description: "Decrease manual scroll speed (-10 WPM)",
    preferred_trigger: "CTRL+ALT+DOWN",
  },
  ShortcutSpec {
    id: "toggle-click-through",
    description: "Toggle overlay click-through mode",
    preferred_trigger: "CTRL+ALT+C",
  },
  ShortcutSpec {
    id: "toggle-overlay",
    description: "Show or hide teleprompter overlay",
    preferred_trigger: "CTRL+ALT+H",
  },
  ShortcutSpec {
    id: "toggle-webcam",
    description: "Toggle webcam feed overlay",
    preferred_trigger: "CTRL+ALT+W",
  },
  ShortcutSpec {
    id: "prev-heading",
    description: "Jump to previous Markdown heading",
    preferred_trigger: "CTRL+ALT+[",
  },
  ShortcutSpec {
    id: "next-heading",
    description: "Jump to next Markdown heading",
    preferred_trigger: "CTRL+ALT+]",
  },
];

/// Translates a `GlobalShortcuts` portal shortcut ID into its corresponding [`UiAction`].
pub fn shortcut_id_to_action(id: &str) -> Option<UiAction> {
  match id {
    "toggle-play" => Some(UiAction::TogglePlayPause),
    "reset" => Some(UiAction::Reset {
      with_countdown: true,
    }),
    "rewind" => Some(UiAction::StepScrollLines(-3)),
    "speed-up" => Some(UiAction::AdjustWpm(10)),
    "speed-down" => Some(UiAction::AdjustWpm(-10)),
    "toggle-click-through" => Some(UiAction::ToggleClickThrough),
    "toggle-overlay" => Some(UiAction::ToggleOverlayVisible),
    "toggle-webcam" => Some(UiAction::ToggleWebcam),
    "prev-heading" => Some(UiAction::JumpPrevHeading),
    "next-heading" => Some(UiAction::JumpNextHeading),
    _ => None,
  }
}

/// Lifecycle and configuration events emitted asynchronously by [`GlobalShortcutsHandle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalShortcutsEvent {
  /// Portal session is inactive (e.g. `BindShortcuts` cancelled/failed or signal stream ended).
  Inactive(String),
  /// `ConfigureShortcuts` portal dialog opened successfully.
  ConfigureOpened,
  /// `ConfigureShortcuts` failed or is unsupported by the active portal version.
  ConfigureFailed(String),
}

/// Enriches raw XDG GlobalShortcuts portal errors with actionable, desktop-aware guidance.
pub fn format_shortcuts_portal_error(raw: &str) -> String {
  let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
  format_shortcuts_portal_error_for_desktop(raw, &desktop)
}

/// Pure helper formatting XDG GlobalShortcuts portal errors for a given `XDG_CURRENT_DESKTOP` value.
pub fn format_shortcuts_portal_error_for_desktop(raw: &str, current_desktop: &str) -> String {
  let lower = raw.to_ascii_lowercase();
  let desktop_upper = current_desktop.to_ascii_uppercase();
  if lower.contains("no such interface") && lower.contains("globalshortcuts") {
    if desktop_upper.contains("KDE") || desktop_upper.contains("PLASMA") {
      "KDE GlobalShortcuts portal backend is not running. Run `systemctl --user restart plasma-xdg-desktop-portal-kde xdg-desktop-portal` and restart Kprompter, or bind `kprompter ctl` commands in System Settings.".to_string()
    } else if desktop_upper.contains("HYPRLAND") {
      "GlobalShortcuts portal is not exposed. Ensure `xdg-desktop-portal-hyprland` is running, or bind `kprompter ctl` commands in hyprland.conf.".to_string()
    } else {
      "This desktop session does not expose org.freedesktop.portal.GlobalShortcuts. Use `kprompter ctl` commands or compositor keybindings below.".to_string()
    }
  } else if lower.contains("app id") {
    format!(
      "{raw} — install org.kprompter.Kprompter.desktop into ~/.local/share/applications/ or bind `kprompter ctl` shortcuts in System Settings."
    )
  } else {
    raw.to_string()
  }
}

/// Background worker owning an XDG `GlobalShortcuts` portal session and signal listener.
#[derive(Debug)]
pub struct GlobalShortcutsHandle {
  worker: IpcWorker,
}

impl GlobalShortcutsHandle {
  /// Connects to `org.freedesktop.portal.GlobalShortcuts`, creates a session, binds all 8
  /// shortcuts, and listens for `Activated` signals on `"kprompter-shortcuts"`.
  ///
  /// Degrades gracefully with `tracing::info!` and returns `Err(IpcError::Portal(_))` when the
  /// portal is unavailable on the current compositor or session.
  pub fn spawn(tx: calloop::channel::Sender<UiAction>) -> Result<Self, IpcError> {
    Self::spawn_with_status(tx, |_| {})
  }

  /// Connects to `org.freedesktop.portal.GlobalShortcuts`, forwarding lifecycle and configuration
  /// status transitions via `on_event`.
  pub fn spawn_with_status<F>(
    tx: calloop::channel::Sender<UiAction>,
    on_event: F,
  ) -> Result<Self, IpcError>
  where
    F: FnMut(GlobalShortcutsEvent) + Send + 'static,
  {
    let worker = IpcWorker::spawn("kprompter-shortcuts", move |worker_control, ready_tx| {
      crate::ipc::ensure_portal_app_id_registered();
      zbus::block_on(async move {
        let portal = match GlobalShortcuts::new().await {
          Ok(portal) => portal,
          Err(err) => {
            tracing::info!("GlobalShortcuts portal unavailable: {err}");
            let _ = ready_tx.send(Err(IpcError::Portal(format_shortcuts_portal_error(
              &err.to_string(),
            ))));
            return;
          }
        };

        let session = match portal.create_session(CreateSessionOptions::default()).await {
          Ok(session) => session,
          Err(err) => {
            tracing::info!("GlobalShortcuts CreateSession failed: {err}");
            let _ = ready_tx.send(Err(IpcError::Portal(format_shortcuts_portal_error(
              &err.to_string(),
            ))));
            return;
          }
        };

        let activated_stream = match portal.receive_activated().await {
          Ok(stream) => stream,
          Err(err) => {
            tracing::info!("GlobalShortcuts Activated signal subscription failed: {err}");
            let _ = session.close().await;
            let _ = ready_tx.send(Err(IpcError::Portal(err.to_string())));
            return;
          }
        };

        let _ = ready_tx.send(Ok(()));

        let portal_session = AshpdShortcutsPortal { portal, session };
        let activated_ids = activated_stream.map(|activated| activated.shortcut_id().to_string());
        run_shortcuts_worker(&worker_control, tx, on_event, portal_session, activated_ids).await;
      });
    })?;

    Ok(Self { worker })
  }

  /// Requests the desktop portal to open its global shortcut configuration dialog.
  pub fn request_configure(&self) {
    self.worker.control().request_configure();
  }
}

trait ShortcutsPortal {
  fn version(&self) -> u32;
  async fn bind_shortcuts(&self, shortcuts: &[NewShortcut]) -> Result<usize, String>;
  async fn configure_shortcuts(&self) -> Result<(), String>;
  async fn close_session(self);
}

struct AshpdShortcutsPortal {
  portal: GlobalShortcuts,
  session: ashpd::desktop::Session<GlobalShortcuts>,
}

impl ShortcutsPortal for AshpdShortcutsPortal {
  fn version(&self) -> u32 {
    self.portal.version()
  }

  async fn bind_shortcuts(&self, shortcuts: &[NewShortcut]) -> Result<usize, String> {
    match self
      .portal
      .bind_shortcuts(
        &self.session,
        shortcuts,
        None,
        BindShortcutsOptions::default(),
      )
      .await
    {
      Ok(request) => match request.response() {
        Ok(bound) => Ok(bound.shortcuts().len()),
        Err(err) => {
          tracing::info!("GlobalShortcuts bind_shortcuts response unavailable: {err}");
          Err(format!(
            "Inactive (bind cancelled or unavailable: {err} — use `kprompter ctl`)"
          ))
        }
      },
      Err(err) => {
        tracing::info!("GlobalShortcuts bind_shortcuts unavailable: {err}");
        Err(format!(
          "Inactive (bind failed: {err} — use `kprompter ctl`)"
        ))
      }
    }
  }

  async fn configure_shortcuts(&self) -> Result<(), String> {
    let version = self.portal.version();
    self
      .portal
      .configure_shortcuts(&self.session, None, ConfigureShortcutsOptions::default())
      .await
      .map_err(|err| {
        format!(
          "GlobalShortcuts configuration failed (portal v{version}): {err}. Use `kprompter ctl` or compositor settings."
        )
      })
  }

  async fn close_session(self) {
    let _ = self.session.close().await;
  }
}

async fn run_shortcuts_worker<P, S, F>(
  worker_control: &WakeControl,
  tx: calloop::channel::Sender<UiAction>,
  mut on_event: F,
  portal: P,
  activated_stream: S,
) where
  P: ShortcutsPortal,
  S: futures_util::Stream<Item = String>,
  F: FnMut(GlobalShortcutsEvent),
{
  let shortcuts: Vec<NewShortcut> = SHORTCUT_SPECS
    .iter()
    .map(|spec| {
      NewShortcut::new(spec.id, spec.description).preferred_trigger(spec.preferred_trigger)
    })
    .collect();

  enum BindStep {
    Bound(usize),
    Failed(String),
    Shutdown,
  }

  let bind_step = {
    let bind_fut = portal.bind_shortcuts(&shortcuts);
    let shutdown_fut = worker_control.wait_shutdown();
    futures_util::pin_mut!(bind_fut, shutdown_fut);
    match futures_util::future::select(bind_fut, shutdown_fut).await {
      Either::Left((Ok(count), _)) => BindStep::Bound(count),
      Either::Left((Err(reason), _)) => BindStep::Failed(reason),
      Either::Right(((), _)) => BindStep::Shutdown,
    }
  };

  if worker_control.is_shutdown() {
    portal.close_session().await;
    return;
  }

  match bind_step {
    BindStep::Bound(count) => {
      tracing::info!(count, "registered GlobalShortcuts portal bindings");
    }
    BindStep::Failed(reason) => {
      on_event(GlobalShortcutsEvent::Inactive(reason));
      portal.close_session().await;
      return;
    }
    BindStep::Shutdown => {
      portal.close_session().await;
      return;
    }
  }

  futures_util::pin_mut!(activated_stream);

  loop {
    if worker_control.is_shutdown() {
      break;
    }

    let next_activated = activated_stream.next();
    let next_control = worker_control.next_event();
    futures_util::pin_mut!(next_activated, next_control);

    match futures_util::future::select(next_activated, next_control).await {
      Either::Left((Some(shortcut_id), _)) => {
        if let Some(action) = shortcut_id_to_action(&shortcut_id) {
          if tx.send(action).is_err() {
            tracing::debug!("GlobalShortcuts UI action channel closed; exiting worker");
            break;
          }
        } else {
          tracing::debug!(shortcut_id = %shortcut_id, "ignoring unrecognized GlobalShortcuts ID");
        }
      }
      Either::Left((None, _)) => {
        tracing::info!("GlobalShortcuts Activated signal stream closed");
        if !worker_control.is_shutdown() {
          on_event(GlobalShortcutsEvent::Inactive(
            "Inactive (GlobalShortcuts signal stream closed — use `kprompter ctl`)".to_string(),
          ));
        }
        break;
      }
      Either::Right((WakeEvent::Shutdown, _)) => {
        break;
      }
      Either::Right((WakeEvent::Configure, _)) => {
        let cfg_fut = portal.configure_shortcuts();
        let shutdown_fut = worker_control.wait_shutdown();
        futures_util::pin_mut!(cfg_fut, shutdown_fut);

        match futures_util::future::select(cfg_fut, shutdown_fut).await {
          Either::Left((Ok(()), _)) => {
            tracing::info!("opened GlobalShortcuts portal configuration UI");
            if !worker_control.is_shutdown() {
              on_event(GlobalShortcutsEvent::ConfigureOpened);
            }
          }
          Either::Left((Err(reason), _)) => {
            tracing::info!(
              version = portal.version(),
              "GlobalShortcuts ConfigureShortcuts failed: {reason}"
            );
            if !worker_control.is_shutdown() {
              on_event(GlobalShortcutsEvent::ConfigureFailed(reason));
            }
          }
          Either::Right(((), _)) => break,
        }
      }
    }
  }

  portal.close_session().await;
}

#[cfg(test)]
mod tests {
  use std::collections::VecDeque;
  use std::pin::Pin;
  use std::sync::atomic::{AtomicBool, Ordering};
  use std::sync::{Arc, Mutex};
  use std::task::{Context, Poll, Waker};

  use super::*;

  struct MockPortal {
    version: u32,
    bind_result: Result<usize, String>,
    configure_results: Mutex<VecDeque<Result<(), String>>>,
    closed: Arc<AtomicBool>,
  }

  impl ShortcutsPortal for MockPortal {
    fn version(&self) -> u32 {
      self.version
    }

    async fn bind_shortcuts(&self, shortcuts: &[NewShortcut]) -> Result<usize, String> {
      assert_eq!(shortcuts.len(), SHORTCUT_SPECS.len());
      self.bind_result.clone()
    }

    async fn configure_shortcuts(&self) -> Result<(), String> {
      self
        .configure_results
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or(Ok(()))
    }

    async fn close_session(self) {
      self.closed.store(true, Ordering::Release);
    }
  }

  #[derive(Default)]
  struct MockActivatedInner {
    items: VecDeque<Option<String>>,
    waker: Option<Waker>,
  }

  #[derive(Clone, Default)]
  struct MockActivatedSender {
    inner: Arc<Mutex<MockActivatedInner>>,
  }

  impl MockActivatedSender {
    fn push(&self, item: Option<String>) {
      let waker = {
        let mut guard = self.inner.lock().unwrap();
        guard.items.push_back(item);
        guard.waker.take()
      };
      if let Some(waker) = waker {
        waker.wake();
      }
    }
  }

  struct MockActivatedStream {
    inner: Arc<Mutex<MockActivatedInner>>,
  }

  impl futures_util::Stream for MockActivatedStream {
    type Item = String;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
      let mut guard = self.inner.lock().unwrap();
      if let Some(item) = guard.items.pop_front() {
        Poll::Ready(item)
      } else {
        guard.waker = Some(cx.waker().clone());
        Poll::Pending
      }
    }
  }

  #[test]
  fn bind_failure_emits_inactive_event_and_closes_session() {
    let (tx, _rx) = calloop::channel::channel::<UiAction>();
    let control = WakeControl::default();
    let closed = Arc::new(AtomicBool::new(false));
    let portal = MockPortal {
      version: 2,
      bind_result: Err("Inactive (bind cancelled)".to_string()),
      configure_results: Mutex::new(VecDeque::new()),
      closed: Arc::clone(&closed),
    };
    let sender = MockActivatedSender::default();
    let stream = MockActivatedStream {
      inner: Arc::clone(&sender.inner),
    };
    let mut events = Vec::new();

    zbus::block_on(run_shortcuts_worker(
      &control,
      tx,
      |ev| events.push(ev),
      portal,
      stream,
    ));

    assert!(closed.load(Ordering::Acquire));
    assert_eq!(
      events,
      vec![GlobalShortcutsEvent::Inactive(
        "Inactive (bind cancelled)".to_string()
      )]
    );
  }

  #[test]
  fn activated_stream_dispatches_actions_and_emits_inactive_on_close() {
    let (tx, rx) = calloop::channel::channel::<UiAction>();
    let control = WakeControl::default();
    let closed = Arc::new(AtomicBool::new(false));
    let portal = MockPortal {
      version: 2,
      bind_result: Ok(SHORTCUT_SPECS.len()),
      configure_results: Mutex::new(VecDeque::new()),
      closed: Arc::clone(&closed),
    };
    let sender = MockActivatedSender::default();
    sender.push(Some("toggle-play".to_string()));
    sender.push(Some("unknown-id".to_string()));
    sender.push(Some("toggle-webcam".to_string()));
    sender.push(None);
    let stream = MockActivatedStream {
      inner: Arc::clone(&sender.inner),
    };
    let mut events = Vec::new();

    zbus::block_on(run_shortcuts_worker(
      &control,
      tx,
      |ev| events.push(ev),
      portal,
      stream,
    ));

    let actions: Vec<UiAction> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert_eq!(
      actions,
      vec![UiAction::TogglePlayPause, UiAction::ToggleWebcam]
    );
    assert!(closed.load(Ordering::Acquire));
    assert_eq!(events.len(), 1);
    assert!(matches!(
      &events[0],
      GlobalShortcutsEvent::Inactive(msg) if msg.contains("signal stream closed")
    ));
  }

  #[test]
  fn configure_requests_emit_opened_and_failed_and_shutdown_does_not_emit_inactive() {
    let (tx, _rx) = calloop::channel::channel::<UiAction>();
    let control = Arc::new(WakeControl::default());
    let closed = Arc::new(AtomicBool::new(false));
    let portal = MockPortal {
      version: 1,
      bind_result: Ok(SHORTCUT_SPECS.len()),
      configure_results: Mutex::new(VecDeque::from([
        Ok(()),
        Err("GlobalShortcuts configuration failed (portal v1): unsupported".to_string()),
      ])),
      closed: Arc::clone(&closed),
    };
    let sender = MockActivatedSender::default();
    let stream = MockActivatedStream {
      inner: Arc::clone(&sender.inner),
    };
    let events = Arc::new(Mutex::new(Vec::new()));
    let worker_events = Arc::clone(&events);
    let worker_control = Arc::clone(&control);

    let handle = std::thread::spawn(move || {
      zbus::block_on(run_shortcuts_worker(
        &worker_control,
        tx,
        move |ev| worker_events.lock().unwrap().push(ev),
        portal,
        stream,
      ));
    });

    control.request_configure();
    for _ in 0..100 {
      if !events.lock().unwrap().is_empty() {
        break;
      }
      std::thread::sleep(std::time::Duration::from_millis(5));
    }

    control.request_configure();
    for _ in 0..100 {
      if events.lock().unwrap().len() >= 2 {
        break;
      }
      std::thread::sleep(std::time::Duration::from_millis(5));
    }

    control.trigger_shutdown();
    handle.join().expect("worker must join cleanly");

    assert!(closed.load(Ordering::Acquire));
    assert_eq!(
      *events.lock().unwrap(),
      vec![
        GlobalShortcutsEvent::ConfigureOpened,
        GlobalShortcutsEvent::ConfigureFailed(
          "GlobalShortcuts configuration failed (portal v1): unsupported".to_string()
        ),
      ]
    );
  }
}
