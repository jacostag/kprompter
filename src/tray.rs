use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread::JoinHandle;

use thiserror::Error;

use crate::ui::UiAction;

const TRAY_ID: &str = "org.kprompter.Kprompter";
const TRAY_TITLE: &str = "Kprompter";

static TRAY_ICONS: LazyLock<Vec<ksni::Icon>> =
  LazyLock::new(|| vec![render_tray_icon_pixmap(24), render_tray_icon_pixmap(48)]);

/// Read-only runtime state synchronized into the `StatusNotifierItem` tray menu and tooltip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayStateSnapshot {
  pub overlay_visible: bool,
  pub is_playing: bool,
  pub click_through: bool,
  pub webcam_active: bool,
}

/// Resolved tray menu labels and toggle states derived from [`TrayStateSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuLabels {
  pub toggle_overlay: &'static str,
  pub toggle_play_pause: &'static str,
  pub click_through_label: &'static str,
  pub click_through_checked: bool,
  pub webcam_label: &'static str,
  pub webcam_checked: bool,
  pub open_setup: &'static str,
  pub quit: &'static str,
}

/// Errors returned while initializing the `StatusNotifierItem` tray icon service.
#[derive(Debug, Error)]
pub enum TrayError {
  #[error("D-Bus session error while starting tray icon: {0}")]
  Dbus(String),
  #[error("StatusNotifierWatcher registration failed: {0}")]
  Watcher(String),
  #[error("no StatusNotifierHost registered on this desktop session")]
  NoHost,
}

impl From<ksni::Error> for TrayError {
  fn from(err: ksni::Error) -> Self {
    match err {
      ksni::Error::Dbus(e) => Self::Dbus(e.to_string()),
      ksni::Error::Watcher(e) => Self::Watcher(e.to_string()),
      ksni::Error::WontShow => Self::NoHost,
      other => Self::Dbus(other.to_string()),
    }
  }
}

struct KprompterTray {
  tx: calloop::channel::Sender<UiAction>,
  snapshot: TrayStateSnapshot,
}

impl ksni::Tray for KprompterTray {
  fn id(&self) -> String {
    TRAY_ID.to_string()
  }

  fn category(&self) -> ksni::Category {
    ksni::Category::ApplicationStatus
  }

  fn status(&self) -> ksni::Status {
    ksni::Status::Active
  }

  fn title(&self) -> String {
    TRAY_TITLE.to_string()
  }

  fn icon_pixmap(&self) -> Vec<ksni::Icon> {
    TRAY_ICONS.clone()
  }

  fn tool_tip(&self) -> ksni::ToolTip {
    let description = match (self.snapshot.overlay_visible, self.snapshot.click_through) {
      (true, true) => "Overlay visible (Click-Through) — Middle-click for Settings",
      (true, false) => "Overlay visible — Middle-click for Settings",
      (false, _) => "Overlay hidden — Middle-click for Settings",
    };
    ksni::ToolTip {
      title: TRAY_TITLE.to_string(),
      description: description.to_string(),
      ..Default::default()
    }
  }

  fn activate(&mut self, _x: i32, _y: i32) {
    if let Err(err) = self.tx.send(UiAction::ToggleOverlayVisible) {
      tracing::warn!("failed to dispatch tray activate action: {err}");
    }
  }

  fn secondary_activate(&mut self, _x: i32, _y: i32) {
    if let Err(err) = self.tx.send(UiAction::OpenSetup) {
      tracing::warn!("failed to dispatch tray secondary_activate action: {err}");
    }
  }

  fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
    use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};

    let labels = build_tray_menu_labels(&self.snapshot);
    vec![
      StandardItem {
        label: labels.toggle_overlay.to_string(),
        activate: Box::new(|tray: &mut Self| {
          let _ = tray.tx.send(UiAction::ToggleOverlayVisible);
        }),
        ..Default::default()
      }
      .into(),
      StandardItem {
        label: labels.toggle_play_pause.to_string(),
        activate: Box::new(|tray: &mut Self| {
          let _ = tray.tx.send(UiAction::TogglePlayPause);
        }),
        ..Default::default()
      }
      .into(),
      CheckmarkItem {
        label: labels.click_through_label.to_string(),
        checked: labels.click_through_checked,
        activate: Box::new(|tray: &mut Self| {
          let _ = tray.tx.send(UiAction::ToggleClickThrough);
        }),
        ..Default::default()
      }
      .into(),
      CheckmarkItem {
        label: labels.webcam_label.to_string(),
        checked: labels.webcam_checked,
        activate: Box::new(|tray: &mut Self| {
          let _ = tray.tx.send(UiAction::ToggleWebcam);
        }),
        ..Default::default()
      }
      .into(),
      MenuItem::Separator,
      StandardItem {
        label: labels.open_setup.to_string(),
        activate: Box::new(|tray: &mut Self| {
          let _ = tray.tx.send(UiAction::OpenSetup);
        }),
        ..Default::default()
      }
      .into(),
      MenuItem::Separator,
      StandardItem {
        label: labels.quit.to_string(),
        activate: Box::new(|tray: &mut Self| {
          let _ = tray.tx.send(UiAction::Quit);
        }),
        ..Default::default()
      }
      .into(),
    ]
  }
}

#[derive(Default)]
struct TrayWorkerQueue {
  pending: Option<TrayStateSnapshot>,
  shutdown: bool,
}

struct TrayWorkerShared {
  queue: Mutex<TrayWorkerQueue>,
  cv: Condvar,
}

struct TrayUpdateWorker {
  shared: Arc<TrayWorkerShared>,
  thread: Option<JoinHandle<()>>,
}

impl TrayUpdateWorker {
  fn spawn<F>(mut apply: F) -> std::io::Result<Self>
  where
    F: FnMut(TrayStateSnapshot) + Send + 'static,
  {
    let shared = Arc::new(TrayWorkerShared {
      queue: Mutex::new(TrayWorkerQueue::default()),
      cv: Condvar::new(),
    });
    let worker_shared = Arc::clone(&shared);
    let thread = std::thread::Builder::new()
      .name("kprompter-tray-updater".to_string())
      .spawn(move || {
        loop {
          let next = {
            let mut guard = worker_shared
              .queue
              .lock()
              .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !guard.shutdown && guard.pending.is_none() {
              guard = worker_shared
                .cv
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if guard.shutdown {
              break;
            }
            guard.pending.take()
          };
          if let Some(snapshot) = next {
            apply(snapshot);
          }
        }
      })?;
    Ok(Self {
      shared,
      thread: Some(thread),
    })
  }

  fn enqueue(&self, snapshot: TrayStateSnapshot) {
    let mut guard = self
      .shared
      .queue
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.shutdown {
      return;
    }
    guard.pending = Some(snapshot);
    self.shared.cv.notify_one();
  }

  fn signal_shutdown(&self) {
    let mut guard = self
      .shared
      .queue
      .lock()
      .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.shutdown = true;
    guard.pending = None;
    self.shared.cv.notify_all();
  }

  fn shutdown(&mut self) {
    self.signal_shutdown();
    if let Some(thread) = self.thread.take() {
      let _ = thread.join();
    }
  }
}

impl Drop for TrayUpdateWorker {
  fn drop(&mut self) {
    self.shutdown();
  }
}

struct TrayGuard {
  handle: ksni::Handle<KprompterTray>,
  worker: TrayUpdateWorker,
}

impl Drop for TrayGuard {
  fn drop(&mut self) {
    self.worker.signal_shutdown();
    drop(self.handle.shutdown());
    self.worker.shutdown();
  }
}

/// Handle to the background `ksni` `StatusNotifierItem` service.
#[derive(Clone)]
pub struct TrayHandle {
  guard: Arc<TrayGuard>,
}

impl TrayHandle {
  /// Spawns the `StatusNotifierItem` service on D-Bus, forwarding clicks as [`UiAction`]s.
  pub fn spawn(
    tx: calloop::channel::Sender<UiAction>,
    initial: TrayStateSnapshot,
  ) -> Result<Self, TrayError> {
    use ksni::TrayMethods as _;

    let tray = KprompterTray {
      tx,
      snapshot: initial,
    };
    let handle = crate::render::block_on(tray.spawn())?;
    let worker_handle = handle.clone();
    let worker = match TrayUpdateWorker::spawn(move |snapshot| {
      let _ = crate::render::block_on(worker_handle.update(move |tray| {
        tray.snapshot = snapshot;
      }));
    }) {
      Ok(worker) => worker,
      Err(err) => {
        drop(handle.shutdown());
        return Err(TrayError::Dbus(format!(
          "failed to spawn tray update worker: {err}"
        )));
      }
    };
    Ok(Self {
      guard: Arc::new(TrayGuard { handle, worker }),
    })
  }

