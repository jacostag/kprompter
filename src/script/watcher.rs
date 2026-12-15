use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

const DEBOUNCE_WINDOW: Duration = Duration::from_millis(120);

enum WatchSignal {
  Changed,
  Stop,
}

/// Watches the parent directory of a script file to support atomic editor saves with debouncing.
pub struct ScriptWatcher {
  watcher: Option<RecommendedWatcher>,
  signal_tx: Sender<WatchSignal>,
  debounce_thread: Option<JoinHandle<()>>,
}

impl ScriptWatcher {
  /// Starts watching `path`'s parent directory non-recursively and invokes `on_change` after a ~120ms debounce.
  pub fn start(
    path: PathBuf,
    on_change: impl Fn(PathBuf) + Send + 'static,
  ) -> notify::Result<ScriptWatcher> {
    let file_name = path
      .file_name()
      .map(|name| name.to_os_string())
      .ok_or_else(|| notify::Error::generic("script path must have a file name"))?;

    let watch_dir = match path.parent() {
      Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
      _ => Path::new(".").to_path_buf(),
    };

    let (signal_tx, signal_rx) = mpsc::channel::<WatchSignal>();
    let event_tx = signal_tx.clone();
    let target_path = path.clone();

    let debounce_thread = thread::Builder::new()
      .name("kprompter-script-watcher".to_string())
      .spawn(move || run_debounce_loop(signal_rx, target_path, on_change))
      .map_err(notify::Error::io)?;

    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
      let Ok(event) = res else {
        return;
      };
      if !matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_)) {
        return;
      }
      let matches_target = event
        .paths
        .iter()
        .any(|p| p.file_name() == Some(file_name.as_os_str()));
      if matches_target {
        let _ = event_tx.send(WatchSignal::Changed);
      }
    })?;

    if let Err(err) = watcher.watch(&watch_dir, RecursiveMode::NonRecursive) {
      let _ = signal_tx.send(WatchSignal::Stop);
      let _ = debounce_thread.join();
      return Err(err);
    }

    Ok(Self {
      watcher: Some(watcher),
      signal_tx,
      debounce_thread: Some(debounce_thread),
    })
  }
}

impl Drop for ScriptWatcher {
  fn drop(&mut self) {
    // Drop the underlying notify watcher first so no new signals arrive during shutdown.
    self.watcher.take();
    let _ = self.signal_tx.send(WatchSignal::Stop);
    if let Some(handle) = self.debounce_thread.take() {
      let _ = handle.join();
    }
  }
}

fn run_debounce_loop(
  rx: mpsc::Receiver<WatchSignal>,
  target_path: PathBuf,
  on_change: impl Fn(PathBuf),
) {
  while let Ok(signal) = rx.recv() {
    match signal {
      WatchSignal::Stop => return,
      WatchSignal::Changed => {
        let mut deadline = Instant::now() + DEBOUNCE_WINDOW;
        loop {
          let remaining = deadline.saturating_duration_since(Instant::now());
          if remaining.is_zero() {
            on_change(target_path.clone());
            break;
          }
          match rx.recv_timeout(remaining) {
            Ok(WatchSignal::Changed) => {
              // Coalesce multi-step atomic saves (write tmp + rename) into a single reload.
              deadline = Instant::now() + DEBOUNCE_WINDOW;
            }
            Ok(WatchSignal::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
              on_change(target_path.clone());
              break;
            }
          }
        }
      }
    }
  }
}
