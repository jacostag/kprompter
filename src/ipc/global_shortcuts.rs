use ashpd::desktop::CreateSessionOptions;
use ashpd::desktop::global_shortcuts::{
  BindShortcutsOptions, ConfigureShortcutsOptions, GlobalShortcuts, NewShortcut,
};
use futures_util::StreamExt as _;
use futures_util::future::Either;

use crate::ipc::{IpcError, IpcWorker, WakeEvent};
use crate::ui::UiAction;

/// Static descriptor for a registered XDG `GlobalShortcuts` portal binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutSpec {
  pub id: &'static str,
  pub description: &'static str,
  pub preferred_trigger: &'static str,
}

/// The 8 global shortcuts registered by Kprompter with `org.freedesktop.portal.GlobalShortcuts`.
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
    _ => None,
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
    let worker = IpcWorker::spawn("kprompter-shortcuts", move |worker_control, ready_tx| {
      zbus::block_on(async move {
        let portal = match GlobalShortcuts::new().await {
          Ok(portal) => portal,
          Err(err) => {
            tracing::info!("GlobalShortcuts portal unavailable: {err}");
            let _ = ready_tx.send(Err(IpcError::Portal(err.to_string())));
            return;
          }
        };

        let session = match portal.create_session(CreateSessionOptions::default()).await {
          Ok(session) => session,
          Err(err) => {
            tracing::info!("GlobalShortcuts CreateSession failed: {err}");
            let _ = ready_tx.send(Err(IpcError::Portal(err.to_string())));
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

        let shortcuts: Vec<NewShortcut> = SHORTCUT_SPECS
          .iter()
          .map(|spec| {
            NewShortcut::new(spec.id, spec.description).preferred_trigger(spec.preferred_trigger)
          })
          .collect();

        let bind_ok = {
          let bind_fut =
            portal.bind_shortcuts(&session, &shortcuts, None, BindShortcutsOptions::default());
          let shutdown_fut = worker_control.wait_shutdown();
          futures_util::pin_mut!(bind_fut, shutdown_fut);
          match futures_util::future::select(bind_fut, shutdown_fut).await {
            Either::Left((Ok(request), _)) => match request.response() {
              Ok(bound) => {
                tracing::info!(
                  count = bound.shortcuts().len(),
                  "registered GlobalShortcuts portal bindings"
                );
                true
              }
              Err(err) => {
                tracing::info!("GlobalShortcuts bind_shortcuts response unavailable: {err}");
                false
              }
            },
            Either::Left((Err(err), _)) => {
              tracing::info!("GlobalShortcuts bind_shortcuts unavailable: {err}");
              false
            }
            Either::Right(((), _)) => false,
          }
        };

        if !bind_ok || worker_control.is_shutdown() {
          let _ = session.close().await;
          return;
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
            Either::Left((Some(activated), _)) => {
              let shortcut_id = activated.shortcut_id();
              if let Some(action) = shortcut_id_to_action(shortcut_id) {
                if tx.send(action).is_err() {
                  tracing::debug!("GlobalShortcuts UI action channel closed; exiting worker");
                  break;
                }
              } else {
                tracing::debug!(shortcut_id, "ignoring unrecognized GlobalShortcuts ID");
              }
            }
            Either::Left((None, _)) => {
              tracing::info!("GlobalShortcuts Activated signal stream closed");
              break;
            }
            Either::Right((WakeEvent::Shutdown, _)) => {
              break;
            }
            Either::Right((WakeEvent::Configure, _)) => {
              let cfg_fut =
                portal.configure_shortcuts(&session, None, ConfigureShortcutsOptions::default());
              let shutdown_fut = worker_control.wait_shutdown();
              futures_util::pin_mut!(cfg_fut, shutdown_fut);

              match futures_util::future::select(cfg_fut, shutdown_fut).await {
                Either::Left((Ok(()), _)) => {
                  tracing::info!("opened GlobalShortcuts portal configuration UI");
                }
                Either::Left((Err(err), _)) => {
                  tracing::info!(
                    version = portal.version(),
                    "GlobalShortcuts ConfigureShortcuts failed: {err}"
                  );
                }
                Either::Right(((), _)) => break,
              }
            }
          }
        }

        let _ = session.close().await;
      });
    })?;

    Ok(Self { worker })
  }

  /// Requests the desktop portal to open its global shortcut configuration dialog.
  pub fn request_configure(&self) {
    self.worker.control().request_configure();
  }
}