  /// Schedules a non-blocking coalesced tray menu/tooltip update from `snapshot`.
  pub fn update(&self, snapshot: TrayStateSnapshot) {
    self.guard.worker.enqueue(snapshot);
  }
}

/// Builds deterministic tray menu labels and checkmarks for `snapshot`.
pub fn build_tray_menu_labels(snapshot: &TrayStateSnapshot) -> TrayMenuLabels {
  TrayMenuLabels {
    toggle_overlay: if snapshot.overlay_visible {
      "Hide Overlay"
    } else {
      "Show Overlay"
    },
    toggle_play_pause: if snapshot.is_playing { "Pause" } else { "Play" },
    click_through_label: "Click-Through Mode",
    click_through_checked: snapshot.click_through,
    webcam_label: "Toggle Webcam",
    webcam_checked: snapshot.webcam_active,
    open_setup: "Open Settings…",
    quit: "Quit",
  }
}

/// Generates bundled monochrome ARGB32 icon pixmaps (network byte order) for Plasma panels.
#[cfg(test)]
pub(crate) fn build_tray_icon_pixmaps() -> Vec<ksni::Icon> {
  TRAY_ICONS.clone()
}

/// Renders the Prompter Glass app icon as premultiplied `wl_shm::Format::Argb8888` pixels
/// (native-endian `0xAARRGGBB`) for Wayland `xdg_toplevel_icon_v1` window icons.
pub fn render_app_icon_argb8888_premul(size: u32) -> Vec<u8> {
  let dim = size.max(1) as usize;
  let mut data = Vec::with_capacity(dim * dim * 4);
  let inv = 1.0 / (dim as f32);
  let aa = inv;

  for py in 0..dim {
    let ny = (py as f32 + 0.5) * inv;
    for px in 0..dim {
      let nx = (px as f32 + 0.5) * inv;
      let (a, r, g, b) = sample_tray_icon_pixel(nx, ny, aa);
      let af = f32::from(a) / 255.0;
      let r_pm = (f32::from(r) * af).round().clamp(0.0, 255.0) as u32;
      let g_pm = (f32::from(g) * af).round().clamp(0.0, 255.0) as u32;
      let b_pm = (f32::from(b) * af).round().clamp(0.0, 255.0) as u32;
      let pixel = (u32::from(a) << 24) | (r_pm << 16) | (g_pm << 8) | b_pm;
      data.extend_from_slice(&pixel.to_ne_bytes());
    }
  }

  data
}

fn render_tray_icon_pixmap(size: i32) -> ksni::Icon {
  let dim = size.max(1) as usize;
  let mut data = Vec::with_capacity(dim * dim * 4);
  let inv = 1.0 / (dim as f32);
  let aa = inv;

  for py in 0..dim {
    let ny = (py as f32 + 0.5) * inv;
    for px in 0..dim {
      let nx = (px as f32 + 0.5) * inv;
      let (a, r, g, b) = sample_tray_icon_pixel(nx, ny, aa);
      // StatusNotifierItem `IconPixmap` requires big-endian ARGB32 (network byte order).
      data.extend_from_slice(&[a, r, g, b]);
    }
  }

  ksni::Icon {
    width: size.max(1),
    height: size.max(1),
    data,
  }
}

fn sample_tray_icon_pixel(nx: f32, ny: f32, aa: f32) -> (u8, u8, u8, u8) {
  let dist = sdf_rounded_rect(nx, ny, 0.5, 0.5, 0.43, 0.43, 0.16);
  let badge_alpha = (0.5 - dist / aa).clamp(0.0, 1.0);
  if badge_alpha <= 0.0 {
    return (0, 0, 0, 0);
  }

  let border_thickness = 0.055;
  let rim_mix = ((dist + border_thickness) / aa + 0.5).clamp(0.0, 1.0);

  // Dark Breeze glass tile with metallic rim (matches Option 1 "Prompter Glass").
  let bg = lerp_rgb([42.0, 48.0, 54.0], [26.0, 29.0, 33.0], ny);
  let mut rgb = lerp_rgb(bg, [110.0, 120.0, 132.0], rim_mix);

  // Soft golden spotlight band behind active reading line.
  let band_cov = rect_coverage(nx, ny, 0.12, 0.36, 0.88, 0.54, aa);
  if band_cov > 0.0 {
    rgb = lerp_rgb(rgb, [255.0, 209.0, 102.0], band_cov * 0.18);
  }

  // Silver script lines above and below the reading line.
  let top_line = rect_coverage(nx, ny, 0.21, 0.23, 0.68, 0.31, aa);
  let mid_line = rect_coverage(nx, ny, 0.21, 0.41, 0.79, 0.50, aa);
  let bot_line = rect_coverage(nx, ny, 0.21, 0.58, 0.72, 0.65, aa);

  let context_cov = top_line.max(bot_line);
  if context_cov > 0.0 {
    rgb = lerp_rgb(rgb, [198.0, 206.0, 214.0], context_cov);
  }
  if mid_line > 0.0 {
    rgb = lerp_rgb(rgb, [255.0, 209.0, 102.0], mid_line);
  }

  // Breeze Blue voice-sync waveform bars along the bottom.
  let wave_bars = [
    (0.28_f32, 0.75_f32, 0.33_f32, 0.81_f32),
    (0.37, 0.72, 0.42, 0.84),
    (0.47, 0.70, 0.53, 0.86),
    (0.58, 0.72, 0.63, 0.84),
    (0.67, 0.75, 0.72, 0.81),
  ];
  let mut wave_cov = 0.0_f32;
  for (x0, y0, x1, y1) in wave_bars {
    wave_cov = wave_cov.max(rect_coverage(nx, ny, x0, y0, x1, y1, aa));
  }
  if wave_cov > 0.0 {
    rgb = lerp_rgb(rgb, [61.0, 174.0, 233.0], wave_cov);
  }

  let a = (badge_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
  let r = rgb[0].round().clamp(0.0, 255.0) as u8;
  let g = rgb[1].round().clamp(0.0, 255.0) as u8;
  let b = rgb[2].round().clamp(0.0, 255.0) as u8;
  (a, r, g, b)
}

fn sdf_rounded_rect(
  x: f32,
  y: f32,
  cx: f32,
  cy: f32,
  half_w: f32,
  half_h: f32,
  radius: f32,
) -> f32 {
  let dx = (x - cx).abs() - (half_w - radius);
  let dy = (y - cy).abs() - (half_h - radius);
  dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius
}

fn rect_coverage(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, aa: f32) -> f32 {
  let dx = (x0 - x).max(x - x1);
  let dy = (y0 - y).max(y - y1);
  let dist = dx.max(dy);
  (0.5 - dist / aa).clamp(0.0, 1.0)
}

fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
  let k = t.clamp(0.0, 1.0);
  [
    a[0] + (b[0] - a[0]) * k,
    a[1] + (b[1] - a[1]) * k,
    a[2] + (b[2] - a[2]) * k,
  ]
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::config::AppConfig;
  use crate::ui::UiAction;
  use crate::wayland::WaylandApp;

  #[test]
  fn build_tray_menu_labels_reflects_live_state() {
    let visible_paused = TrayStateSnapshot {
      overlay_visible: true,
      is_playing: false,
      click_through: false,
      webcam_active: false,
    };
    let labels_a = build_tray_menu_labels(&visible_paused);
    assert_eq!(labels_a.toggle_overlay, "Hide Overlay");
    assert_eq!(labels_a.toggle_play_pause, "Play");
    assert_eq!(labels_a.click_through_label, "Click-Through Mode");
    assert!(!labels_a.click_through_checked);
    assert_eq!(labels_a.webcam_label, "Toggle Webcam");
    assert!(!labels_a.webcam_checked);
    assert_eq!(labels_a.open_setup, "Open Settings…");
    assert_eq!(labels_a.quit, "Quit");

    let hidden_playing_ct = TrayStateSnapshot {
      overlay_visible: false,
      is_playing: true,
      click_through: true,
      webcam_active: true,
    };
    let labels_b = build_tray_menu_labels(&hidden_playing_ct);
    assert_eq!(labels_b.toggle_overlay, "Show Overlay");
    assert_eq!(labels_b.toggle_play_pause, "Pause");
    assert_eq!(labels_b.click_through_label, "Click-Through Mode");
    assert!(labels_b.click_through_checked);
    assert_eq!(labels_b.webcam_label, "Toggle Webcam");
    assert!(labels_b.webcam_checked);
    assert_eq!(labels_b.open_setup, "Open Settings…");
    assert_eq!(labels_b.quit, "Quit");
  }

  #[test]
  fn bundled_tray_icon_pixmap_has_valid_dimensions_and_argb32_byte_order() {
    let icons = build_tray_icon_pixmaps();
    assert!(
      !icons.is_empty(),
      "must provide at least one bundled ARGB32 icon pixmap"
    );

    for icon in &icons {
      assert!(icon.width >= 22 && icon.height >= 22);
      assert_eq!(icon.width, icon.height);
      let expected_bytes = (icon.width as usize) * (icon.height as usize) * 4;
      assert_eq!(icon.data.len(), expected_bytes);

      // Rounded-corner badge has transparent outer corner (alpha byte first in ARGB32).
      assert_eq!(icon.data[0], 0, "top-left corner alpha must be 0");

      // Active golden reading bar pixel has opaque warm amber ARGB32 values.
      let cx = (icon.width as usize) / 2;
      let gold_y = ((icon.height as f32) * 0.455) as usize;
      let gold_offset = (gold_y * (icon.width as usize) + cx) * 4;
      let a = icon.data[gold_offset];
      let r = icon.data[gold_offset + 1];
      let g = icon.data[gold_offset + 2];
      let b = icon.data[gold_offset + 3];
      assert_eq!(a, 255, "reading bar pixel must be fully opaque");
      assert!(
        r > 220 && g > 175 && b < 140,
        "reading bar pixel must be golden-amber in ARGB32 order, got ({a}, {r}, {g}, {b})"
      );

      // Center waveform bar pixel has opaque Breeze Blue ARGB32 values.
      let wave_y = ((icon.height as f32) * 0.78) as usize;
      let wave_offset = (wave_y * (icon.width as usize) + cx) * 4;
      let wa = icon.data[wave_offset];
      let wr = icon.data[wave_offset + 1];
      let wg = icon.data[wave_offset + 2];
      let wb = icon.data[wave_offset + 3];
      assert_eq!(wa, 255, "waveform pixel must be fully opaque");
      assert!(
        wb > 150 && wb > wr + 100 && wg > wr + 50,
        "waveform pixel must be Breeze Blue in ARGB32 order, got ({wa}, {wr}, {wg}, {wb})"
      );
    }
  }

  #[test]
  fn tray_state_snapshot_syncs_with_wayland_app_and_hide_exit_semantics() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    assert_eq!(
      app.tray_snapshot(),
      TrayStateSnapshot {
        overlay_visible: true,
        is_playing: false,
        click_through: false,
        webcam_active: false,
      }
    );

    app.handle_ui_action(UiAction::TogglePlayPause);
    assert_eq!(
      app.tray_snapshot(),
      TrayStateSnapshot {
        overlay_visible: true,
        is_playing: true,
        click_through: false,
        webcam_active: false,
      }
    );

    app.handle_ui_action(UiAction::ToggleClickThrough);
    assert_eq!(
      app.tray_snapshot(),
      TrayStateSnapshot {
        overlay_visible: true,
        is_playing: true,
        click_through: true,
        webcam_active: false,
      }
    );

    // Active countdown is also pausable via the tray's Pause action.
    app.handle_ui_action(UiAction::Reset {
      with_countdown: true,
    });
    assert!(app.tray_snapshot().is_playing);

    // With tray active (`has_tray = true`), hiding overlay keeps the app alive.
    app.set_has_tray_for_test(true);
    app.handle_ui_action(UiAction::ToggleOverlayVisible);
    assert!(!app.is_overlay_visible());
    assert!(!app.should_exit());
    assert_eq!(
      app.tray_snapshot(),
      TrayStateSnapshot {
        overlay_visible: false,
        is_playing: true,
        click_through: true,
        webcam_active: false,
      }
    );

    // Showing overlay again restores visibility without exiting.
    app.handle_ui_action(UiAction::ToggleOverlayVisible);
    assert!(app.is_overlay_visible());
    assert!(!app.should_exit());

    // Pressing Escape with tray active hides overlay without exiting.
    app.handle_key_shortcut(smithay_client_toolkit::seat::keyboard::Keysym::Escape);
    assert!(!app.is_overlay_visible());
    assert!(!app.should_exit());

    // Without tray (`has_tray = false`) and Setup closed, hiding overlay exits cleanly.
    let mut headless = WaylandApp::new_for_test(AppConfig::default());
    headless.handle_ui_action(UiAction::ToggleOverlayVisible);
    assert!(!headless.is_overlay_visible());
    assert!(headless.should_exit());

    // Without tray (`has_tray = false`) but Setup open, hiding overlay keeps app alive until Setup closes.
    let mut setup_only = WaylandApp::new_for_test(AppConfig::default());
    setup_only.handle_ui_action(UiAction::OpenSetup);
    setup_only.handle_ui_action(UiAction::ToggleOverlayVisible);
    assert!(!setup_only.is_overlay_visible());
    assert!(!setup_only.should_exit());
    setup_only.handle_ui_action(UiAction::CloseSetup);
    assert!(!setup_only.is_setup_open());
    assert!(setup_only.should_exit());

    // Loading a new script resets playback to Paused, updating snapshot `is_playing` to false.
    let mut with_script = WaylandApp::new_for_test(AppConfig::default());
    with_script.handle_ui_action(UiAction::TogglePlayPause);
    assert!(with_script.tray_snapshot().is_playing);
    with_script.load_script_text("# Fresh Script\nHello.".to_string(), None);
    assert!(!with_script.tray_snapshot().is_playing);
  }

  #[test]
  fn ksni_tray_trait_dispatches_activate_and_all_menu_actions_over_channel() {
    use ksni::{MenuItem, Tray};

    let (tx, rx) = calloop::channel::channel::<UiAction>();
    let mut tray = KprompterTray {
      tx,
      snapshot: TrayStateSnapshot {
        overlay_visible: true,
        is_playing: false,
        click_through: false,
        webcam_active: false,
      },
    };

    assert_eq!(tray.id(), "org.kprompter.Kprompter");
    assert_eq!(tray.title(), "Kprompter");
    assert_eq!(tray.category(), ksni::Category::ApplicationStatus);
    assert_eq!(tray.status(), ksni::Status::Active);
    assert!(!tray.icon_pixmap().is_empty());
    assert_eq!(
      tray.tool_tip().description,
      "Overlay visible — Middle-click for Settings"
    );

    tray.activate(12, 34);
    assert_eq!(rx.try_recv().ok(), Some(UiAction::ToggleOverlayVisible));

    tray.secondary_activate(12, 34);
    assert_eq!(rx.try_recv().ok(), Some(UiAction::OpenSetup));

    let menu = tray.menu();
    assert_eq!(menu.len(), 8);

    match &menu[0] {
      MenuItem::Standard(item) => {
        assert_eq!(item.label, "Hide Overlay");
        (item.activate)(&mut tray);
      }
      other => panic!("expected StandardItem at index 0, got {other:?}"),
    }
    match &menu[1] {
      MenuItem::Standard(item) => {
        assert_eq!(item.label, "Play");
        (item.activate)(&mut tray);
      }
      other => panic!("expected StandardItem at index 1, got {other:?}"),
    }
    match &menu[2] {
      MenuItem::Checkmark(item) => {
        assert_eq!(item.label, "Click-Through Mode");
        assert!(!item.checked);
        (item.activate)(&mut tray);
      }
      other => panic!("expected CheckmarkItem at index 2, got {other:?}"),
    }
    match &menu[3] {
      MenuItem::Checkmark(item) => {
        assert_eq!(item.label, "Toggle Webcam");
        assert!(!item.checked);
        (item.activate)(&mut tray);
      }
      other => panic!("expected CheckmarkItem at index 3, got {other:?}"),
    }
    assert!(matches!(menu[4], MenuItem::Separator));
    match &menu[5] {
      MenuItem::Standard(item) => {
        assert_eq!(item.label, "Open Settings…");
        (item.activate)(&mut tray);
      }
      other => panic!("expected StandardItem at index 5, got {other:?}"),
    }
    assert!(matches!(menu[6], MenuItem::Separator));
    match &menu[7] {
      MenuItem::Standard(item) => {
        assert_eq!(item.label, "Quit");
        (item.activate)(&mut tray);
      }
      other => panic!("expected StandardItem at index 7, got {other:?}"),
    }

    let dispatched: Vec<UiAction> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert_eq!(
      dispatched,
      vec![
        UiAction::ToggleOverlayVisible,
        UiAction::TogglePlayPause,
        UiAction::ToggleClickThrough,
        UiAction::ToggleWebcam,
        UiAction::OpenSetup,
        UiAction::Quit,
      ]
    );

    tray.snapshot = TrayStateSnapshot {
      overlay_visible: false,
      is_playing: true,
      click_through: true,
      webcam_active: true,
    };
    assert_eq!(
      tray.tool_tip().description,
      "Overlay hidden — Middle-click for Settings"
    );
    let updated_menu = tray.menu();
    match &updated_menu[0] {
      MenuItem::Standard(item) => assert_eq!(item.label, "Show Overlay"),
      other => panic!("expected StandardItem, got {other:?}"),
    }
    match &updated_menu[1] {
      MenuItem::Standard(item) => assert_eq!(item.label, "Pause"),
      other => panic!("expected StandardItem, got {other:?}"),
    }
    match &updated_menu[2] {
      MenuItem::Checkmark(item) => assert!(item.checked),
      other => panic!("expected CheckmarkItem, got {other:?}"),
    }
    match &updated_menu[3] {
      MenuItem::Checkmark(item) => assert!(item.checked),
      other => panic!("expected CheckmarkItem, got {other:?}"),
    }
  }

  #[test]
  fn tray_update_worker_is_non_blocking_coalesces_snapshots_and_shuts_down_cleanly() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let (started_tx, started_rx) = mpsc::channel::<TrayStateSnapshot>();
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<TrayStateSnapshot>();

    let mut worker = TrayUpdateWorker::spawn(move |snapshot| {
      let _ = started_tx.send(snapshot);
      let _ = gate_rx.recv();
      let _ = done_tx.send(snapshot);
    })
    .expect("worker thread must spawn");

    let s1 = TrayStateSnapshot {
      overlay_visible: true,
      is_playing: false,
      click_through: false,
      webcam_active: false,
    };
    let s2 = TrayStateSnapshot {
      overlay_visible: true,
      is_playing: true,
      click_through: false,
      webcam_active: true,
    };
    let s3 = TrayStateSnapshot {
      overlay_visible: true,
      is_playing: true,
      click_through: true,
      webcam_active: true,
    };
    let s4 = TrayStateSnapshot {
      overlay_visible: false,
      is_playing: false,
      click_through: true,
      webcam_active: false,
    };

    worker.enqueue(s1);
    assert_eq!(
      started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker should start processing s1"),
      s1
    );

    // While `apply(s1)` is stalled on `gate_rx`, enqueueing s2..s4 must return immediately and coalesce.
    let t0 = Instant::now();
    worker.enqueue(s2);
    worker.enqueue(s3);
    worker.enqueue(s4);
    assert!(
      t0.elapsed() < Duration::from_millis(50),
      "enqueue must not block while D-Bus update stalls"
    );

    // Unblock s1 and allow s4 to proceed.
    gate_tx.send(()).unwrap();
    assert_eq!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap(), s1);

    assert_eq!(
      started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker should deliver latest coalesced snapshot s4"),
      s4
    );
    gate_tx.send(()).unwrap();
    assert_eq!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap(), s4);
    assert!(
      started_rx.try_recv().is_err(),
      "intermediate snapshots s2/s3 must have been coalesced"
    );

    // Shutdown & join completes cleanly while worker is idle.
    worker.shutdown();
    assert!(worker.thread.is_none());
  }
}
