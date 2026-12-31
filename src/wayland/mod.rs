pub mod blur;
pub mod drag;
pub mod fractional_scale;
pub mod input_region;

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use calloop::channel::{self, Sender};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, PostAction, RegistrationToken};
use smithay_client_toolkit::compositor::{
  CompositorHandler, CompositorState, FrameCallbackData, Region,
};
use smithay_client_toolkit::data_device_manager::DataDeviceManagerState;
use smithay_client_toolkit::data_device_manager::data_device::{DataDevice, DataDeviceHandler};
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client as wayland_client;
use smithay_client_toolkit::reexports::protocols as wayland_protocols;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState, SimpleGlobal};
use smithay_client_toolkit::seat::keyboard::{
  KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{
  BTN_LEFT, CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
  Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
  LayerSurfaceConfigure,
};
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::XdgSurface as _;
use smithay_client_toolkit::shell::xdg::window::{
  Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shm::slot::{Buffer as ShmBuffer, SlotPool};
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use thiserror::Error;
use wayland_client::globals::{BindError, GlobalError, registry_queue_init};
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, Dispatch, DispatchError, Proxy, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::{
  self, WpFractionalScaleV1,
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::shell::client::xdg_toplevel;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1;
use wayland_protocols::xdg::toplevel_icon::v1::client::xdg_toplevel_icon_v1::XdgToplevelIconV1;
use wayland_protocols_plasma::blur::client::org_kde_kwin_blur::OrgKdeKwinBlur;
use wayland_protocols_plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager;

use crate::audio::{AudioCaptureHandle, AudioConsumer, AudioDeviceInfo, VuMeterAtomic};
use crate::config::{AppConfig, OverlayGeometry, ShellMode, WebcamMode};
use crate::ipc::dbus_service::DbusControlHandle;
use crate::ipc::global_shortcuts::{GlobalShortcutsEvent, GlobalShortcutsHandle};
use crate::ipc::{AppStatusSnapshot, SharedAppStatus};
use crate::playback::{PlaybackController, PlaybackMode, PlaybackState};
use crate::render::egui_bridge::{
  EguiSurfaceBridge, PreparedEguiFrame, egui_cursor_to_sctk, sctk_button_to_egui,
  sctk_modifiers_to_egui, sctk_scroll_to_egui,
};
use crate::render::overlay::{OverlayFrameParams, OverlayRenderer};
use crate::render::webcam::{WebcamDrawParams, WebcamRenderer};
use crate::render::{
  ConfiguredSurface, RawDisplayHandle, RawWindowHandle, RenderError, WgpuContext,
};
use crate::script::{ScriptDocument, ScriptWatcher, parse_markdown_with_language, reanchor_cursor};
use crate::speech::{
  DownloadProgress, DownloadStage, ModelManager, SharedCursorState, SpeechCommand,
  SpeechWorkerHandle,
};
use crate::tray::{TrayHandle, TrayStateSnapshot, render_app_icon_argb8888_premul};
use crate::ui::{
  HudSnapshot, SettingsSection, SetupUiState, UiAction, copy_clipboard_text, draw_overlay_hud,
  draw_setup_ui, file_uri_to_path, open_markdown_file_dialog, read_clipboard_text,
};
use crate::video::{VideoCaptureHandle, VideoDeviceInfo, VideoError, VideoFrameSlot};

use blur::{KwinBlurState, should_enable_kwin_blur};
use drag::{DragMode, DragResizeController};
use fractional_scale::FractionalScale;
use input_region::{InputRegionState, RectI32};

const APP_ID: &str = "org.kprompter.Kprompter";
const APP_TITLE: &str = "Kprompter";
const SETUP_TITLE: &str = "Kprompter Settings";
const SETUP_DEFAULT_WIDTH: u32 = 840;
const SETUP_DEFAULT_HEIGHT: u32 = 620;
const SETUP_MIN_WIDTH: u32 = 440;
const SETUP_MIN_HEIGHT: u32 = 380;
const STATUS_MESSAGE_TIMEOUT: Duration = Duration::from_secs(5);
const CAMERA_TITLE: &str = "Kprompter Camera";
const CAMERA_DEFAULT_WIDTH: u32 = 640;
const CAMERA_DEFAULT_HEIGHT: u32 = 360;
const CAMERA_MIN_WIDTH: u32 = 240;
const CAMERA_MIN_HEIGHT: u32 = 135;
const SCROLL_NOTCH_PX: f32 = 48.0;
const TIMER_INTERVAL: Duration = Duration::from_millis(33);
const SPRING_SETTLE_DURATION: Duration = Duration::from_millis(750);
const OCCLUDED_FRAME_TIMEOUT: Duration = Duration::from_millis(60);
const LAYER_CLOSED_GRACE_PERIOD: Duration = Duration::from_millis(150);
const CONFIG_SAVE_DEBOUNCE: Duration = Duration::from_millis(300);
const SPEECH_RESTART_DEBOUNCE: Duration = Duration::from_millis(350);
const AUDIO_RING_CAPACITY: usize = 32_000;
const DOWNLOAD_PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(50);

/// Summary metadata for a connected Wayland `wl_output` used for monitor pinning and Setup UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputInfo {
  pub name: String,
  pub description: String,
  pub logical_size: (u32, u32),
}

/// Active Wayland shell role backing the teleprompter overlay window.
#[derive(Debug)]
pub enum OverlayShell {
  Layer(LayerSurface),
  Xdg(Window),
}

impl OverlayShell {
  /// Returns the underlying Wayland surface for this overlay shell.
  pub fn wl_surface(&self) -> &wl_surface::WlSurface {
    match self {
      Self::Layer(layer) => layer.wl_surface(),
      Self::Xdg(window) => window.wl_surface(),
    }
  }

  /// Commits pending double-buffered state to the Wayland surface.
  pub fn commit(&self) {
    match self {
      Self::Layer(layer) => layer.commit(),
      Self::Xdg(window) => window.commit(),
    }
  }
}

/// Errors returned while initializing or running the Wayland event loop.
#[derive(Debug, Error)]
pub enum AppError {
  #[error("failed to connect to Wayland compositor: {0}")]
  Connect(#[from] wayland_client::ConnectError),
  #[error("failed to enumerate Wayland globals: {0}")]
  GlobalList(#[from] GlobalError),
  #[error("failed to bind required Wayland global: {0}")]
  Bind(#[from] BindError),
  #[error("Wayland dispatch error: {0}")]
  Dispatch(#[from] DispatchError),
  #[error("event loop error: {0}")]
  EventLoop(String),
  #[error("GPU renderer error: {0}")]
  Render(#[from] RenderError),
  #[error("Wayland compositor provides neither wlr-layer-shell nor xdg-shell")]
  NoShellAvailable,
  #[error("I/O error: {0}")]
  Io(#[from] std::io::Error),
}

/// Selects the target output index from `outputs`, preferring `pinned_name` and falling back to `0`.
///
/// Returns `None` when `outputs` is empty, without mutating any caller configuration.
pub fn select_output(outputs: &[OutputInfo], pinned_name: Option<&str>) -> Option<usize> {
  if outputs.is_empty() {
    return None;
  }
  if let Some(pinned) = pinned_name
    && let Some(idx) = outputs.iter().position(|out| out.name == pinned)
  {
    return Some(idx);
  }
  Some(0)
}

#[derive(Debug)]
struct OwnedViewport(WpViewport);

impl Drop for OwnedViewport {
  fn drop(&mut self) {
    self.0.destroy();
  }
}

#[derive(Debug)]
struct OwnedFractionalScale(WpFractionalScaleV1);

impl Drop for OwnedFractionalScale {
  fn drop(&mut self) {
    self.0.destroy();
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceScaleTag(u64);

#[derive(Debug)]
enum PointerWrapper {
  Themed(ThemedPointer),
  Plain(wl_pointer::WlPointer),
}

impl PointerWrapper {
  fn wl_pointer(&self) -> &wl_pointer::WlPointer {
    match self {
      Self::Themed(themed) => themed.pointer(),
      Self::Plain(ptr) => ptr,
    }
  }
}

impl Drop for PointerWrapper {
  fn drop(&mut self) {
    if let Self::Plain(ptr) = self
      && ptr.version() >= 3
    {
      ptr.release();
    }
  }
}

#[derive(Debug)]
struct SeatObject {
  seat: wl_seat::WlSeat,
  keyboard: Option<wl_keyboard::WlKeyboard>,
  pointer: Option<PointerWrapper>,
  data_device: Option<DataDevice>,
}

struct PendingDndOffer {
  offer: DragOffer,
  data: Vec<u8>,
  token: Option<RegistrationToken>,
}

struct TrackedOutput {
  info: OutputInfo,
  wl_output: wl_output::WlOutput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClosedResolution {
  Idle,
  Pending,
  Expired,
}

/// Tracks active and recently-closed layer-shell outputs across `closed` / `output_destroyed` orderings.
#[derive(Debug)]
struct LayerLifecycleState<O> {
  active_output: Option<O>,
  pending_closed_output: Option<O>,
  pending_closed_deadline: Option<Instant>,
}

impl<O> Default for LayerLifecycleState<O> {
  fn default() -> Self {
    Self {
      active_output: None,
      pending_closed_output: None,
      pending_closed_deadline: None,
    }
  }
}

impl<O: PartialEq + Clone> LayerLifecycleState<O> {
  fn on_surface_created(&mut self, output: Option<O>) {
    self.active_output = output;
    self.pending_closed_output = None;
    self.pending_closed_deadline = None;
  }

  fn on_surface_destroyed(&mut self) {
    self.active_output = None;
  }

  fn on_layer_closed(&mut self, now: Instant, grace: Duration) {
    if let Some(active) = self.active_output.take() {
      self.pending_closed_output = Some(active);
    }
    self.pending_closed_deadline = Some(now + grace);
  }

  fn on_output_destroyed(&mut self, destroyed: &O) -> bool {
    let matches_active = self.active_output.as_ref() == Some(destroyed);
    let matches_pending = self.pending_closed_output.as_ref() == Some(destroyed);
    if matches_active {
      self.active_output = None;
    }
    if matches_pending {
      self.pending_closed_output = None;
      self.pending_closed_deadline = None;
    }
    matches_active || matches_pending
  }

  fn poll_closed_timeout(&mut self, now: Instant) -> ClosedResolution {
    let Some(deadline) = self.pending_closed_deadline else {
      return ClosedResolution::Idle;
    };
    if now < deadline {
      ClosedResolution::Pending
    } else {
      self.pending_closed_output = None;
      self.pending_closed_deadline = None;
      ClosedResolution::Expired
    }
  }
}

enum UiAsyncEvent {
  FileDialogResult(Result<Option<PathBuf>, String>),
  ClipboardScriptPaste(Result<String, String>),
  ClipboardEguiPaste(Result<String, String>),
  AudioSourcesRefreshed(Vec<AudioDeviceInfo>),
  ModelDownloadProgress(DownloadProgress),
  ModelDownloadFinished {
    model_id: String,
    result: Result<PathBuf, String>,
  },
  ModelVerifyFinished {
    model_id: String,
    result: Result<bool, String>,
  },
  VideoDevicesRefreshed(Vec<VideoDeviceInfo>),
  WebcamStartResult {
    generation: u64,
    slot: Arc<VideoFrameSlot>,
    result: Result<VideoCaptureHandle, VideoError>,
  },
  GlobalShortcutsEvent(GlobalShortcutsEvent),
}

/// On-demand `xdg_toplevel` Setup/Settings window owning its Wayland surface, GPU swapchain, and `egui` bridge.
///
/// Drops `ConfiguredSurface` and `EguiSurfaceBridge` strictly before its underlying `Window` (`wl_surface`).
pub struct SetupWindow {
  // GPU swapchain and egui renderer MUST drop before protocol add-ons and `window` (`wl_surface`).
  gpu_surface: Option<ConfiguredSurface>,
  bridge: EguiSurfaceBridge,
  viewport: Option<OwnedViewport>,
  fractional_scale: Option<OwnedFractionalScale>,
  window: Window,

  scale: FractionalScale,
  scale_tag: u64,
  logical_size: (u32, u32),
  configured: bool,
  size_dirty: bool,
  is_resizing: bool,
  frame_pending: bool,
  frame_callback_queued: bool,
  needs_redraw: bool,
  keyboard_focus: bool,
  pointer_inside: bool,
  last_render_at: Instant,
  last_vu_tick: Instant,
  render_retry_after: Option<Instant>,
  state: SetupUiState,
}

impl SetupWindow {
  /// Returns the underlying `wl_surface` backing this Setup window.
  pub fn wl_surface(&self) -> &wl_surface::WlSurface {
    self.window.wl_surface()
  }
}

/// On-demand standalone `xdg_toplevel` camera monitor window (`WebcamMode::Detached`).
///
/// Drops `WebcamRenderer` and `ConfiguredSurface` strictly before its underlying `Window` (`wl_surface`).
pub struct CameraWindow {
  // GPU renderer and swapchain MUST drop before protocol add-ons and `window` (`wl_surface`).
  webcam_renderer: Option<WebcamRenderer>,
  gpu_surface: Option<ConfiguredSurface>,
  viewport: Option<OwnedViewport>,
  fractional_scale: Option<OwnedFractionalScale>,
  window: Window,

  scale: FractionalScale,
  scale_tag: u64,
  logical_size: (u32, u32),
  configured: bool,
  size_dirty: bool,
  is_resizing: bool,
  frame_pending: bool,
  frame_callback_queued: bool,
  needs_redraw: bool,
  last_render_at: Instant,
  render_retry_after: Option<Instant>,
}

impl CameraWindow {
  /// Returns the underlying `wl_surface` backing this Camera window.
  pub fn wl_surface(&self) -> &wl_surface::WlSurface {
    self.window.wl_surface()
  }
}

/// Wayland runtime resources ordered strictly for safe protocol/GPU teardown.
struct WaylandRuntime {
  // GPU swapchain surface & renderers MUST drop before their underlying `wl_surface` (`shell`).
  overlay_gpu: Option<ConfiguredSurface>,
  overlay_renderer: Option<OverlayRenderer>,
  webcam_renderer: Option<WebcamRenderer>,
  webcam_renderer_format: Option<wgpu::TextureFormat>,
  overlay_hud: Option<RefCell<EguiSurfaceBridge>>,
  overlay_hud_format: Option<wgpu::TextureFormat>,
  // Protocol add-on objects MUST drop before their associated `wl_surface`.
  viewport: Option<OwnedViewport>,
  fractional_scale: Option<OwnedFractionalScale>,
  blur_state: KwinBlurState,
  shell: Option<OverlayShell>,

  // On-demand Setup and Detached Camera windows (GPU surfaces/renderers drop before `Window`).
  setup_window: Option<SetupWindow>,
  camera_window: Option<CameraWindow>,

  // GPU context MUST drop after all surfaces/renderers and before `conn`.
  wgpu: WgpuContext,

  // Seat objects and pending DnD pipes drop before globals and connection.
  seats: Vec<SeatObject>,
  dnd_offers: Vec<PendingDndOffer>,
  script_watcher: Option<ScriptWatcher>,
  tray: Option<TrayHandle>,
  last_tray_snapshot: Option<TrayStateSnapshot>,
  dbus_control: Option<DbusControlHandle>,
  global_shortcuts: Option<GlobalShortcutsHandle>,
  reload_tx: Sender<PathBuf>,
  action_tx: Sender<UiAction>,
  async_tx: Sender<UiAsyncEvent>,
  playback_timer_armed: bool,
  config_save_timer_armed: bool,
  speech_restart_timer_armed: bool,

  // Bound Wayland globals & SCTK state trackers.
  registry_state: RegistryState,
  compositor: CompositorState,
  output_state: OutputState,
  seat_state: SeatState,
  shm: Option<Shm>,
  layer_shell: Option<LayerShell>,
  xdg_shell: Option<XdgShell>,
  data_device_manager: Option<DataDeviceManagerState>,
  viewporter: Option<SimpleGlobal<WpViewporter, 1>>,
  fractional_scale_manager: Option<SimpleGlobal<WpFractionalScaleManagerV1, 1>>,
  blur_manager: Option<SimpleGlobal<OrgKdeKwinBlurManager, 1>>,
  toplevel_icon_manager: Option<SimpleGlobal<XdgToplevelIconManagerV1, 1>>,
  app_toplevel_icon: Option<AppToplevelIcon>,

  tracked_outputs: Vec<TrackedOutput>,
  layer_lifecycle: LayerLifecycleState<wl_output::WlOutput>,
  active_output_name: Option<String>,
  current_interactivity: Option<KeyboardInteractivity>,
  current_cursor: Option<CursorIcon>,
  hud_cursor: egui::CursorIcon,
  egui_modifiers: egui::Modifiers,
  surface_serial: u64,
  active_scale_tag: u64,

  initialized: bool,
  configured: bool,
  frame_pending: bool,
  frame_callback_queued: bool,
  resize_awaiting_configure: bool,
  xdg_was_resizing: bool,
  render_retry_after: Option<Instant>,
  last_render_at: Instant,

  qh: QueueHandle<WaylandApp>,
  loop_handle: LoopHandle<'static, WaylandApp>,
  conn: Connection,
}

/// Main Wayland application controller driving the dual-shell overlay, playback, and live reload.
pub struct WaylandApp {
  config: AppConfig,
  playback: PlaybackController,
  input_region: InputRegionState,
  drag: DragResizeController,
  drag_start_geom: OverlayGeometry,
  scale: FractionalScale,
  logical_size: (u32, u32),
  script_doc: ScriptDocument,
  raw_script_text: String,
  script_path: Option<PathBuf>,
  content_height: f32,
  outputs: Vec<OutputInfo>,
  overlay_visible: bool,
  setup_open: bool,
  has_tray: bool,
  keyboard_focus: bool,
  hud_pointer_captured: bool,
  exit: bool,
  needs_relayout: bool,
  needs_redraw: bool,
  pending_reanchor_token: Option<usize>,
  config_dirty: bool,
  config_save_after: Option<Instant>,
  last_tick: Instant,
  spring_settling_until: Option<Instant>,
  countdown_flash_until: Option<Instant>,
  last_camera_click_at: Option<Instant>,
  // Voice pipeline handles ordered strictly so speech worker stops before audio capture drops.
  speech_worker: Option<SpeechWorkerHandle>,
  audio_capture: Option<AudioCaptureHandle>,
  audio_consumer: Option<AudioConsumer>,
  shared_cursor: Arc<SharedCursorState>,
  last_cursor_seq: u64,
  speech_epoch: u64,
  speech_restart_after: Option<Instant>,
  mic_muted: Arc<AtomicBool>,
  vu_meter: Arc<VuMeterAtomic>,
  models_dir: PathBuf,
  installed_models: HashSet<String>,
  audio_sources: Vec<AudioDeviceInfo>,
  active_download: Option<DownloadProgress>,
  download_queue: VecDeque<String>,
  voice_status: Option<String>,
  last_status_message: Option<String>,
  status_message_expires_at: Option<Instant>,
  // Webcam capture pipeline & status.
  video_frame_slot: Arc<VideoFrameSlot>,
  video_capture: Option<VideoCaptureHandle>,
  webcam_start_generation: u64,
  webcam_start_in_flight: bool,
  last_video_seq: u64,
  last_active_webcam_mode: WebcamMode,
  video_devices: Vec<VideoDeviceInfo>,
  webcam_status: Option<String>,
  webcam_remote_override: Option<String>,
  // IPC & GlobalShortcuts state.
  shared_status: Arc<SharedAppStatus>,
  shortcuts_status: Option<String>,
  dbus_available: bool,
  wayland: Option<WaylandRuntime>,
  #[cfg(test)]
  test_font_system: Option<glyphon::FontSystem>,
  #[cfg(test)]
  test_config_path: Option<PathBuf>,
  #[cfg(test)]
  test_xdg_shell_available: Option<bool>,
  #[cfg(test)]
  test_open_setup_on_fallback: bool,
  #[cfg(test)]
  test_closed_resolution: Option<ClosedResolution>,
}

impl WaylandApp {
  /// Connects to the Wayland compositor and runs the event loop with startup `--voice` support.
  pub fn run_with_options(
    config: AppConfig,
    initial_script: Option<(String, Option<PathBuf>)>,
    open_setup: bool,
    start_voice: bool,
  ) -> Result<(), AppError> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init(&conn)?;
    let qh = event_queue.handle();

    let mut event_loop: EventLoop<'static, WaylandApp> =
      EventLoop::try_new().map_err(|err| AppError::EventLoop(err.to_string()))?;
    let loop_handle = event_loop.handle();

    let compositor = CompositorState::bind(&globals, &qh)?;
    let output_state = OutputState::new(&globals, &qh);
    let seat_state = SeatState::new(&globals, &qh);
    let registry_state = RegistryState::new(&globals);
    let layer_shell = LayerShell::bind(&globals, &qh).ok();
    let xdg_shell = XdgShell::bind(&globals, &qh).ok();
    if layer_shell.is_none() && xdg_shell.is_none() {
      return Err(AppError::NoShellAvailable);
    }
    let shm = Shm::bind(&globals, &qh).ok();
    let data_device_manager = DataDeviceManagerState::bind(&globals, &qh).ok();
    let viewporter = SimpleGlobal::<WpViewporter, 1>::bind(&globals, &qh).ok();
    let fractional_scale_manager =
      SimpleGlobal::<WpFractionalScaleManagerV1, 1>::bind(&globals, &qh).ok();
    let blur_manager = SimpleGlobal::<OrgKdeKwinBlurManager, 1>::bind(&globals, &qh).ok();
    let toplevel_icon_manager =
      SimpleGlobal::<XdgToplevelIconManagerV1, 1>::bind(&globals, &qh).ok();
    let app_toplevel_icon = toplevel_icon_manager
      .as_ref()
      .and_then(|mgr| mgr.get().ok())
      .map(|mgr| create_app_toplevel_icon(mgr, shm.as_ref(), &qh));

    let raw_display = wayland_display_handle(&conn);
    let wgpu = WgpuContext::new_with_display(raw_display)?;

    let (reload_tx, reload_rx) = channel::channel::<PathBuf>();
    loop_handle
      .insert_source(reload_rx, |event, _, app| {
        if let channel::Event::Msg(path) = event {
          app.handle_script_file_changed(path);
        }
      })
      .map_err(|err| AppError::EventLoop(err.to_string()))?;

    let (action_tx, action_rx) = channel::channel::<UiAction>();
    loop_handle
      .insert_source(action_rx, |event, _, app| {
        if let channel::Event::Msg(action) = event {
          app.handle_ui_action(action);
        }
      })
      .map_err(|err| AppError::EventLoop(err.to_string()))?;

    let (async_tx, async_rx) = channel::channel::<UiAsyncEvent>();
    loop_handle
      .insert_source(async_rx, |event, _, app| {
        if let channel::Event::Msg(msg) = event {
          app.handle_ui_async_event(msg);
        }
      })
      .map_err(|err| AppError::EventLoop(err.to_string()))?;

    let initial_w = config.geometry.width.max(DragResizeController::MIN_WIDTH);
    let initial_h = config.geometry.height.max(DragResizeController::MIN_HEIGHT);

    let (script_doc, script_path, raw_script_text) = match initial_script {
      Some((text, path)) => (
        parse_markdown_with_language(&text, config.blockquotes_are_cues, config.speech.language),
        path,
        text,
      ),
      None => (ScriptDocument::default(), None, String::new()),
    };

    let mut playback = PlaybackController::new(
      config.playback.manual_wpm,
      config.playback.countdown_enabled,
      config.playback.countdown_seconds,
    );
    playback.set_countdown_after_pause(config.playback.countdown_after_pause);
    let input_region = InputRegionState::new(!config.overlay_interactive_default);
    let models_dir = AppConfig::models_dir();
    let installed_models = scan_installed_models(&models_dir);
    let mic_muted = Arc::new(AtomicBool::new(config.audio.muted));
    let vu_meter = Arc::new(VuMeterAtomic::new());
    let shared_cursor = Arc::new(SharedCursorState::new());
    let video_frame_slot = Arc::new(VideoFrameSlot::new());
    let shared_status = Arc::new(SharedAppStatus::default());
    let last_active_webcam_mode = if config.webcam.mode != WebcamMode::Off {
      config.webcam.mode
    } else {
      WebcamMode::Underlay
    };

    let runtime = WaylandRuntime {
      overlay_gpu: None,
      overlay_renderer: None,
      webcam_renderer: None,
      webcam_renderer_format: None,
      overlay_hud: None,
      overlay_hud_format: None,
      viewport: None,
      fractional_scale: None,
      blur_state: KwinBlurState::default(),
      shell: None,
      setup_window: None,
      camera_window: None,
      wgpu,
      seats: Vec::new(),
      dnd_offers: Vec::new(),
      script_watcher: None,
      tray: None,
      last_tray_snapshot: None,
      dbus_control: None,
      global_shortcuts: None,
      reload_tx,
      action_tx,
      async_tx,
      playback_timer_armed: false,
      config_save_timer_armed: false,
      speech_restart_timer_armed: false,
      registry_state,
      compositor,
      output_state,
      seat_state,
      shm,
      layer_shell,
      xdg_shell,
      data_device_manager,
      viewporter,
      fractional_scale_manager,
      blur_manager,
      toplevel_icon_manager,
      app_toplevel_icon,
      tracked_outputs: Vec::new(),
      layer_lifecycle: LayerLifecycleState::default(),
      active_output_name: None,
      current_interactivity: None,
      current_cursor: None,
      hud_cursor: egui::CursorIcon::Default,
      egui_modifiers: egui::Modifiers::NONE,
      surface_serial: 0,
      active_scale_tag: 0,
      initialized: false,
      configured: false,
      frame_pending: false,
      frame_callback_queued: false,
      resize_awaiting_configure: false,
      xdg_was_resizing: false,
      render_retry_after: None,
      last_render_at: Instant::now(),
      qh,
      loop_handle: loop_handle.clone(),
      conn: conn.clone(),
    };

    let mut app = Self {
      config,
      playback,
      input_region,
      drag: DragResizeController::default(),
      drag_start_geom: OverlayGeometry::default(),
      scale: FractionalScale::default(),
      logical_size: (initial_w, initial_h),
      script_doc,
      raw_script_text,
      script_path: script_path.clone(),
      content_height: 0.0,
      outputs: Vec::new(),
      overlay_visible: true,
      setup_open: open_setup,
      has_tray: false,
      keyboard_focus: false,
      hud_pointer_captured: false,
      exit: false,
      needs_relayout: true,
      needs_redraw: true,
      pending_reanchor_token: None,
      config_dirty: false,
      config_save_after: None,
      last_tick: Instant::now(),
      spring_settling_until: None,
      countdown_flash_until: None,
      last_camera_click_at: None,
      speech_worker: None,
      audio_capture: None,
      audio_consumer: None,
      shared_cursor,
      last_cursor_seq: 0,
      speech_epoch: 0,
      speech_restart_after: None,
      mic_muted,
      vu_meter,
      models_dir,
      installed_models,
      audio_sources: Vec::new(),
      active_download: None,
      download_queue: VecDeque::new(),
      voice_status: None,
      last_status_message: None,
      status_message_expires_at: None,
      video_frame_slot,
      video_capture: None,
      webcam_start_generation: 0,
      webcam_start_in_flight: false,
      last_video_seq: 0,
      last_active_webcam_mode,
      video_devices: Vec::new(),
      webcam_status: None,
      webcam_remote_override: None,
      shared_status,
      shortcuts_status: None,
      dbus_available: false,
      wayland: Some(runtime),
      #[cfg(test)]
      test_font_system: None,
      #[cfg(test)]
      test_config_path: None,
      #[cfg(test)]
      test_xdg_shell_available: None,
      #[cfg(test)]
      test_open_setup_on_fallback: false,
      #[cfg(test)]
      test_closed_resolution: None,
    };

    // Perform two roundtrips so `wl_output`/`zxdg_output_v1` info and `wl_seat` data devices settle.
    event_queue.roundtrip(&mut app)?;
    event_queue.roundtrip(&mut app)?;

    app.rebuild_outputs(None);
    app.sync_initial_seats();
    if let Some(rt) = &mut app.wayland {
      rt.initialized = true;
    }

    if let Some(path) = script_path {
      app.start_script_watcher(path);
    }

    let has_shell = app.wayland.as_ref().is_some_and(|rt| rt.shell.is_some());
    if should_create_initial_overlay(app.overlay_visible, has_shell) {
      app.create_overlay_surface()?;
    }
    if app.setup_open {
      app.open_setup_window();
    }
    if start_voice {
      app.apply_voice_startup_flag(true);
    }
    if app.config.webcam.mode == WebcamMode::Detached {
      app.open_camera_window();
      app.start_webcam_capture();
    } else if app.overlay_visible && app.config.webcam.mode != WebcamMode::Off {
      app.start_webcam_capture();
    }

    if let Some(ipc_tx) = app.ui_action_sender() {
      match DbusControlHandle::spawn(ipc_tx, Arc::clone(&app.shared_status)) {
        Ok(handle) => {
          app.dbus_available = true;
          if let Some(rt) = &mut app.wayland {
            rt.dbus_control = Some(handle);
          }
        }
        Err(err) => {
          tracing::warn!("D-Bus org.kprompter.Control unavailable; continuing without IPC: {err}");
          app.dbus_available = false;
        }
      }
    }
    app.sync_global_shortcuts();
    app.sync_setup_voice_state();
    app.sync_shared_status();

    let initial_tray_snapshot = app.tray_snapshot();
    if let Some(tray_tx) = app.ui_action_sender() {
      match TrayHandle::spawn(tray_tx, initial_tray_snapshot) {
        Ok(handle) => {
          app.has_tray = true;
          if let Some(rt) = &mut app.wayland {
            rt.tray = Some(handle);
            rt.last_tray_snapshot = Some(initial_tray_snapshot);
          }
        }
        Err(err) => {
          tracing::warn!(
            "StatusNotifierItem tray unavailable; continuing without tray icon: {err}"
          );
          app.has_tray = false;
        }
      }
    }

    WaylandSource::new(conn, event_queue)
      .insert(loop_handle)
      .map_err(|err| AppError::EventLoop(err.to_string()))?;

    while !app.exit {
      event_loop
        .dispatch(None, &mut app)
        .map_err(|err| AppError::EventLoop(err.to_string()))?;
      app.post_dispatch();
    }

    app.stop_webcam_pipeline();
    app.shutdown_voice_pipeline();
    if let Some(rt) = &mut app.wayland {
      rt.global_shortcuts = None;
      rt.dbus_control = None;
      rt.tray = None;
    }

    app.flush_config_if_dirty();

    Ok(())
  }

  /// Returns a shared reference to the active runtime configuration.
  pub fn config(&self) -> &AppConfig {
    &self.config
  }

  /// Returns a mutable reference to the active runtime configuration.
  pub fn config_mut(&mut self) -> &mut AppConfig {
    &mut self.config
  }

  /// Returns a shared reference to the playback controller.
  pub fn playback(&self) -> &PlaybackController {
    &self.playback
  }

  /// Returns the current click-through / hover HUD input-region tracker.
  pub fn input_region_state(&self) -> &InputRegionState {
    &self.input_region
  }

  /// Returns true when the overlay surface is marked visible.
  pub fn is_overlay_visible(&self) -> bool {
    self.overlay_visible
  }

  /// Returns true when the Setup window is currently requested open.
  pub fn is_setup_open(&self) -> bool {
    self.setup_open
  }

  /// Returns true when the application event loop should exit.
  pub fn should_exit(&self) -> bool {
    self.exit
  }

  /// Returns the raw Markdown source of the currently loaded script buffer.
  pub fn raw_script_text(&self) -> &str {
    &self.raw_script_text
  }

  /// Returns a [`calloop::channel::Sender`] for dispatching [`UiAction`] commands into the main loop.
  pub fn ui_action_sender(&self) -> Option<Sender<UiAction>> {
    self.wayland.as_ref().map(|rt| rt.action_tx.clone())
  }

  /// Returns a [`TrayStateSnapshot`] mirroring overlay visibility, playback, click-through, and webcam state.
  pub fn tray_snapshot(&self) -> TrayStateSnapshot {
    TrayStateSnapshot {
      overlay_visible: self.overlay_visible,
      is_playing: matches!(
        self.playback.state(),
        PlaybackState::Playing | PlaybackState::Countdown { .. }
      ),
      click_through: self.input_region.is_click_through(),
      webcam_active: self.config.webcam.mode != WebcamMode::Off,
    }
  }

  /// Returns a point-in-time [`AppStatusSnapshot`] mirroring live runtime state for D-Bus IPC.
  pub fn app_status_snapshot(&self) -> AppStatusSnapshot {
    let wpm = if self.playback.mode() == PlaybackMode::VoiceSync {
      self.playback.effective_wpm().round().clamp(40.0, 320.0) as u16
    } else {
      self.playback.manual_wpm()
    };
    AppStatusSnapshot {
      overlay_visible: self.overlay_visible,
      is_playing: matches!(
        self.playback.state(),
        PlaybackState::Playing | PlaybackState::Countdown { .. }
      ),
      playback_mode: self.playback.mode(),
      wpm,
      click_through: self.input_region.is_click_through(),
      mic_muted: self.config.audio.muted,
      webcam_mode: self.config.webcam.mode,
      current_token_idx: self.playback.current_token_idx(),
      script_path: self.script_path.clone(),
    }
  }

  /// Returns the current speech epoch counter (incremented on resets and manual jumps).
  pub fn speech_epoch(&self) -> u64 {
    self.speech_epoch
  }

  /// Returns true when the scroll spring is still in its post-jump settling window.
  pub fn is_spring_settling(&self) -> bool {
    let now = Instant::now();
    self
      .spring_settling_until
      .is_some_and(|deadline| now < deadline)
      || self
        .countdown_flash_until
        .is_some_and(|deadline| now < deadline)
  }

  /// Returns a shared reference to the parsed [`ScriptDocument`].
  pub fn script_document(&self) -> &ScriptDocument {
    &self.script_doc
  }

  /// Returns the backing script file path, if loaded from disk.
  pub fn script_path(&self) -> Option<&Path> {
    self.script_path.as_deref()
  }

  /// Returns true when any webcam pipeline resource (mode, capture thread, frame slot, or GPU renderer) is active.
  pub fn webcam_active(&self) -> bool {
    self.config.webcam.mode != WebcamMode::Off
      || self.video_capture.is_some()
      || self.webcam_start_in_flight
      || self.video_frame_slot.latest_seq() != 0
      || self.video_frame_slot.backing_capacity_bytes() != 0
      || self
        .wayland
        .as_ref()
        .is_some_and(|rt| rt.webcam_renderer.is_some())
  }

  /// Returns the active webcam status/warning banner message, if any.
  pub fn webcam_status(&self) -> Option<&str> {
    self.webcam_status.as_deref()
  }

  /// Returns the active GlobalShortcuts portal status banner message, if any.
  pub fn shortcuts_status(&self) -> Option<&str> {
    self.shortcuts_status.as_deref()
  }

  /// Returns a shared reference to the triple-buffered [`VideoFrameSlot`].
  pub fn video_frame_slot(&self) -> &Arc<VideoFrameSlot> {
    &self.video_frame_slot
  }

  /// Overrides the PipeWire remote name used for webcam capture (primarily for deterministic fallback testing).
  pub fn set_webcam_remote_override(&mut self, remote: Option<String>) {
    self.webcam_remote_override = remote;
  }

  /// Recreates the overlay surface on `mode` (`LayerShell` vs `XdgToplevel`) without losing script or scroll state.
  pub fn switch_shell_mode(&mut self, mode: ShellMode) {
    self.config.shell_mode = mode;
    self.schedule_debounced_config_save(Instant::now());
    self.drag.end();
    if self.wayland.is_some() && self.overlay_visible {
      self.destroy_overlay_surface();
      if let Err(err) = self.create_overlay_surface() {
        tracing::error!("failed to recreate overlay surface during shell switch: {err}");
      }
    }
  }

  /// Commits a Wayland `wl_region` restricting pointer input on the overlay surface to `rects`.
  pub fn apply_input_region(&self, rects: &[RectI32]) {
    if self.set_input_region_pending(rects)
      && let Some(rt) = &self.wayland
      && let Some(shell) = &rt.shell
    {
      shell.wl_surface().commit();
    }
  }

  fn set_input_region_pending(&self, rects: &[RectI32]) -> bool {
    let Some(rt) = &self.wayland else {
      return false;
    };
    let Some(shell) = &rt.shell else {
      return false;
    };
    let Ok(region) = Region::new(&rt.compositor) else {
      tracing::warn!("failed to allocate wl_region for input region");
      return false;
    };
    for rect in rects {
      if rect.width > 0 && rect.height > 0 {
        region.add(rect.x, rect.y, rect.width, rect.height);
      }
    }
    shell
      .wl_surface()
      .set_input_region(Some(region.wl_region()));
    true
  }

  /// Handles a key press with modifier state across any Kprompter window (`Ctrl+Q` always quits).
  pub fn handle_key_press_with_modifiers(&mut self, keysym: Keysym, ctrl: bool) -> bool {
    if ctrl && matches!(keysym, Keysym::q | Keysym::Q) {
      self.handle_ui_action(UiAction::Quit);
      return true;
    }
    if ctrl {
      match keysym {
        Keysym::Up => {
          self.handle_ui_action(UiAction::JumpPrevHeading);
          return true;
        }
        Keysym::Down => {
          self.handle_ui_action(UiAction::JumpNextHeading);
          return true;
        }
        Keysym::plus | Keysym::equal | Keysym::KP_Add => {
          self.adjust_font_size(2.0);
          return true;
        }
        Keysym::minus | Keysym::KP_Subtract => {
          self.adjust_font_size(-2.0);
          return true;
        }
        _ => {}
      }
    }
    false
  }

  fn adjust_font_size(&mut self, delta: f32) {
    let next = (self.config.font.base_size_px + delta).clamp(16.0, 96.0);
    if (next - self.config.font.base_size_px).abs() > f32::EPSILON {
      self.config.font.base_size_px = next;
      self.needs_relayout = true;
      self.needs_redraw = true;
      self.mark_config_dirty();
    }
  }

  fn adjust_background_opacity(&mut self, delta: f32) {
    let next = (self.config.background_opacity + delta).clamp(0.15, 1.0);
    if (next - self.config.background_opacity).abs() > f32::EPSILON {
      self.config.background_opacity = next;
      self.needs_redraw = true;
      self.mark_config_dirty();
    }
  }

  fn mark_config_dirty(&mut self) {
    self.config_dirty = true;
    self.config_save_after = Some(Instant::now() + CONFIG_SAVE_DEBOUNCE);
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.state.draft_config = self.config.clone();
      setup.needs_redraw = true;
    }
    self.ensure_config_save_timer();
  }

  /// Dispatches an overlay keyboard shortcut (`Space`, `Up`/`Down`, `Left`/`Right`, `PageUp`/`PageDown`, `[`/`]`, `1`-`9`, `R`/`Home`, `C`, `S`, `Escape`).
  pub fn handle_key_shortcut(&mut self, keysym: Keysym) {
    match keysym {
      Keysym::space => self.handle_ui_action(UiAction::TogglePlayPause),
      Keysym::Up => self.handle_ui_action(UiAction::AdjustWpm(10)),
      Keysym::Down => self.handle_ui_action(UiAction::AdjustWpm(-10)),
      Keysym::Left => self.handle_ui_action(UiAction::StepScrollLines(-3)),
      Keysym::Right => self.handle_ui_action(UiAction::StepScrollLines(3)),
      Keysym::Page_Up => self.handle_ui_action(UiAction::StepScrollLines(-6)),
      Keysym::Page_Down => self.handle_ui_action(UiAction::StepScrollLines(6)),
      Keysym::bracketleft => self.handle_ui_action(UiAction::JumpPrevHeading),
      Keysym::bracketright => self.handle_ui_action(UiAction::JumpNextHeading),
      Keysym::BackSpace => self.handle_ui_action(UiAction::RewindSentence),
      Keysym::_1 => self.handle_ui_action(UiAction::JumpHeading(1)),
      Keysym::_2 => self.handle_ui_action(UiAction::JumpHeading(2)),
      Keysym::_3 => self.handle_ui_action(UiAction::JumpHeading(3)),
      Keysym::_4 => self.handle_ui_action(UiAction::JumpHeading(4)),
      Keysym::_5 => self.handle_ui_action(UiAction::JumpHeading(5)),
      Keysym::_6 => self.handle_ui_action(UiAction::JumpHeading(6)),
      Keysym::_7 => self.handle_ui_action(UiAction::JumpHeading(7)),
      Keysym::_8 => self.handle_ui_action(UiAction::JumpHeading(8)),
      Keysym::_9 => self.handle_ui_action(UiAction::JumpHeading(9)),
      Keysym::r | Keysym::R | Keysym::Home => {
        self.handle_ui_action(UiAction::Reset {
          with_countdown: true,
        });
      }
      Keysym::c | Keysym::C => self.handle_ui_action(UiAction::ToggleClickThrough),
      Keysym::s | Keysym::S => {
        if self.setup_open {
          self.handle_ui_action(UiAction::CloseSetup);
        } else {
          self.handle_ui_action(UiAction::OpenSetup);
        }
      }
      Keysym::Escape => {
        if self.has_tray || self.setup_open {
          self.set_overlay_visible(false);
        } else {
          self.overlay_visible = false;
          self.exit = true;
          self.stop_webcam_pipeline();
          self.sync_shared_status();
        }
      }
      _ => {}
    }
  }

  /// Returns the latest status message shown in Setup (works even in headless tests).
  pub fn status_message(&self) -> Option<&str> {
    if let Some(rt) = &self.wayland
      && let Some(setup) = &rt.setup_window
      && let Some(msg) = &setup.state.status_message
    {
      return Some(msg.as_str());
    }
    self.last_status_message.as_deref()
  }

  /// Returns the active Voice Sync status/warning banner message, if any.
  pub fn voice_status(&self) -> Option<&str> {
    self.voice_status.as_deref()
  }

  /// Applies the CLI `--voice` startup flag, falling back cleanly to `ManualWpm` if unavailable.
  pub fn apply_voice_startup_flag(&mut self, start_voice: bool) {
    if start_voice {
      self.set_playback_mode(PlaybackMode::VoiceSync);
    }
  }

  /// Executes a [`UiAction`] emitted by the hover HUD, Setup window, shortcuts, or system tray.
  pub fn handle_ui_action(&mut self, action: UiAction) {
    match action {
      UiAction::TogglePlayPause => {
        self.playback.toggle_play_pause_interactive();
        self.finish_play_pause_transition();
      }
      UiAction::SetPlaying(playing) => {
        let is_active = self.playback.state() != PlaybackState::Paused;
        if playing != is_active {
          self.playback.toggle_play_pause_interactive();
          self.finish_play_pause_transition();
        }
      }
      UiAction::Reset { with_countdown } => {
        self.pending_reanchor_token = None;
        self.playback.reset_to_top(with_countdown);
        self.notify_speech_reset();
        self.sync_speech_worker_paused();
        self.last_tick = Instant::now();
        self.spring_settling_until = None;
        self.needs_redraw = true;
        self.ensure_playback_timer();
      }
      UiAction::StepScrollLines(lines) => {
        if lines != 0 {
          self.pending_reanchor_token = None;
          let line_h = (self.config.font.base_size_px * self.config.font.line_height).max(24.0);
          let dy_px = lines as f32 * line_h;
          let reading_line_y = self.reading_line_y();
          self.playback.manual_scroll_delta(
            dy_px,
            &self.script_doc.tokens,
            reading_line_y,
            self.content_height,
          );
          self.notify_speech_manual_jump(self.playback.current_token_idx());
          self.mark_spring_settling();
          self.needs_redraw = true;
        }
      }
      UiAction::AdjustWpm(delta) => {
        self.playback.adjust_wpm(delta);
        self.config.playback.manual_wpm = self.playback.manual_wpm();
        self.schedule_debounced_config_save(Instant::now());
        self.needs_redraw = true;
        self.sync_setup_draft_config();
      }
      UiAction::ToggleClickThrough => {
        self.toggle_click_through();
      }
      UiAction::ToggleOverlayVisible => {
        self.toggle_overlay_visible();
      }
      UiAction::OpenSetup => {
        self.open_setup_window();
      }
      UiAction::CloseSetup => {
        self.close_setup_window();
      }
      UiAction::Quit => {
        self.overlay_visible = false;
        self.exit = true;
        self.stop_webcam_pipeline();
        self.close_camera_window();
        self.shutdown_voice_pipeline();
        self.close_setup_window();
        self.destroy_overlay_surface();
        self.flush_config_if_dirty();
        if let Some(rt) = &mut self.wayland {
          rt.global_shortcuts = None;
          rt.dbus_control = None;
          rt.tray = None;
        }
      }
      UiAction::OpenFileDialog => {
        if let Some(rt) = &self.wayland {
          let tx = rt.async_tx.clone();
          std::thread::spawn(move || {
            let res = open_markdown_file_dialog();
            let _ = tx.send(UiAsyncEvent::FileDialogResult(res));
          });
        }
      }
      UiAction::PasteFromClipboard => {
        if let Some(rt) = &self.wayland {
          let tx = rt.async_tx.clone();
          std::thread::spawn(move || {
            let res = read_clipboard_text();
            let _ = tx.send(UiAsyncEvent::ClipboardScriptPaste(res));
          });
        }
      }
      UiAction::ApplyScriptEdit { text, save_to_disk } => {
        self.apply_script_edit(text, save_to_disk);
      }
      UiAction::UpdateConfig(new_cfg) => {
        self.apply_updated_config(new_cfg);
      }
      UiAction::SetPlaybackMode(mode) => {
        self.set_playback_mode(mode);
      }
      UiAction::ToggleMicMute => {
        self.toggle_mic_mute();
      }
      UiAction::RefreshAudioDevices => {
        self.refresh_audio_sources_async();
      }
      UiAction::DownloadModel(model_id) => {
        self.enqueue_model_download(model_id);
      }
      UiAction::VerifyModel(model_id) => {
        self.verify_model(model_id);
      }
      UiAction::RemoveModel(model_id) => {
        self.remove_model(model_id);
      }
      UiAction::ToggleWebcam => {
        let next_mode = if self.config.webcam.mode == WebcamMode::Off {
          self.last_active_webcam_mode
        } else {
          WebcamMode::Off
        };
        self.set_webcam_mode(next_mode);
      }
      UiAction::SetWebcamMode(mode) => {
        self.set_webcam_mode(mode);
      }
      UiAction::RefreshVideoDevices => {
        self.refresh_video_devices_async();
      }
      UiAction::JumpHeading(index) => {
        self.jump_to_heading(index);
      }
      UiAction::JumpNextHeading => {
        self.jump_next_heading();
      }
      UiAction::JumpPrevHeading => {
        self.jump_prev_heading();
      }
      UiAction::RewindSentence => {
        if let Some(target) = self
          .script_doc
          .prev_sentence_token_index(self.playback.current_token_idx())
        {
          self.pending_reanchor_token = None;
          let reading_line_y = self.reading_line_y();
          self
            .playback
            .set_target_token(target, &self.script_doc.tokens, reading_line_y);
          self.notify_speech_manual_jump(target);
          self.mark_spring_settling();
          self.needs_redraw = true;
        }
      }
      UiAction::LoadScriptFile(path) => {
        self.load_script_from_path(path);
      }
      UiAction::ConfigureGlobalShortcuts => {
        self.configure_global_shortcuts();
      }
    }
    self.sync_shared_status();
    self.sync_tray();
  }

  fn finish_play_pause_transition(&mut self) {
    self.sync_speech_worker_paused();
    if self.playback.state() == PlaybackState::Playing {
      self.notify_speech_manual_jump(self.playback.current_token_idx());
    }
    self.last_tick = Instant::now();
    self.needs_redraw = true;
    self.ensure_playback_timer();
  }

  /// Toggles click-through mode and updates `wl_region` + layer-shell keyboard interactivity.
  pub fn toggle_click_through(&mut self) {
    if !self.input_region.is_click_through() && self.drag.is_active() {
      self.drag.end();
    }
    let (w, h) = (self.logical_size.0 as i32, self.logical_size.1 as i32);
    let rects = self.input_region.toggle_click_through(w, h);
    self.apply_input_region(&rects);
    self.sync_layer_interactivity();
    self.needs_redraw = true;
    self.sync_tray();
  }

  /// Shows or hides the overlay surface, cleanly tearing down or recreating GPU/Wayland resources.
  pub fn set_overlay_visible(&mut self, visible: bool) {
    if self.overlay_visible == visible {
      return;
    }
    self.overlay_visible = visible;
    if !visible && !self.has_tray && !self.setup_open {
      self.exit = true;
    }
    if self.wayland.is_none() {
      if !visible {
        self.drag.end();
        if self.config.webcam.mode != WebcamMode::Detached {
          self.stop_webcam_pipeline();
        }
        self.destroy_overlay_surface();
      } else if self.config.webcam.mode != WebcamMode::Off
        && self.video_capture.is_none()
        && !self.webcam_start_in_flight
      {
        self.start_webcam_capture();
      }
      self.sync_shared_status();
      return;
    }
    if visible {
      if let Err(err) = self.create_overlay_surface() {
        tracing::error!("failed to show overlay surface: {err}");
        self.overlay_visible = false;
        if !self.has_tray && !self.setup_open {
          self.exit = true;
        }
      } else if self.config.webcam.mode != WebcamMode::Off
        && self.video_capture.is_none()
        && !self.webcam_start_in_flight
      {
        self.start_webcam_capture();
      }
    } else {
      self.drag.end();
      if self.config.webcam.mode != WebcamMode::Detached {
        self.stop_webcam_pipeline();
      }
      self.destroy_overlay_surface();
    }
    self.sync_shared_status();
    self.sync_tray();
  }

  /// Toggles overlay surface visibility.
  pub fn toggle_overlay_visible(&mut self) {
    self.set_overlay_visible(!self.overlay_visible);
  }

  /// Replaces the active script from raw Markdown text and optional backing file path.
  pub fn load_script_text(&mut self, text: String, path: Option<PathBuf>) {
    self.raw_script_text = text.clone();
    self.script_doc = parse_markdown_with_language(
      &text,
      self.config.blockquotes_are_cues,
      self.config.speech.language,
    );
    self.script_path = path.clone();
    self.pending_reanchor_token = None;
    self.playback.reset_to_top(false);
    self.notify_speech_update_script(0);
    self.sync_speech_worker_paused();
    self.spring_settling_until = None;
    self.needs_relayout = true;
    self.needs_redraw = true;
    if let Some(file_path) = path.clone() {
      self.config.push_recent_script(file_path.clone());
      self.mark_config_dirty();
      self.start_script_watcher(file_path);
    } else if let Some(rt) = &mut self.wayland {
      rt.script_watcher = None;
    }
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.state.script_text = text;
      setup.state.script_path = path;
      setup.state.script_dirty = false;
      setup.needs_redraw = true;
    }
    self.sync_tray();
  }

  fn rebuild_doc_layout(&mut self, doc: &mut ScriptDocument) -> Option<f32> {
    let logical_w = self.logical_size.0 as f32;
    let scale = self.scale.scale_factor();
    if let Some(rt) = &mut self.wayland
      && let Some(renderer) = &mut rt.overlay_renderer
    {
      return Some(renderer.rebuild_layout(doc, &self.config, logical_w, scale));
    }
    #[cfg(test)]
    if let Some(fs) = &mut self.test_font_system {
      return Some(crate::render::overlay::shape_document_layout(
        fs,
        doc,
        &self.config,
        logical_w,
      ));
    }
    None
  }

  fn relayout_if_needed(&mut self) {
    if !self.needs_relayout {
      return;
    }
    let mut doc = std::mem::take(&mut self.script_doc);
    let height = self.rebuild_doc_layout(&mut doc);
    self.script_doc = doc;
    if let Some(new_height) = height {
      self.content_height = new_height;
      self.needs_relayout = false;
      if let Some(anchor_tok) = self.pending_reanchor_token.take() {
        let reading_line_y = self.reading_line_y();
        self
          .playback
          .set_target_token(anchor_tok, &self.script_doc.tokens, reading_line_y);
        self.mark_spring_settling();
      }
    }
  }

  fn replace_script_preserving_anchor(&mut self, text: String) {
    let mut new_doc = parse_markdown_with_language(
      &text,
      self.config.blockquotes_are_cues,
      self.config.speech.language,
    );
    let old_cursor = self
      .pending_reanchor_token
      .unwrap_or_else(|| self.playback.current_token_idx());
    let new_cursor = reanchor_cursor(&self.script_doc, old_cursor, &new_doc);

    let laid_out_height = self.rebuild_doc_layout(&mut new_doc);
    let reading_line_y = self.reading_line_y();

    self.raw_script_text = text;
    self.script_doc = new_doc;
    self.notify_speech_update_script(new_cursor);

    if let Some(new_height) = laid_out_height {
      self.content_height = new_height;
      self.needs_relayout = false;
      self.pending_reanchor_token = None;
      self
        .playback
        .set_target_token(new_cursor, &self.script_doc.tokens, reading_line_y);
    } else {
      self.needs_relayout = true;
      self.pending_reanchor_token = Some(new_cursor);
    }

    self.mark_spring_settling();
    self.needs_redraw = true;
  }

  fn apply_script_edit(&mut self, text: String, save_to_disk: bool) {
    let mut status_msg = None;
    if save_to_disk {
      if let Some(path) = &self.script_path {
        if let Err(err) = std::fs::write(path, &text) {
          tracing::warn!("failed to save script {}: {err}", path.display());
          status_msg = Some(format!("Failed to save {}: {err}", path.display()));
        } else {
          status_msg = Some(format!("Saved {}", path.display()));
        }
      } else {
        status_msg = Some("No backing file; applied to active buffer".to_string());
      }
    }

    self.replace_script_preserving_anchor(text.clone());

    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.state.script_text = text;
      setup.state.script_dirty = false;
      setup.needs_redraw = true;
    }
    if let Some(msg) = status_msg {
      self.set_setup_status(msg);
    }
  }

  fn apply_updated_config(&mut self, mut new_cfg: AppConfig) {
    // Preserve live overlay geometry managed by drag/resize rather than overwriting from Setup draft.
    new_cfg.geometry = self.config.geometry;

    let shell_changed = new_cfg.shell_mode != self.config.shell_mode;
    let output_changed = new_cfg.pinned_output != self.config.pinned_output;
    let cues_changed = new_cfg.blockquotes_are_cues != self.config.blockquotes_are_cues;
    let font_changed = new_cfg.font != self.config.font;
    let theme_changed = new_cfg.theme != self.config.theme;
    let text_color_changed = new_cfg.text_color != self.config.text_color
      || new_cfg.heading_color != self.config.heading_color
      || new_cfg.subheading_color != self.config.subheading_color
      || new_cfg.bold_color != self.config.bold_color
      || new_cfg.italic_color != self.config.italic_color
      || new_cfg.bold_italic_color != self.config.bold_italic_color;
    let audio_source_changed = new_cfg.audio.source_node != self.config.audio.source_node;
    let audio_muted_changed = new_cfg.audio.muted != self.config.audio.muted;
    let speech_language_changed = new_cfg.speech.language != self.config.speech.language;
    let speech_engine_changed = new_cfg.speech.active_model != self.config.speech.active_model
      || new_cfg.speech.asr_threads != self.config.speech.asr_threads
      || new_cfg.speech.vad_silence_ms != self.config.speech.vad_silence_ms
      || new_cfg.speech.hotwords_enabled != self.config.speech.hotwords_enabled;
    let prev_webcam_mode = self.config.webcam.mode;
    let webcam_mode_changed = new_cfg.webcam.mode != prev_webcam_mode;
    let webcam_layout_changed = (prev_webcam_mode == WebcamMode::Pip)
      != (new_cfg.webcam.mode == WebcamMode::Pip)
      || (new_cfg.webcam.mode == WebcamMode::Pip
        && (new_cfg.webcam.pip_side != self.config.webcam.pip_side
          || (new_cfg.webcam.pip_scale - self.config.webcam.pip_scale).abs() > 1e-4));
    let webcam_capture_params_changed = new_cfg.webcam.source_node
      != self.config.webcam.source_node
      || new_cfg.webcam.width != self.config.webcam.width
      || new_cfg.webcam.height != self.config.webcam.height
      || new_cfg.webcam.fps != self.config.webcam.fps;
    let shortcuts_changed = new_cfg.shortcuts.enabled != self.config.shortcuts.enabled;

    self.playback.set_manual_wpm(new_cfg.playback.manual_wpm);
    self.playback.set_countdown(
      new_cfg.playback.countdown_enabled,
      new_cfg.playback.countdown_seconds,
    );
    self
      .playback
      .set_countdown_after_pause(new_cfg.playback.countdown_after_pause);

    self.config = new_cfg;
    self.config_dirty = true;
    self.needs_redraw = true;

    if audio_muted_changed {
      self.apply_mic_mute_state(self.config.audio.muted);
    }

    if cues_changed || speech_language_changed {
      self.replace_script_preserving_anchor(self.raw_script_text.clone());
    } else if font_changed || theme_changed || text_color_changed || webcam_layout_changed {
      self.needs_relayout = true;
    }

    let mut worker_restarted = false;
    if audio_source_changed && (self.audio_capture.is_some() || self.setup_open) {
      if self.playback.mode() == PlaybackMode::VoiceSync {
        self.speech_worker = None;
        if let Err(err) = self.restart_audio_capture() {
          self.fallback_to_manual_wpm(format!(
            "Audio source switch failed ({err}). Switched to Manual WPM."
          ));
        } else if let Err(err) = self.spawn_speech_worker_from_current_capture() {
          self.fallback_to_manual_wpm(err);
        } else {
          worker_restarted = true;
        }
      } else if let Err(err) = self.restart_audio_capture() {
        self.voice_status = Some(format!("PipeWire audio unavailable ({err})."));
        self.set_setup_status(format!("Audio source switch failed: {err}"));
      } else {
        self.voice_status = None;
      }
    }
    if worker_restarted {
      self.speech_restart_after = None;
    } else if speech_engine_changed {
      if self.playback.mode() == PlaybackMode::VoiceSync {
        self.schedule_debounced_speech_restart(Instant::now());
      } else {
        self.speech_restart_after = None;
        let mgr = ModelManager::new(self.models_dir.clone());
        if mgr
          .resolve_voice_sync_paths_with_custom(
            &self.config.speech.active_model,
            &self.config.speech.custom_models,
          )
          .is_ok()
        {
          self.voice_status = None;
        }
      }
    }

    if shell_changed {
      self.switch_shell_mode(self.config.shell_mode);
    } else if output_changed {
      self.maybe_rebind_pinned_output();
    }

    if self.config.webcam.mode != WebcamMode::Off {
      self.last_active_webcam_mode = self.config.webcam.mode;
    }
    if self.config.webcam.mode == WebcamMode::Detached {
      self.open_camera_window();
      if let Some(rt) = &mut self.wayland
        && let Some(cam) = &mut rt.camera_window
      {
        cam.needs_redraw = true;
      }
    } else {
      self.close_camera_window();
    }
    if self.config.webcam.mode == WebcamMode::Off {
      if webcam_mode_changed
        || self.video_capture.is_some()
        || self.webcam_start_in_flight
        || self.video_frame_slot.latest_seq() != 0
      {
        self.stop_webcam_pipeline();
        self.webcam_status = None;
        self.clear_status_message_if_starts_with("Webcam ");
      }
    } else if ((webcam_mode_changed
      && self.video_capture.is_none()
      && !self.webcam_start_in_flight)
      || webcam_capture_params_changed)
      && (self.overlay_visible
        || self.config.webcam.mode == WebcamMode::Detached
        || self.wayland.is_none())
    {
      self.restart_webcam_capture();
    }

    if shortcuts_changed {
      self.sync_global_shortcuts();
    }

    self.sync_overlay_blur();

    self.sync_setup_draft_config();
    self.sync_setup_voice_state();
    self.sync_shared_status();
    self.schedule_debounced_config_save(Instant::now());
  }

  fn sync_setup_draft_config(&mut self) {
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.state.draft_config = self.config.clone();
      setup.needs_redraw = true;
    }
  }

  fn sync_setup_voice_state(&mut self) {
    let vu = self.vu_meter.load();
    let mode = self.playback.mode();
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.state.playback_mode = mode;
      setup.state.audio_sources = self.audio_sources.clone();
      setup.state.vu_levels = vu;
      setup.state.installed_models = self.installed_models.clone();
      setup.state.active_download = self.active_download.clone();
      setup.state.voice_status = self.voice_status.clone();
      setup.state.video_devices = self.video_devices.clone();
      setup.state.webcam_status = self.webcam_status.clone();
      setup.state.shortcuts_status = self.shortcuts_status.clone();
      setup.state.dbus_available = self.dbus_available;
      if let Some(msg) = &self.last_status_message {
        setup.state.status_message = Some(msg.clone());
        setup.state.status_message_expires_at = self.status_message_expires_at;
      }
      setup.needs_redraw = true;
    }
  }

  fn handle_ui_async_event(&mut self, event: UiAsyncEvent) {
    match event {
      UiAsyncEvent::FileDialogResult(Ok(Some(path))) => {
        self.load_script_from_path(path);
      }
      UiAsyncEvent::FileDialogResult(Ok(None)) => {}
      UiAsyncEvent::FileDialogResult(Err(err)) => {
        tracing::warn!("file chooser portal failed: {err}");
        self.set_setup_status(format!("File dialog failed: {err}"));
      }
      UiAsyncEvent::ClipboardScriptPaste(Ok(text)) => {
        if text.trim().is_empty() {
          self.set_setup_status("Clipboard text is empty".to_string());
        } else {
          self.load_script_text(text, None);
          self.set_setup_status("Pasted script from clipboard".to_string());
        }
      }
      UiAsyncEvent::ClipboardScriptPaste(Err(err)) => {
        tracing::warn!("clipboard paste failed: {err}");
        self.set_setup_status(err);
      }
      UiAsyncEvent::ClipboardEguiPaste(Ok(text)) => {
        if let Some(rt) = &mut self.wayland
          && let Some(setup) = &mut rt.setup_window
        {
          setup.bridge.push_paste(text);
          setup.needs_redraw = true;
        }
      }
      UiAsyncEvent::ClipboardEguiPaste(Err(err)) => {
        tracing::debug!("clipboard paste into Setup editor skipped: {err}");
      }
      UiAsyncEvent::AudioSourcesRefreshed(sources) => {
        self.audio_sources = sources;
        self.sync_setup_voice_state();
      }
      UiAsyncEvent::ModelDownloadProgress(progress) => {
        self.active_download = Some(progress);
        self.sync_setup_voice_state();
      }
      UiAsyncEvent::ModelDownloadFinished { model_id, result } => {
        self.active_download = None;
        self.refresh_installed_models();
        match result {
          Ok(_) => {
            let mgr = ModelManager::new(self.models_dir.clone());
            if mgr
              .resolve_voice_sync_paths_with_custom(
                &self.config.speech.active_model,
                &self.config.speech.custom_models,
              )
              .is_ok()
            {
              self.voice_status = None;
              self.set_setup_status(format!("Installed '{model_id}' — Voice Sync ready"));
            } else {
              self.set_setup_status(format!(
                "Installed '{model_id}'. Silero VAD + active ASR model are both required for Voice Sync."
              ));
            }
          }
          Err(err) => {
            self.download_queue.clear();
            let msg = format!("Failed to download '{model_id}': {err}");
            self.voice_status = Some(msg.clone());
            self.set_setup_status(msg);
          }
        }
        self.needs_redraw = true;
        self.sync_setup_voice_state();
        self.start_next_download_if_idle();
      }
      UiAsyncEvent::ModelVerifyFinished { model_id, result } => {
        self.refresh_installed_models();
        let msg = match result {
          Ok(true) => format!("Model '{model_id}' verified OK"),
          Ok(false) => format!("Model '{model_id}' failed SHA-256 verification"),
          Err(err) => format!("Failed to verify '{model_id}': {err}"),
        };
        self.set_setup_status(msg);
        self.sync_setup_voice_state();
      }
      UiAsyncEvent::VideoDevicesRefreshed(devices) => {
        self.video_devices = devices;
        self.sync_setup_voice_state();
      }
      UiAsyncEvent::WebcamStartResult {
        generation,
        slot,
        result,
      } => {
        if generation == self.webcam_start_generation {
          self.webcam_start_in_flight = false;
        }
        if generation != self.webcam_start_generation
          || self.config.webcam.mode == WebcamMode::Off
          || (!self.overlay_visible && self.config.webcam.mode != WebcamMode::Detached)
          || self.exit
        {
          if generation == self.webcam_start_generation
            && self.webcam_status.as_deref() == Some("Starting webcam stream…")
          {
            self.webcam_status = None;
            self.sync_setup_voice_state();
          }
          // Stale portal/PipeWire start finished after user turned webcam Off, switched sources,
          // hid the overlay, or exited — drop cleanly without touching the active slot.
          drop(result);
          return;
        }
        match result {
          Ok(handle) => {
            self.video_frame_slot = slot;
            self.video_capture = Some(handle);
            self.last_video_seq = 0;
            self.webcam_status = None;
            self.clear_status_message_if_starts_with("Webcam ");
            self.needs_redraw = true;
            if let Some(rt) = &mut self.wayland
              && let Some(cam) = &mut rt.camera_window
            {
              cam.needs_redraw = true;
            }
            self.ensure_playback_timer();
            self.sync_setup_voice_state();
          }
          Err(err) => {
            self.handle_webcam_start_failure(err.to_string());
          }
        }
        self.sync_shared_status();
        self.sync_tray();
      }
      UiAsyncEvent::GlobalShortcutsEvent(shortcut_event) => {
        if !self.config.shortcuts.enabled {
          return;
        }
        match shortcut_event {
          GlobalShortcutsEvent::Inactive(reason) => {
            if let Some(rt) = &mut self.wayland {
              rt.global_shortcuts = None;
            }
            self.shortcuts_status = Some(reason);
            self.clear_status_message_if_starts_with("Opening desktop GlobalShortcuts");
            self.sync_setup_voice_state();
          }
          GlobalShortcutsEvent::ConfigureOpened => {
            self.shortcuts_status = Some("Active (XDG GlobalShortcuts portal)".to_string());
            self
              .set_setup_status("Opened desktop GlobalShortcuts configuration dialog".to_string());
            self.sync_setup_voice_state();
          }
          GlobalShortcutsEvent::ConfigureFailed(reason) => {
            self.shortcuts_status = Some(reason.clone());
            self.set_setup_status(reason);
            self.sync_setup_voice_state();
          }
        }
      }
    }
  }

  fn set_status_message(&mut self, msg: String) {
    let expires_at = Instant::now() + STATUS_MESSAGE_TIMEOUT;
    self.last_status_message = Some(msg.clone());
    self.status_message_expires_at = Some(expires_at);
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.state.status_message = Some(msg);
      setup.state.status_message_expires_at = Some(expires_at);
      setup.needs_redraw = true;
    }
    self.ensure_playback_timer();
  }

  fn clear_status_message_if_starts_with(&mut self, prefix: &str) {
    if self
      .last_status_message
      .as_deref()
      .is_some_and(|m| m.starts_with(prefix))
    {
      self.last_status_message = None;
      self.status_message_expires_at = None;
    }
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
      && setup
        .state
        .status_message
        .as_deref()
        .is_some_and(|m| m.starts_with(prefix))
    {
      setup.state.status_message = None;
      setup.state.status_message_expires_at = None;
      setup.needs_redraw = true;
    }
  }

  fn poll_status_message_expiry(&mut self, now: Instant) -> bool {
    let mut cleared = false;
    if self
      .status_message_expires_at
      .is_some_and(|deadline| now >= deadline)
    {
      self.last_status_message = None;
      self.status_message_expires_at = None;
      cleared = true;
    }
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
      && setup
        .state
        .status_message_expires_at
        .is_some_and(|deadline| now >= deadline)
    {
      setup.state.status_message = None;
      setup.state.status_message_expires_at = None;
      setup.needs_redraw = true;
      cleared = true;
    }
    cleared
  }

  fn set_setup_status(&mut self, msg: String) {
    self.set_status_message(msg);
  }

  fn sync_shared_status(&self) {
    self.shared_status.update(self.app_status_snapshot());
  }

  fn jump_to_heading(&mut self, one_based_index: usize) {
    let Some(raw_token_idx) = self.script_doc.heading_token_index(one_based_index) else {
      tracing::debug!("ignoring out-of-range heading index {one_based_index}");
      return;
    };
    self.jump_to_token_index(raw_token_idx);
  }

  fn jump_next_heading(&mut self) {
    let current = self.playback.current_token_idx();
    let Some(raw_token_idx) = self.script_doc.next_heading_token_index(current) else {
      tracing::debug!("no next Markdown heading after token {current}");
      return;
    };
    self.jump_to_token_index(raw_token_idx);
  }

  fn jump_prev_heading(&mut self) {
    let current = self.playback.current_token_idx();
    let Some(raw_token_idx) = self.script_doc.prev_heading_token_index(current) else {
      tracing::debug!("no previous Markdown heading before token {current}");
      return;
    };
    self.jump_to_token_index(raw_token_idx);
  }

  fn jump_to_token_index(&mut self, raw_token_idx: usize) {
    if self.script_doc.tokens.is_empty() {
      return;
    }
    let token_idx = raw_token_idx.min(self.script_doc.tokens.len() - 1);
    let reading_line_y = self.reading_line_y();
    self
      .playback
      .set_target_token(token_idx, &self.script_doc.tokens, reading_line_y);
    self.pending_reanchor_token = self.needs_relayout.then_some(token_idx);
    self.notify_speech_manual_jump(token_idx);
    self.mark_spring_settling();
    self.needs_redraw = true;
  }

  fn load_script_from_path(&mut self, path: PathBuf) {
    match std::fs::read_to_string(&path) {
      Ok(text) => {
        tracing::info!("loaded script {}", path.display());
        self.load_script_text(text, Some(path.clone()));
        self.set_setup_status(format!("Loaded {}", path.display()));
      }
      Err(err) => {
        tracing::warn!("failed to load script {}: {err}", path.display());
        self.set_setup_status(format!("Failed to load {}: {err}", path.display()));
      }
    }
  }

  fn set_webcam_mode(&mut self, mode: WebcamMode) {
    if mode != WebcamMode::Off {
      self.last_active_webcam_mode = mode;
    }
    let prev_mode = self.config.webcam.mode;
    self.config.webcam.mode = mode;
    if prev_mode != mode {
      if (prev_mode == WebcamMode::Pip) != (mode == WebcamMode::Pip) {
        self.needs_relayout = true;
      }
      self.schedule_debounced_config_save(Instant::now());
      self.sync_setup_draft_config();
    }

    if mode == WebcamMode::Detached {
      self.open_camera_window();
      if self.video_capture.is_none() && !self.webcam_start_in_flight {
        self.start_webcam_capture();
      }
    } else {
      self.close_camera_window();
      if mode == WebcamMode::Off {
        self.stop_webcam_pipeline();
        self.webcam_status = None;
        self.clear_status_message_if_starts_with("Webcam ");
      } else if (self.overlay_visible || self.wayland.is_none())
        && self.video_capture.is_none()
        && !self.webcam_start_in_flight
      {
        self.start_webcam_capture();
      }
    }

    self.sync_overlay_blur();
    self.needs_redraw = true;
    self.ensure_playback_timer();
    self.sync_setup_voice_state();
    self.sync_shared_status();
    self.sync_tray();
  }

  fn start_webcam_capture(&mut self) {
    if self.config.webcam.mode == WebcamMode::Off {
      return;
    }
    self.webcam_start_generation = self.webcam_start_generation.wrapping_add(1);
    let generation = self.webcam_start_generation;
    let cfg = self.config.webcam.clone();
    let remote = self.webcam_remote_override.clone();

    if let Some(rt) = &self.wayland {
      // Spawn portal/PipeWire acquisition on a helper thread so an interactive Camera portal prompt
      // never blocks Wayland event loop dispatching or vsync rendering.
      let slot = Arc::new(VideoFrameSlot::new());
      let tx = rt.async_tx.clone();
      self.webcam_start_in_flight = true;
      self.webcam_status = Some("Starting webcam stream…".to_string());
      self.sync_setup_voice_state();

      match std::thread::Builder::new()
        .name("kprompter-webcam-start".to_string())
        .spawn(move || {
          let result = VideoCaptureHandle::start_with_remote(&cfg, remote, Arc::clone(&slot));
          let _ = tx.send(UiAsyncEvent::WebcamStartResult {
            generation,
            slot,
            result,
          });
        }) {
        Ok(_) => {
          self.ensure_playback_timer();
        }
        Err(err) => {
          self.webcam_start_in_flight = false;
          self.handle_webcam_start_failure(err.to_string());
        }
      }
    } else {
      match VideoCaptureHandle::start_with_remote(&cfg, remote, Arc::clone(&self.video_frame_slot))
      {
        Ok(handle) => {
          self.video_capture = Some(handle);
          self.last_video_seq = 0;
          self.webcam_status = None;
          self.clear_status_message_if_starts_with("Webcam ");
        }
        Err(err) => {
          self.handle_webcam_start_failure(err.to_string());
        }
      }
    }
  }

  fn restart_webcam_capture(&mut self) {
    self.stop_webcam_pipeline();
    if self.config.webcam.mode != WebcamMode::Off {
      self.start_webcam_capture();
    }
  }

  fn stop_webcam_pipeline(&mut self) {
    self.webcam_start_generation = self.webcam_start_generation.wrapping_add(1);
    self.webcam_start_in_flight = false;
    self.video_capture = None;
    self.video_frame_slot.clear();
    self.last_video_seq = 0;
    if self.webcam_status.as_deref() == Some("Starting webcam stream…") {
      self.webcam_status = None;
    }
    if let Some(rt) = &mut self.wayland {
      rt.webcam_renderer = None;
      rt.webcam_renderer_format = None;
      if let Some(cam) = &mut rt.camera_window {
        cam.webcam_renderer = None;
        cam.needs_redraw = true;
      }
    }
  }

  fn handle_webcam_start_failure(&mut self, reason: String) {
    let msg = format!(
      "Webcam unavailable ({reason}). Switched to Off — check camera permissions or PipeWire."
    );
    tracing::warn!("{msg}");
    let was_pip = self.config.webcam.mode == WebcamMode::Pip;
    self.config.webcam.mode = WebcamMode::Off;
    if was_pip {
      self.needs_relayout = true;
    }
    self.stop_webcam_pipeline();
    self.close_camera_window();
    self.webcam_status = Some(msg.clone());
    self.set_status_message(msg);
    self.sync_overlay_blur();
    self.sync_setup_draft_config();
    self.sync_setup_voice_state();
    self.sync_shared_status();
    self.sync_tray();
    self.needs_redraw = true;
  }

  fn refresh_video_devices_async(&mut self) {
    let Some(rt) = &self.wayland else {
      return;
    };
    let tx = rt.async_tx.clone();
    let _ = std::thread::Builder::new()
      .name("kprompter-video-enum".to_string())
      .spawn(move || {
        let devices = VideoCaptureHandle::list_video_sources();
        let _ = tx.send(UiAsyncEvent::VideoDevicesRefreshed(devices));
      });
  }

  fn sync_global_shortcuts(&mut self) {
    if !self.config.shortcuts.enabled {
      if let Some(rt) = &mut self.wayland {
        rt.global_shortcuts = None;
      }
      self.shortcuts_status = Some("Disabled in configuration".to_string());
      self.sync_setup_voice_state();
      return;
    }

    let Some(rt) = &mut self.wayland else {
      self.shortcuts_status = Some("Unavailable in headless mode".to_string());
      return;
    };
    if rt.global_shortcuts.is_some() {
      return;
    }
    let tx = rt.action_tx.clone();
    let async_tx = rt.async_tx.clone();
    match GlobalShortcutsHandle::spawn_with_status(tx, move |ev| {
      let _ = async_tx.send(UiAsyncEvent::GlobalShortcutsEvent(ev));
    }) {
      Ok(handle) => {
        rt.global_shortcuts = Some(handle);
        self.shortcuts_status = Some("Active (XDG GlobalShortcuts portal)".to_string());
      }
      Err(err) => {
        tracing::info!("GlobalShortcuts portal unavailable; continuing without it: {err}");
        let detail = match &err {
          crate::ipc::IpcError::Portal(msg) => msg.clone(),
          other => format!("{other}. Use `kprompter ctl` or compositor keybindings."),
        };
        self.shortcuts_status = Some(format!("Unavailable: {detail}"));
      }
    }
    self.sync_setup_voice_state();
  }

  fn configure_global_shortcuts(&mut self) {
    if !self.config.shortcuts.enabled {
      let msg =
        "Global shortcuts are disabled — enable 'Enable Global Shortcuts' first.".to_string();
      self.shortcuts_status = Some(msg.clone());
      self.set_setup_status(msg);
      self.sync_setup_voice_state();
      return;
    }

    let has_handle = self
      .wayland
      .as_ref()
      .is_some_and(|rt| rt.global_shortcuts.is_some());
    if !has_handle && self.wayland.is_some() {
      self.sync_global_shortcuts();
    }

    if let Some(rt) = &self.wayland
      && let Some(handle) = &rt.global_shortcuts
    {
      handle.request_configure();
      self.set_setup_status("Opening desktop GlobalShortcuts configuration…".to_string());
    } else {
      let msg = match self.shortcuts_status.as_deref() {
        Some(existing)
          if existing.starts_with("Inactive")
            || existing.starts_with("Unavailable")
            || existing.starts_with("GlobalShortcuts") =>
        {
          existing.to_string()
        }
        _ => "GlobalShortcuts portal is unavailable on this session; use `kprompter ctl` commands."
          .to_string(),
      };
      self.shortcuts_status = Some(msg.clone());
      self.set_setup_status(msg);
      self.sync_setup_voice_state();
    }
  }

  fn refresh_installed_models(&mut self) {
    self.installed_models = scan_installed_models(&self.models_dir);
  }

  fn voice_ready(&self) -> bool {
    self.playback.mode() == PlaybackMode::VoiceSync
      || (self.installed_models.contains("silero-vad")
        && self
          .installed_models
          .contains(&self.config.speech.active_model))
  }

  fn next_speech_epoch(&mut self) -> u64 {
    self.speech_epoch = self.speech_epoch.wrapping_add(1);
    self.speech_epoch
  }

  fn notify_speech_manual_jump(&mut self, token_idx: usize) {
    let epoch = self.next_speech_epoch();
    if let Some(worker) = &self.speech_worker {
      worker.send(SpeechCommand::ManualJump { token_idx, epoch });
    }
  }

  fn notify_speech_reset(&mut self) {
    let epoch = self.next_speech_epoch();
    if let Some(worker) = &self.speech_worker {
      worker.send(SpeechCommand::Reset { epoch });
    }
  }

  fn notify_speech_update_script(&mut self, anchor_token_idx: usize) {
    let epoch = self.next_speech_epoch();
    if let Some(worker) = &self.speech_worker {
      worker.send(SpeechCommand::UpdateScript {
        doc: self.script_doc.clone(),
        anchor_token_idx,
        epoch,
      });
    }
  }

  fn sync_speech_worker_paused(&self) {
    if let Some(worker) = &self.speech_worker {
      worker.send(SpeechCommand::SetPaused(
        self.playback.state() != PlaybackState::Playing,
      ));
    }
  }

  fn apply_mic_mute_state(&mut self, muted: bool) {
    self.mic_muted.store(muted, Ordering::Relaxed);
    if let Some(cap) = &self.audio_capture {
      cap.set_muted(muted);
    }
    if muted {
      self.playback.clear_voice_speaking();
      self.notify_speech_manual_jump(self.playback.current_token_idx());
    }
  }

  fn ensure_audio_capture(&mut self) -> Result<(), String> {
    if self.audio_capture.is_some() {
      return Ok(());
    }
    match AudioCaptureHandle::start(
      self.config.audio.source_node.clone(),
      Arc::clone(&self.mic_muted),
      Arc::clone(&self.vu_meter),
      AUDIO_RING_CAPACITY,
    ) {
      Ok((handle, consumer)) => {
        self.audio_capture = Some(handle);
        self.audio_consumer = Some(consumer);
        Ok(())
      }
      Err(err) => Err(err.to_string()),
    }
  }

  fn stop_audio_capture(&mut self) {
    self.speech_worker = None;
    self.audio_capture = None;
    self.audio_consumer = None;
    self.vu_meter.store(0.0, 0.0);
  }

  fn restart_audio_capture(&mut self) -> Result<(), String> {
    self.stop_audio_capture();
    self.ensure_audio_capture()
  }

  fn shutdown_voice_pipeline(&mut self) {
    self.speech_restart_after = None;
    self.speech_worker = None;
    self.audio_capture = None;
    self.audio_consumer = None;
    self.vu_meter.store(0.0, 0.0);
  }

  fn spawn_speech_worker_from_current_capture(&mut self) -> Result<(), String> {
    self.refresh_installed_models();
    let mgr = ModelManager::new(self.models_dir.clone());
    let paths = mgr
      .resolve_voice_sync_paths_with_custom(
        &self.config.speech.active_model,
        &self.config.speech.custom_models,
      )
      .map_err(|err| {
        format!("Voice Sync unavailable ({err}). Download required models to enable Voice Sync.")
      })?;

    let mut consumer = self
      .audio_consumer
      .take()
      .ok_or_else(|| "Audio capture consumer unavailable".to_string())?;
    {
      use ringbuf::traits::Consumer as _;
      let mut sink = [0.0_f32; 512];
      while consumer.pop_slice(&mut sink) > 0 {}
    }

    let worker = SpeechWorkerHandle::spawn_sherpa(
      consumer,
      &paths,
      &self.config.speech,
      self.script_doc.clone(),
      self.playback.current_token_idx(),
      Arc::clone(&self.shared_cursor),
    )
    .map_err(|err| format!("Voice Sync engine failed ({err}). Switched to Manual WPM."))?;

    self.speech_worker = Some(worker);
    self.sync_speech_worker_paused();
    self.notify_speech_manual_jump(self.playback.current_token_idx());
    Ok(())
  }

  fn set_playback_mode(&mut self, mode: PlaybackMode) {
    match mode {
      PlaybackMode::ManualWpm => {
        self.speech_restart_after = None;
        self.speech_worker = None;
        self.playback.set_mode(PlaybackMode::ManualWpm);
        self.voice_status = None;
        if !self.setup_open {
          self.stop_audio_capture();
        }
        self.needs_redraw = true;
        self.sync_setup_voice_state();
      }
      PlaybackMode::VoiceSync => {
        if self.playback.mode() == PlaybackMode::VoiceSync
          && self.speech_worker.is_some()
          && self.audio_capture.is_some()
        {
          return;
        }
        self.refresh_installed_models();
        let mgr = ModelManager::new(self.models_dir.clone());
        if let Err(err) = mgr.resolve_voice_sync_paths_with_custom(
          &self.config.speech.active_model,
          &self.config.speech.custom_models,
        ) {
          self.fallback_to_manual_wpm_with_setup(
            format!(
              "Voice Sync unavailable ({err}). Download required models to enable Voice Sync."
            ),
            true,
          );
          return;
        }
        if (self.audio_capture.is_none() || self.audio_consumer.is_none())
          && let Err(err) = self.restart_audio_capture()
        {
          self.fallback_to_manual_wpm_with_setup(
            format!("Voice Sync unavailable ({err}). Switched to Manual WPM."),
            true,
          );
          return;
        }
        if let Err(err) = self.spawn_speech_worker_from_current_capture() {
          self.fallback_to_manual_wpm_with_setup(err, true);
          return;
        }
        self.speech_restart_after = None;
        self.playback.set_mode(PlaybackMode::VoiceSync);
        self.voice_status = None;
        self.set_status_message("Voice Sync active".to_string());
        self.needs_redraw = true;
        self.ensure_playback_timer();
        self.sync_setup_voice_state();
      }
    }
  }

  fn fallback_to_manual_wpm(&mut self, reason: String) {
    self.fallback_to_manual_wpm_with_setup(reason, false);
  }

  fn should_open_setup_on_voice_fallback(&self, open_setup: bool) -> bool {
    if !open_setup || self.setup_open {
      return false;
    }
    #[cfg(test)]
    if self.test_open_setup_on_fallback {
      return true;
    }
    self.wayland.is_some()
  }

  fn fallback_to_manual_wpm_with_setup(&mut self, reason: String, open_setup: bool) {
    self.speech_restart_after = None;
    self.speech_worker = None;
    self.playback.set_mode(PlaybackMode::ManualWpm);
    tracing::warn!("{reason}");
    self.voice_status = Some(reason.clone());
    self.set_status_message(reason);
    if self.should_open_setup_on_voice_fallback(open_setup) {
      self.open_setup_window();
      if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
      {
        setup.state.active_section = SettingsSection::VoiceModels;
        setup.needs_redraw = true;
      }
    }
    if !self.setup_open {
      self.stop_audio_capture();
    }
    self.needs_redraw = true;
    self.sync_setup_voice_state();
  }

  fn toggle_mic_mute(&mut self) {
    let next = !self.config.audio.muted;
    self.config.audio.muted = next;
    self.apply_mic_mute_state(next);
    self.schedule_debounced_config_save(Instant::now());
    self.sync_setup_draft_config();
    self.sync_setup_voice_state();
    self.needs_redraw = true;
  }

  fn refresh_audio_sources_async(&mut self) {
    let Some(rt) = &self.wayland else {
      return;
    };
    let tx = rt.async_tx.clone();
    std::thread::spawn(move || {
      let sources = AudioCaptureHandle::list_audio_sources();
      let _ = tx.send(UiAsyncEvent::AudioSourcesRefreshed(sources));
    });
  }

  fn enqueue_model_download(&mut self, model_id: String) {
    if ModelManager::find_spec(&model_id).is_none() {
      self.set_setup_status(format!("Unknown model '{model_id}'"));
      return;
    }
    if self
      .active_download
      .as_ref()
      .is_some_and(|d| d.model_id == model_id)
      || self.download_queue.iter().any(|q| q == &model_id)
    {
      return;
    }
    self.download_queue.push_back(model_id);
    self.start_next_download_if_idle();
  }

  fn start_next_download_if_idle(&mut self) {
    if self.active_download.is_some() {
      return;
    }
    let Some(tx) = self.wayland.as_ref().map(|rt| rt.async_tx.clone()) else {
      return;
    };
    let Some(next_id) = self.download_queue.pop_front() else {
      return;
    };
    self.active_download = Some(DownloadProgress {
      model_id: next_id.clone(),
      downloaded_bytes: 0,
      total_bytes: None,
      stage: DownloadStage::Downloading,
    });
    self.set_setup_status(format!("Downloading '{next_id}'…"));
    self.sync_setup_voice_state();

    let models_dir = self.models_dir.clone();
    let custom_models = self.config.speech.custom_models.clone();
    let _ = std::thread::Builder::new()
      .name("kprompter-model-dl".to_string())
      .spawn(move || {
        let mgr = ModelManager::new(models_dir);
        let mut last_stage: Option<DownloadStage> = None;
        let mut last_sent = Instant::now() - DOWNLOAD_PROGRESS_MIN_INTERVAL;
        let res = mgr.download_model_with_override(
          &next_id,
          &custom_models,
          None,
          None,
          None,
          |progress| {
            let stage_changed = last_stage != Some(progress.stage);
            let now = Instant::now();
            if stage_changed
              || now.saturating_duration_since(last_sent) >= DOWNLOAD_PROGRESS_MIN_INTERVAL
            {
              last_stage = Some(progress.stage);
              last_sent = now;
              let _ = tx.send(UiAsyncEvent::ModelDownloadProgress(progress));
            }
          },
        );
        let _ = tx.send(UiAsyncEvent::ModelDownloadFinished {
          model_id: next_id,
          result: res.map_err(|err| err.to_string()),
        });
      });
  }

  fn verify_model(&mut self, model_id: String) {
    let models_dir = self.models_dir.clone();
    if let Some(rt) = &self.wayland {
      let tx = rt.async_tx.clone();
      self.set_setup_status(format!("Verifying '{model_id}'…"));
      std::thread::spawn(move || {
        let mgr = ModelManager::new(models_dir);
        let res = mgr
          .verify_installed(&model_id)
          .map_err(|err| err.to_string());
        let _ = tx.send(UiAsyncEvent::ModelVerifyFinished {
          model_id,
          result: res,
        });
      });
    } else {
      let mgr = ModelManager::new(models_dir);
      let msg = match mgr.verify_installed(&model_id) {
        Ok(true) => format!("Model '{model_id}' verified OK"),
        Ok(false) => format!("Model '{model_id}' failed SHA-256 verification"),
        Err(err) => format!("Failed to verify '{model_id}': {err}"),
      };
      self.set_setup_status(msg);
    }
  }

  fn remove_model(&mut self, model_id: String) {
    if self
      .active_download
      .as_ref()
      .is_some_and(|d| d.model_id == model_id)
      || self.download_queue.iter().any(|q| q == &model_id)
    {
      self.set_setup_status(format!(
        "Cannot remove '{model_id}' while download is in progress"
      ));
      return;
    }

    let affects_active = model_id == "silero-vad" || model_id == self.config.speech.active_model;
    if affects_active && self.playback.mode() == PlaybackMode::VoiceSync {
      self.set_playback_mode(PlaybackMode::ManualWpm);
    }

    let mgr = ModelManager::new(self.models_dir.clone());
    match mgr.remove_model(&model_id) {
      Ok(()) => {
        self.refresh_installed_models();
        self.set_setup_status(format!("Removed model '{model_id}'"));
        self.needs_redraw = true;
        self.sync_setup_voice_state();
      }
      Err(err) => {
        self.refresh_installed_models();
        self.set_setup_status(format!("Failed to remove '{model_id}': {err}"));
        self.sync_setup_voice_state();
      }
    }
  }

  fn schedule_debounced_config_save(&mut self, now: Instant) {
    self.config_dirty = true;
    self.config_save_after = Some(now + CONFIG_SAVE_DEBOUNCE);
    self.ensure_config_save_timer();
  }

  fn flush_config_if_dirty(&mut self) {
    self.config_save_after = None;
    if self.config_dirty {
      self.persist_config();
    }
  }

  fn poll_debounced_config_save(&mut self, now: Instant) -> bool {
    let Some(deadline) = self.config_save_after else {
      return false;
    };
    if now < deadline {
      return false;
    }
    self.flush_config_if_dirty();
    true
  }

  fn ensure_config_save_timer(&mut self) {
    let Some(deadline) = self.config_save_after else {
      return;
    };
    let Some(rt) = &mut self.wayland else {
      return;
    };
    if rt.config_save_timer_armed {
      return;
    }
    let timer = Timer::from_deadline(deadline);
    if rt
      .loop_handle
      .insert_source(timer, |_, _, app| app.on_config_save_timer())
      .is_ok()
    {
      rt.config_save_timer_armed = true;
    }
  }

  fn on_config_save_timer(&mut self) -> TimeoutAction {
    let now = Instant::now();
    if let Some(deadline) = self.config_save_after {
      if now < deadline {
        return TimeoutAction::ToInstant(deadline);
      }
      self.flush_config_if_dirty();
    }
    if let Some(rt) = &mut self.wayland {
      rt.config_save_timer_armed = false;
    }
    TimeoutAction::Drop
  }

  fn restart_speech_worker_for_current_config(&mut self) {
    if self.playback.mode() != PlaybackMode::VoiceSync {
      return;
    }
    self.speech_worker = None;
    if (self.audio_capture.is_none() || self.audio_consumer.is_none())
      && let Err(err) = self.restart_audio_capture()
    {
      self.fallback_to_manual_wpm(format!(
        "Voice Sync unavailable ({err}). Switched to Manual WPM."
      ));
      return;
    }
    if self.audio_consumer.is_some()
      && let Err(err) = self.spawn_speech_worker_from_current_capture()
    {
      self.fallback_to_manual_wpm(err);
    } else {
      self.voice_status = None;
      self.sync_setup_voice_state();
    }
  }

  fn schedule_debounced_speech_restart(&mut self, now: Instant) {
    self.speech_restart_after = Some(now + SPEECH_RESTART_DEBOUNCE);
    self.ensure_speech_restart_timer();
  }

  fn flush_speech_restart_if_pending(&mut self) {
    if self.speech_restart_after.take().is_some() {
      self.restart_speech_worker_for_current_config();
    }
  }

  fn poll_debounced_speech_restart(&mut self, now: Instant) -> bool {
    let Some(deadline) = self.speech_restart_after else {
      return false;
    };
    if now < deadline {
      return false;
    }
    self.flush_speech_restart_if_pending();
    true
  }

  fn ensure_speech_restart_timer(&mut self) {
    let Some(deadline) = self.speech_restart_after else {
      return;
    };
    let Some(rt) = &mut self.wayland else {
      return;
    };
    if rt.speech_restart_timer_armed {
      return;
    }
    let timer = Timer::from_deadline(deadline);
    if rt
      .loop_handle
      .insert_source(timer, |_, _, app| app.on_speech_restart_timer())
      .is_ok()
    {
      rt.speech_restart_timer_armed = true;
    }
  }

  fn on_speech_restart_timer(&mut self) -> TimeoutAction {
    let now = Instant::now();
    if let Some(deadline) = self.speech_restart_after {
      if now < deadline {
        return TimeoutAction::ToInstant(deadline);
      }
      self.flush_speech_restart_if_pending();
    }
    if let Some(rt) = &mut self.wayland {
      rt.speech_restart_timer_armed = false;
    }
    TimeoutAction::Drop
  }

  /// Persists the current configuration to `AppConfig::default_path()`.
  pub fn persist_config(&mut self) {
    #[cfg(test)]
    let path = if let Some(path) = &self.test_config_path {
      path.clone()
    } else if self.wayland.is_none() {
      // Headless unit tests without an explicit test config path avoid touching user config.
      self.config_dirty = false;
      self.config_save_after = None;
      return;
    } else {
      AppConfig::default_path()
    };
    #[cfg(not(test))]
    let path = AppConfig::default_path();

    self.config_save_after = None;
    if let Err(err) = self.config.save(&path) {
      tracing::warn!("failed to save config to {}: {err}", path.display());
    } else {
      self.config_dirty = false;
    }
  }

  /// Creates a headless [`WaylandApp`] instance without a compositor connection for testing or inspection.
  pub fn new_headless(config: AppConfig) -> Self {
    let mut playback = PlaybackController::new(
      config.playback.manual_wpm,
      config.playback.countdown_enabled,
      config.playback.countdown_seconds,
    );
    playback.set_countdown_after_pause(config.playback.countdown_after_pause);
    let input_region = InputRegionState::new(!config.overlay_interactive_default);
    let logical_w = config.geometry.width.max(DragResizeController::MIN_WIDTH);
    let logical_h = config.geometry.height.max(DragResizeController::MIN_HEIGHT);
    let mic_muted = Arc::new(AtomicBool::new(config.audio.muted));
    let models_dir = AppConfig::models_dir();
    let last_active_webcam_mode = if config.webcam.mode != WebcamMode::Off {
      config.webcam.mode
    } else {
      WebcamMode::Underlay
    };
    Self {
      config,
      playback,
      input_region,
      drag: DragResizeController::default(),
      drag_start_geom: OverlayGeometry::default(),
      scale: FractionalScale::default(),
      logical_size: (logical_w, logical_h),
      script_doc: ScriptDocument::default(),
      raw_script_text: String::new(),
      script_path: None,
      content_height: 0.0,
      outputs: Vec::new(),
      overlay_visible: true,
      setup_open: false,
      has_tray: false,
      keyboard_focus: false,
      hud_pointer_captured: false,
      exit: false,
      needs_relayout: true,
      needs_redraw: false,
      pending_reanchor_token: None,
      config_dirty: false,
      config_save_after: None,
      last_tick: Instant::now(),
      spring_settling_until: None,
      countdown_flash_until: None,
      last_camera_click_at: None,
      speech_worker: None,
      audio_capture: None,
      audio_consumer: None,
      shared_cursor: Arc::new(SharedCursorState::new()),
      last_cursor_seq: 0,
      speech_epoch: 0,
      speech_restart_after: None,
      mic_muted,
      vu_meter: Arc::new(VuMeterAtomic::new()),
      models_dir,
      installed_models: HashSet::new(),
      audio_sources: Vec::new(),
      active_download: None,
      download_queue: VecDeque::new(),
      voice_status: None,
      last_status_message: None,
      status_message_expires_at: None,
      video_frame_slot: Arc::new(VideoFrameSlot::new()),
      video_capture: None,
      webcam_start_generation: 0,
      webcam_start_in_flight: false,
      last_video_seq: 0,
      last_active_webcam_mode,
      video_devices: Vec::new(),
      webcam_status: None,
      webcam_remote_override: None,
      shared_status: Arc::new(SharedAppStatus::default()),
      shortcuts_status: None,
      dbus_available: false,
      wayland: None,
      #[cfg(test)]
      test_font_system: None,
      #[cfg(test)]
      test_config_path: None,
      #[cfg(test)]
      test_xdg_shell_available: None,
      #[cfg(test)]
      test_open_setup_on_fallback: false,
      #[cfg(test)]
      test_closed_resolution: None,
    }
  }

  #[cfg(test)]
  pub(crate) fn new_for_test(config: AppConfig) -> Self {
    Self::new_headless(config)
  }

  #[cfg(test)]
  pub(crate) fn set_open_setup_on_fallback_for_test(&mut self, enabled: bool) {
    self.test_open_setup_on_fallback = enabled;
  }

  #[cfg(test)]
  pub(crate) fn set_models_dir_for_test(&mut self, dir: PathBuf) {
    self.models_dir = dir;
    self.refresh_installed_models();
  }

  #[cfg(test)]
  pub(crate) fn set_has_tray_for_test(&mut self, has_tray: bool) {
    self.has_tray = has_tray;
  }

  #[cfg(test)]
  pub(crate) fn set_config_path_for_test(&mut self, path: PathBuf) {
    self.test_config_path = Some(path);
  }

  #[cfg(test)]
  pub(crate) fn set_xdg_shell_available_for_test(&mut self, available: bool) {
    self.test_xdg_shell_available = Some(available);
  }

  fn sync_tray(&mut self) {
    if self.exit {
      return;
    }
    let snapshot = self.tray_snapshot();
    let Some(rt) = &mut self.wayland else {
      return;
    };
    if rt.last_tray_snapshot == Some(snapshot) {
      return;
    }
    if let Some(tray) = &rt.tray {
      tray.update(snapshot);
      rt.last_tray_snapshot = Some(snapshot);
    }
  }

  fn overlay_wl_surface(&self) -> Option<wl_surface::WlSurface> {
    self
      .wayland
      .as_ref()
      .and_then(|rt| rt.shell.as_ref())
      .map(|s| s.wl_surface().clone())
  }

  fn active_output_logical_size(&self) -> (u32, u32) {
    let Some(rt) = &self.wayland else {
      return (0, 0);
    };
    if let Some(active) = &rt.layer_lifecycle.active_output
      && let Some(tracked) = rt.tracked_outputs.iter().find(|t| &t.wl_output == active)
    {
      return tracked.info.logical_size;
    }
    self
      .outputs
      .first()
      .map_or((0, 0), |info| info.logical_size)
  }

  fn reading_line_y(&self) -> f32 {
    self.logical_size.1 as f32 * self.config.reading_line_ratio.clamp(0.0, 1.0)
  }

  fn has_new_video_frame(&self) -> bool {
    self.overlay_visible
      && matches!(
        self.config.webcam.mode,
        WebcamMode::Underlay | WebcamMode::Pip
      )
      && self.video_frame_slot.latest_seq() != self.last_video_seq
  }

  fn has_new_camera_window_frame(&self) -> bool {
    self.config.webcam.mode == WebcamMode::Detached
      && self
        .wayland
        .as_ref()
        .is_some_and(|rt| rt.camera_window.is_some())
      && self.video_frame_slot.latest_seq() != self.last_video_seq
  }

  fn is_animating(&self) -> bool {
    if matches!(
      self.playback.state(),
      PlaybackState::Playing | PlaybackState::Countdown { .. }
    ) {
      return true;
    }
    if self.drag.is_active() || self.playback.is_settling() || self.has_new_video_frame() {
      return true;
    }
    let now = Instant::now();
    self
      .spring_settling_until
      .is_some_and(|deadline| now < deadline)
      || self
        .countdown_flash_until
        .is_some_and(|deadline| now < deadline)
  }

  fn mark_spring_settling(&mut self) {
    self.spring_settling_until = Some(Instant::now() + SPRING_SETTLE_DURATION);
    self.ensure_playback_timer();
  }

  fn rebuild_outputs(&mut self, excluding: Option<&wl_output::WlOutput>) {
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let mut tracked = Vec::new();
    let mut infos = Vec::new();
    for wl_out in rt.output_state.outputs() {
      if excluding == Some(&wl_out) {
        continue;
      }
      let Some(info) = rt.output_state.info(&wl_out) else {
        continue;
      };
      let name = info
        .name
        .clone()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("output-{}", info.id));
      let description = info.description.clone().unwrap_or_default();
      let logical_size = resolve_output_logical_size(&info);
      let out_info = OutputInfo {
        name,
        description,
        logical_size,
      };
      infos.push(out_info.clone());
      tracked.push(TrackedOutput {
        info: out_info,
        wl_output: wl_out,
      });
    }
    rt.tracked_outputs = tracked;
    self.outputs = infos;
  }

  fn sync_initial_seats(&mut self) {
    let seats: Vec<wl_seat::WlSeat> = self
      .wayland
      .as_ref()
      .map(|rt| rt.seat_state.seats().collect())
      .unwrap_or_default();
    for seat in seats {
      self.ensure_seat_tracked(&seat);
    }
  }

  fn ensure_seat_tracked(&mut self, seat: &wl_seat::WlSeat) {
    let Some(rt) = &mut self.wayland else {
      return;
    };
    if rt.seats.iter().any(|s| &s.seat == seat) {
      return;
    }
    let data_device = rt
      .data_device_manager
      .as_ref()
      .map(|mgr| mgr.get_data_device(&rt.qh, seat));
    rt.seats.push(SeatObject {
      seat: seat.clone(),
      keyboard: None,
      pointer: None,
      data_device,
    });
  }

  fn create_overlay_surface(&mut self) -> Result<(), AppError> {
    let out_idx = select_output(&self.outputs, self.config.pinned_output.as_deref());

    let Some(rt) = &mut self.wayland else {
      return Ok(());
    };

    let (target_wl_output, target_name, out_w) = match out_idx {
      Some(idx) => {
        let tracked = &rt.tracked_outputs[idx];
        (
          Some(tracked.wl_output.clone()),
          Some(tracked.info.name.clone()),
          tracked.info.logical_size.0,
        )
      }
      None => (None, None, 0),
    };

    let use_layer_shell = match (self.config.shell_mode, &rt.layer_shell, &rt.xdg_shell) {
      (ShellMode::LayerShell, Some(_), _) => true,
      (ShellMode::LayerShell, None, Some(_)) => {
        tracing::info!("zwlr_layer_shell_v1 unavailable; falling back to xdg_toplevel overlay");
        false
      }
      (ShellMode::XdgToplevel, _, Some(_)) => false,
      (ShellMode::XdgToplevel, Some(_), None) => {
        tracing::info!("xdg_wm_base unavailable; falling back to wlr-layer-shell overlay");
        true
      }
      (_, None, None) => return Err(AppError::NoShellAvailable),
    };

    rt.surface_serial = rt.surface_serial.wrapping_add(1);
    let scale_tag = rt.surface_serial;
    let surface = rt.compositor.create_surface(&rt.qh);

    let viewport = rt
      .viewporter
      .as_ref()
      .and_then(|vp| vp.get().ok())
      .map(|vp| OwnedViewport(vp.get_viewport(&surface, &rt.qh, ())));

    let fractional_scale = rt
      .fractional_scale_manager
      .as_ref()
      .and_then(|fsm| fsm.get().ok())
      .map(|fsm| {
        OwnedFractionalScale(fsm.get_fractional_scale(&surface, &rt.qh, SurfaceScaleTag(scale_tag)))
      });

    let init_w = self
      .config
      .geometry
      .width
      .max(DragResizeController::MIN_WIDTH);
    let init_h = self
      .config
      .geometry
      .height
      .max(DragResizeController::MIN_HEIGHT);
    self.logical_size = (init_w, init_h);

    let (shell, interactivity) = if use_layer_shell {
      let layer_shell = rt
        .layer_shell
        .as_ref()
        .expect("layer_shell checked present");
      let layer = layer_shell.create_layer_surface(
        &rt.qh,
        surface,
        Layer::Overlay,
        Some(APP_ID),
        target_wl_output.as_ref(),
      );
      layer.set_layer(Layer::Overlay);
      layer.set_exclusive_zone(-1);
      layer.set_size(init_w, init_h);
      apply_layer_anchor_and_margin(&layer, self.config.geometry, out_w);

      let interactivity = desired_layer_interactivity(&self.input_region);
      layer.set_keyboard_interactivity(interactivity);
      (OverlayShell::Layer(layer), Some(interactivity))
    } else {
      let xdg_shell = rt.xdg_shell.as_ref().expect("xdg_shell checked present");
      let window = xdg_shell.create_window(surface, WindowDecorations::RequestClient, &rt.qh);
      window.set_app_id(APP_ID);
      apply_toplevel_icon(rt, &window);
      window.set_title(APP_TITLE);
      window.set_min_size(Some((
        DragResizeController::MIN_WIDTH,
        DragResizeController::MIN_HEIGHT,
      )));
      window.set_window_geometry(0, 0, init_w, init_h);
      (OverlayShell::Xdg(window), None)
    };

    let (phys_w, phys_h) = self.scale.logical_to_physical(init_w, init_h);
    let raw_display = wayland_display_handle(&rt.conn);
    let raw_window = wayland_window_handle(shell.wl_surface());
    let allow_adapter_switch = rt.setup_window.is_none();
    let (configured_surface, adapter_switched) = rt.wgpu.create_surface_with_fallback(
      raw_display,
      raw_window,
      phys_w,
      phys_h,
      allow_adapter_switch,
    )?;

    if adapter_switched {
      rt.overlay_renderer = None;
      rt.webcam_renderer = None;
      rt.webcam_renderer_format = None;
      rt.overlay_hud = None;
      rt.overlay_hud_format = None;
    }

    let renderer_needs_init = rt
      .overlay_renderer
      .as_ref()
      .is_none_or(|r| r.format() != configured_surface.format());
    if renderer_needs_init {
      rt.overlay_renderer = Some(OverlayRenderer::new(&rt.wgpu, configured_surface.format()));
    }

    rt.overlay_gpu = Some(configured_surface);
    rt.viewport = viewport;
    rt.fractional_scale = fractional_scale;
    rt.shell = Some(shell);
    rt.layer_lifecycle.on_surface_created(if use_layer_shell {
      target_wl_output
    } else {
      None
    });
    rt.active_output_name = if use_layer_shell { target_name } else { None };
    rt.current_interactivity = interactivity;
    rt.active_scale_tag = scale_tag;
    rt.configured = false;
    rt.frame_pending = false;
    rt.frame_callback_queued = false;
    rt.resize_awaiting_configure = false;
    rt.xdg_was_resizing = false;
    rt.render_retry_after = None;

    self.needs_relayout = true;
    self.needs_redraw = true;

    let rects = self.input_region.active_rects(init_w as i32, init_h as i32);
    self.set_input_region_pending(&rects);
    self.sync_overlay_blur();

    if let Some(rt) = &self.wayland
      && let Some(shell) = &rt.shell
      && !rt.blur_state.is_active()
    {
      shell.commit();
    }

    Ok(())
  }

  fn destroy_overlay_surface(&mut self) {
    self.keyboard_focus = false;
    self.hud_pointer_captured = false;
    self.input_region.reset_hover();

    let Some(rt) = &mut self.wayland else {
      return;
    };
    // Drop GPU swapchain surface & renderers before destroying Wayland surface / viewport / scale.
    rt.overlay_gpu = None;
    rt.webcam_renderer = None;
    rt.webcam_renderer_format = None;
    rt.overlay_hud = None;
    rt.overlay_hud_format = None;
    if let Some(shell) = &rt.shell {
      let manager = rt.blur_manager.as_ref().and_then(|m| m.get().ok());
      rt.blur_state.unset(manager, shell.wl_surface());
    }
    rt.viewport = None;
    rt.fractional_scale = None;
    rt.shell = None;
    rt.layer_lifecycle.on_surface_destroyed();
    rt.active_output_name = None;
    rt.current_interactivity = None;
    rt.configured = false;
    rt.frame_pending = false;
    rt.frame_callback_queued = false;
    rt.resize_awaiting_configure = false;
    rt.xdg_was_resizing = false;
    rt.render_retry_after = None;
  }

  fn prepare_open_setup(&mut self, has_xdg_shell: bool) -> bool {
    if !has_xdg_shell {
      tracing::warn!("xdg-shell unavailable; cannot open Setup window");
      self.setup_open = false;
      return false;
    }
    self.setup_open = true;
    self.needs_redraw = true;
    true
  }

  fn open_setup_window(&mut self) {
    let has_xdg_shell = match &self.wayland {
      Some(rt) => rt.xdg_shell.is_some(),
      None => {
        #[cfg(test)]
        {
          self.test_xdg_shell_available.unwrap_or(true)
        }
        #[cfg(not(test))]
        {
          true
        }
      }
    };
    if !self.prepare_open_setup(has_xdg_shell) {
      return;
    }

    if self.wayland.is_none() {
      return;
    }
    if self
      .wayland
      .as_ref()
      .is_some_and(|rt| rt.setup_window.is_some())
    {
      if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
      {
        setup.needs_redraw = true;
      }
      return;
    }

    self.refresh_installed_models();
    self.refresh_audio_sources_async();
    self.refresh_video_devices_async();
    if self.audio_capture.is_none()
      && let Err(err) = self.ensure_audio_capture()
    {
      tracing::warn!("PipeWire audio capture unavailable for Setup VU meter: {err}");
      if self.voice_status.is_none() {
        self.voice_status = Some(format!(
          "PipeWire audio unavailable ({err}). Manual WPM remains active."
        ));
      }
    }

    let created = {
      let Some(rt) = &mut self.wayland else {
        return;
      };
      let xdg_shell = rt.xdg_shell.as_ref().expect("xdg_shell checked present");

      rt.surface_serial = rt.surface_serial.wrapping_add(1);
      let scale_tag = rt.surface_serial;
      let surface = rt.compositor.create_surface(&rt.qh);

      let viewport = rt
        .viewporter
        .as_ref()
        .and_then(|vp| vp.get().ok())
        .map(|vp| OwnedViewport(vp.get_viewport(&surface, &rt.qh, ())));

      let fractional_scale = rt
        .fractional_scale_manager
        .as_ref()
        .and_then(|fsm| fsm.get().ok())
        .map(|fsm| {
          OwnedFractionalScale(fsm.get_fractional_scale(
            &surface,
            &rt.qh,
            SurfaceScaleTag(scale_tag),
          ))
        });

      let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &rt.qh);
      window.set_app_id(APP_ID);
      apply_toplevel_icon(rt, &window);
      window.set_title(SETUP_TITLE);
      window.set_min_size(Some((SETUP_MIN_WIDTH, SETUP_MIN_HEIGHT)));
      window.set_window_geometry(0, 0, SETUP_DEFAULT_WIDTH, SETUP_DEFAULT_HEIGHT);

      let scale = FractionalScale::default();
      let (phys_w, phys_h) = scale.logical_to_physical(SETUP_DEFAULT_WIDTH, SETUP_DEFAULT_HEIGHT);
      let raw_display = wayland_display_handle(&rt.conn);
      let raw_window = wayland_window_handle(window.wl_surface());
      let gpu_surface = match rt
        .wgpu
        .create_opaque_surface(raw_display, raw_window, phys_w, phys_h)
      {
        Ok(surface) => surface,
        Err(err) => {
          tracing::error!("failed to create wgpu surface for Setup window: {err}");
          self.setup_open = false;
          if self.playback.mode() == PlaybackMode::ManualWpm {
            self.stop_audio_capture();
          }
          return;
        }
      };

      let mut bridge = EguiSurfaceBridge::new(&rt.wgpu, gpu_surface.format());
      bridge.set_modifiers(rt.egui_modifiers);
      window.commit();

      let mut ui_state = SetupUiState::from_app(
        &self.config,
        self.raw_script_text.clone(),
        self.script_path.clone(),
      );
      ui_state.playback_mode = self.playback.mode();
      ui_state.audio_sources = self.audio_sources.clone();
      ui_state.vu_levels = self.vu_meter.load();
      ui_state.installed_models = self.installed_models.clone();
      ui_state.active_download = self.active_download.clone();
      ui_state.voice_status = self.voice_status.clone();
      ui_state.video_devices = self.video_devices.clone();
      ui_state.webcam_status = self.webcam_status.clone();
      ui_state.shortcuts_status = self.shortcuts_status.clone();
      ui_state.dbus_available = self.dbus_available;
      if self
        .status_message_expires_at
        .is_some_and(|deadline| Instant::now() >= deadline)
      {
        self.last_status_message = None;
        self.status_message_expires_at = None;
      }
      ui_state.status_message = self.last_status_message.clone();
      ui_state.status_message_expires_at = self.status_message_expires_at;

      rt.setup_window = Some(SetupWindow {
        gpu_surface: Some(gpu_surface),
        bridge,
        viewport,
        fractional_scale,
        window,
        scale,
        scale_tag,
        logical_size: (SETUP_DEFAULT_WIDTH, SETUP_DEFAULT_HEIGHT),
        configured: false,
        size_dirty: false,
        is_resizing: false,
        frame_pending: false,
        frame_callback_queued: false,
        needs_redraw: true,
        keyboard_focus: false,
        pointer_inside: false,
        last_render_at: Instant::now(),
        last_vu_tick: Instant::now(),
        render_retry_after: None,
        state: ui_state,
      });
      true
    };

    if created {
      self.ensure_playback_timer();
    }
  }

  fn close_setup_window(&mut self) {
    self.setup_open = false;
    self.needs_redraw = true;
    self.flush_speech_restart_if_pending();
    if self.playback.mode() == PlaybackMode::ManualWpm {
      self.stop_audio_capture();
    }
    if let Some(rt) = &mut self.wayland {
      // Setting `setup_window = None` drops `ConfiguredSurface` + `EguiSurfaceBridge` before `Window`.
      rt.setup_window = None;
    }
    self.flush_config_if_dirty();
    if !self.overlay_visible && !self.has_tray {
      self.exit = true;
    }
  }

  fn open_camera_window(&mut self) {
    let has_xdg_shell = self
      .wayland
      .as_ref()
      .is_some_and(|rt| rt.xdg_shell.is_some());
    if !has_xdg_shell {
      if self.wayland.is_some() {
        tracing::warn!("xdg-shell unavailable; cannot open detached Camera window");
      }
      return;
    }
    if self
      .wayland
      .as_ref()
      .is_some_and(|rt| rt.camera_window.is_some())
    {
      if let Some(rt) = &mut self.wayland
        && let Some(cam) = &mut rt.camera_window
      {
        cam.needs_redraw = true;
      }
      return;
    }

    let created = {
      let Some(rt) = &mut self.wayland else {
        return;
      };
      let xdg_shell = rt.xdg_shell.as_ref().expect("xdg_shell checked present");

      rt.surface_serial = rt.surface_serial.wrapping_add(1);
      let scale_tag = rt.surface_serial;
      let surface = rt.compositor.create_surface(&rt.qh);

      let viewport = rt
        .viewporter
        .as_ref()
        .and_then(|vp| vp.get().ok())
        .map(|vp| OwnedViewport(vp.get_viewport(&surface, &rt.qh, ())));

      let fractional_scale = rt
        .fractional_scale_manager
        .as_ref()
        .and_then(|fsm| fsm.get().ok())
        .map(|fsm| {
          OwnedFractionalScale(fsm.get_fractional_scale(
            &surface,
            &rt.qh,
            SurfaceScaleTag(scale_tag),
          ))
        });

      let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &rt.qh);
      window.set_app_id(APP_ID);
      apply_toplevel_icon(rt, &window);
      window.set_title(CAMERA_TITLE);
      window.set_min_size(Some((CAMERA_MIN_WIDTH, CAMERA_MIN_HEIGHT)));
      window.set_window_geometry(0, 0, CAMERA_DEFAULT_WIDTH, CAMERA_DEFAULT_HEIGHT);

      let scale = FractionalScale::default();
      let (phys_w, phys_h) = scale.logical_to_physical(CAMERA_DEFAULT_WIDTH, CAMERA_DEFAULT_HEIGHT);
      let raw_display = wayland_display_handle(&rt.conn);
      let raw_window = wayland_window_handle(window.wl_surface());
      let gpu_surface = match rt
        .wgpu
        .create_opaque_surface(raw_display, raw_window, phys_w, phys_h)
      {
        Ok(surface) => surface,
        Err(err) => {
          tracing::error!("failed to create wgpu surface for Camera window: {err}");
          return;
        }
      };

      let webcam_renderer = WebcamRenderer::new(&rt.wgpu, gpu_surface.format());
      window.commit();

      rt.camera_window = Some(CameraWindow {
        webcam_renderer: Some(webcam_renderer),
        gpu_surface: Some(gpu_surface),
        viewport,
        fractional_scale,
        window,
        scale,
        scale_tag,
        logical_size: (CAMERA_DEFAULT_WIDTH, CAMERA_DEFAULT_HEIGHT),
        configured: false,
        size_dirty: false,
        is_resizing: false,
        frame_pending: false,
        frame_callback_queued: false,
        needs_redraw: true,
        last_render_at: Instant::now(),
        render_retry_after: None,
      });
      true
    };

    if created {
      self.ensure_playback_timer();
    }
  }

  fn close_camera_window(&mut self) {
    if let Some(rt) = &mut self.wayland {
      // Setting `camera_window = None` drops `WebcamRenderer` + `ConfiguredSurface` before `Window`.
      rt.camera_window = None;
    }
  }

  fn maybe_rebind_pinned_output(&mut self) {
    let desired_idx = select_output(&self.outputs, self.config.pinned_output.as_deref());
    let Some(rt) = &self.wayland else {
      return;
    };
    let desired_name = desired_idx.map(|i| self.outputs[i].name.clone());
    let is_layer = matches!(&rt.shell, Some(OverlayShell::Layer(_)));
    let should_rebind = self.overlay_visible
      && ((is_layer && rt.active_output_name != desired_name)
        || (rt.shell.is_none() && desired_idx.is_some()));

    if should_rebind {
      self.destroy_overlay_surface();
      if desired_idx.is_some()
        && let Err(err) = self.create_overlay_surface()
      {
        tracing::error!("failed to bind overlay to output: {err}");
      }
    }
  }

  fn sync_layer_interactivity(&mut self) {
    let target = desired_layer_interactivity(&self.input_region);
    let Some(rt) = &mut self.wayland else {
      return;
    };
    if let Some(OverlayShell::Layer(layer)) = &rt.shell
      && rt.current_interactivity != Some(target)
    {
      layer.set_keyboard_interactivity(target);
      rt.current_interactivity = Some(target);
      layer.wl_surface().commit();
    }
  }

  fn sync_overlay_blur(&mut self) {
    let enabled = should_enable_kwin_blur(
      self.config.frosted_blur,
      self.config.theme,
      self.config.background_opacity,
      self.config.webcam.mode,
    );
    let logical_size = self.logical_size;
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let Some(shell) = &rt.shell else {
      return;
    };
    let manager = rt.blur_manager.as_ref().and_then(|m| m.get().ok());
    rt.blur_state.sync(
      manager,
      &rt.compositor,
      shell.wl_surface(),
      &rt.qh,
      enabled,
      logical_size,
    );
  }

  fn apply_surface_scale_and_size(&mut self, logical_w: u32, logical_h: u32) {
    self.logical_size = (logical_w.max(1), logical_h.max(1));
    let (phys_w, phys_h) = self
      .scale
      .logical_to_physical(self.logical_size.0, self.logical_size.1);

    let Some(rt) = &mut self.wayland else {
      return;
    };
    if let Some(surface) = &mut rt.overlay_gpu {
      surface.resize(&rt.wgpu, phys_w, phys_h);
    }
    if let Some(viewport) = &rt.viewport {
      viewport
        .0
        .set_destination(self.logical_size.0 as i32, self.logical_size.1 as i32);
    } else if let Some(shell) = &rt.shell {
      let int_scale = self.scale.scale_factor().round().max(1.0) as u32;
      let _ = match shell {
        OverlayShell::Layer(l) => l.set_buffer_scale(int_scale),
        OverlayShell::Xdg(w) => w.set_buffer_scale(int_scale),
      };
    }
  }

  fn start_script_watcher(&mut self, path: PathBuf) {
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let tx = rt.reload_tx.clone();
    match ScriptWatcher::start(path.clone(), move |changed| {
      let _ = tx.send(changed);
    }) {
      Ok(watcher) => {
        rt.script_watcher = Some(watcher);
      }
      Err(err) => {
        tracing::warn!(
          "failed to watch script {} for live reload: {err}",
          path.display()
        );
        rt.script_watcher = None;
      }
    }
  }

  fn handle_script_file_changed(&mut self, path: PathBuf) {
    if self.script_path.as_ref() != Some(&path) {
      return;
    }
    let text = match std::fs::read_to_string(&path) {
      Ok(contents) => contents,
      Err(err) => {
        tracing::warn!("failed to reload modified script {}: {err}", path.display());
        return;
      }
    };
    if text == self.raw_script_text {
      return;
    }

    self.replace_script_preserving_anchor(text.clone());

    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.state.script_text = text;
      setup.state.script_dirty = false;
      setup.needs_redraw = true;
    }
  }

  fn handle_dnd_drop_bytes(&mut self, raw: &[u8]) {
    let Ok(uri_list) = std::str::from_utf8(raw) else {
      tracing::warn!("ignoring dropped URI list with invalid UTF-8");
      return;
    };
    let Some(path) = parse_dnd_uri_list(uri_list) else {
      tracing::info!("ignored drag-and-drop payload without a Markdown (.md) file URI");
      return;
    };
    match std::fs::read_to_string(&path) {
      Ok(text) => {
        tracing::info!("loaded dropped script {}", path.display());
        self.load_script_text(text, Some(path));
      }
      Err(err) => {
        tracing::warn!("failed to read dropped script {}: {err}", path.display());
      }
    }
  }

  fn setup_vu_meter_visible(&self) -> bool {
    self.setup_open
      && self.audio_capture.is_some()
      && self.wayland.as_ref().is_some_and(|rt| {
        rt.setup_window
          .as_ref()
          .is_some_and(|s| s.state.active_section == SettingsSection::Microphone)
      })
  }

  fn needs_event_timer(&self) -> bool {
    self.is_animating()
      || self.setup_vu_meter_visible()
      || self.status_message_expires_at.is_some()
      || (((self.overlay_visible
        && matches!(
          self.config.webcam.mode,
          WebcamMode::Underlay | WebcamMode::Pip
        ))
        || self.config.webcam.mode == WebcamMode::Detached)
        && (self.video_capture.is_some() || self.webcam_start_in_flight))
      || self.wayland.as_ref().is_some_and(|rt| {
        rt.render_retry_after.is_some()
          || rt.resize_awaiting_configure
          || rt.setup_window.as_ref().is_some_and(|s| {
            s.render_retry_after.is_some() || s.state.status_message_expires_at.is_some()
          })
          || rt
            .camera_window
            .as_ref()
            .is_some_and(|c| c.render_retry_after.is_some())
      })
  }

  fn ensure_playback_timer(&mut self) {
    if !self.needs_event_timer() {
      return;
    }
    let Some(rt) = &mut self.wayland else {
      return;
    };
    if rt.playback_timer_armed {
      return;
    }
    let timer = Timer::from_duration(TIMER_INTERVAL);
    if rt
      .loop_handle
      .insert_source(timer, |_, _, app| app.on_playback_timer())
      .is_ok()
    {
      rt.playback_timer_armed = true;
    }
  }

  fn arm_layer_closed_timer(&mut self) {
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let timer = Timer::from_duration(LAYER_CLOSED_GRACE_PERIOD + Duration::from_millis(10));
    let _ = rt.loop_handle.insert_source(timer, |_, _, app| {
      app.post_dispatch();
      TimeoutAction::Drop
    });
  }

  fn poll_and_tick_playback(&mut self, dt: f32) -> f32 {
    if self.playback.mode() == PlaybackMode::VoiceSync
      && self.playback.state() == PlaybackState::Playing
    {
      let (cursor, seq, epoch, is_command_ack) = self.shared_cursor.load_snapshot();
      if seq != self.last_cursor_seq {
        self.last_cursor_seq = seq;
        if epoch >= self.speech_epoch && !is_command_ack && !self.config.audio.muted {
          let reading_line_y = self.reading_line_y();
          self.playback.apply_voice_cursor(
            cursor,
            &self.script_doc.tokens,
            reading_line_y,
            self.content_height,
          );
          self.mark_spring_settling();
        }
      }
    }
    let was_countdown = matches!(self.playback.state(), PlaybackState::Countdown { .. });
    let reading_line_y = self.reading_line_y();
    let scroll_y = self.playback.tick(
      dt,
      &self.script_doc.tokens,
      reading_line_y,
      self.content_height,
    );
    if was_countdown && self.playback.state() == PlaybackState::Playing {
      if self.config.playback.countdown_flash {
        self.countdown_flash_until = Some(Instant::now() + Duration::from_millis(450));
      }
      self.sync_speech_worker_paused();
      self.notify_speech_manual_jump(self.playback.current_token_idx());
    }
    scroll_y
  }

  fn on_playback_timer(&mut self) -> TimeoutAction {
    let now = Instant::now();
    let status_cleared = self.poll_status_message_expiry(now);
    if !status_cleared && !self.needs_event_timer() {
      if let Some(rt) = &mut self.wayland {
        rt.playback_timer_armed = false;
      }
      return TimeoutAction::Drop;
    }

    if self.setup_vu_meter_visible()
      && let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      let dt = now
        .saturating_duration_since(setup.last_vu_tick)
        .as_secs_f32()
        .clamp(0.001, 0.25);
      setup.last_vu_tick = now;
      let levels = self.vu_meter.load();
      let prev_display = setup.state.vu_ballistics.display_levels();
      let next_display = setup
        .state
        .vu_ballistics
        .step(levels, self.config.audio.muted, dt);
      setup.state.vu_levels = levels;
      let changed = (next_display.0 - prev_display.0).abs() > 5e-4
        || (next_display.1 - prev_display.1).abs() > 5e-4
        || setup.state.vu_ballistics.is_active();
      if changed {
        setup.needs_redraw = true;
      }
    }

    let (configured, visible, frame_pending, frame_stale, retry_ready) = match &self.wayland {
      Some(rt) => (
        rt.configured,
        self.overlay_visible,
        rt.frame_pending,
        now.saturating_duration_since(rt.last_render_at) >= OCCLUDED_FRAME_TIMEOUT,
        rt.render_retry_after.is_none_or(|t| now >= t),
      ),
      None => (false, false, false, false, false),
    };

    if frame_stale && let Some(rt) = &mut self.wayland {
      rt.resize_awaiting_configure = false;
    }

    if configured
      && visible
      && retry_ready
      && (!frame_pending || frame_stale)
      && (self.needs_redraw || self.is_animating())
    {
      self.needs_redraw = true;
      self.render_and_schedule(true);
    } else if matches!(
      self.playback.state(),
      PlaybackState::Playing | PlaybackState::Countdown { .. }
    ) {
      // Keep advancing WPM / countdown / voice-sync progression cleanly even while occluded.
      let dt = now.saturating_duration_since(self.last_tick).as_secs_f32();
      self.last_tick = now;
      self.poll_and_tick_playback(dt);
    }

    let setup_should_draw = self.wayland.as_ref().is_some_and(|rt| {
      rt.setup_window.as_ref().is_some_and(|s| {
        let retry_due = s.render_retry_after.is_some_and(|t| now >= t);
        let ready = s.render_retry_after.is_none_or(|t| now >= t);
        let not_blocked = !s.frame_pending
          || now.saturating_duration_since(s.last_render_at)
            >= if s.is_resizing {
              Duration::from_millis(100)
            } else {
              OCCLUDED_FRAME_TIMEOUT
            };
        s.configured && not_blocked && (retry_due || (s.needs_redraw && ready))
      })
    });
    if setup_should_draw {
      self.render_setup_window();
    }

    let has_new_camera_frame = self.has_new_camera_window_frame();
    let camera_should_draw = self.wayland.as_ref().is_some_and(|rt| {
      rt.camera_window.as_ref().is_some_and(|c| {
        let retry_due = c.render_retry_after.is_some_and(|t| now >= t);
        let ready = c.render_retry_after.is_none_or(|t| now >= t);
        let not_blocked = !c.frame_pending
          || (!c.is_resizing
            && now.saturating_duration_since(c.last_render_at) >= OCCLUDED_FRAME_TIMEOUT);
        c.configured
          && not_blocked
          && (retry_due || ((c.needs_redraw || has_new_camera_frame) && ready))
      })
    });
    if camera_should_draw {
      self.render_camera_window();
    }

    TimeoutAction::ToDuration(TIMER_INTERVAL)
  }

  fn post_dispatch(&mut self) {
    let now = Instant::now();
    self.poll_status_message_expiry(now);
    let closed_resolution = {
      #[cfg(test)]
      {
        self.test_closed_resolution.take().unwrap_or_else(|| {
          self.wayland.as_mut().map_or(ClosedResolution::Idle, |rt| {
            rt.layer_lifecycle.poll_closed_timeout(now)
          })
        })
      }
      #[cfg(not(test))]
      {
        self.wayland.as_mut().map_or(ClosedResolution::Idle, |rt| {
          rt.layer_lifecycle.poll_closed_timeout(now)
        })
      }
    };

    if closed_resolution == ClosedResolution::Expired {
      self.stop_webcam_pipeline();
      if self.has_tray || self.setup_open {
        self.overlay_visible = false;
        self.sync_setup_voice_state();
      } else {
        self.overlay_visible = false;
        self.exit = true;
        self.sync_shared_status();
        return;
      }
    }

    let can_draw_now = self.wayland.as_ref().is_some_and(|rt| {
      rt.configured
        && !rt.frame_pending
        && !rt.resize_awaiting_configure
        && rt.render_retry_after.is_none_or(|t| now >= t)
        && self.overlay_visible
    });

    if can_draw_now && (self.needs_redraw || self.is_animating()) {
      self.render_and_schedule(true);
    }

    let can_draw_setup = self.wayland.as_ref().is_some_and(|rt| {
      rt.setup_window.as_ref().is_some_and(|s| {
        s.configured
          && !s.frame_pending
          && s.needs_redraw
          && s.render_retry_after.is_none_or(|t| now >= t)
      })
    });
    if can_draw_setup {
      self.render_setup_window();
    }

    let has_new_camera_frame = self.has_new_camera_window_frame();
    let can_draw_camera = self.wayland.as_ref().is_some_and(|rt| {
      rt.camera_window.as_ref().is_some_and(|c| {
        c.configured
          && !c.frame_pending
          && (c.needs_redraw || has_new_camera_frame)
          && c.render_retry_after.is_none_or(|t| now >= t)
      })
    });
    if can_draw_camera {
      self.render_camera_window();
    }

    self.poll_debounced_speech_restart(now);
    self.ensure_speech_restart_timer();
    self.poll_debounced_config_save(now);
    self.ensure_config_save_timer();
    self.ensure_playback_timer();
    self.sync_shared_status();
    self.sync_tray();
  }

  fn flush_drag_step(&mut self, allow_resize_defer: bool) -> bool {
    if !self.drag.is_active() {
      return false;
    }
    let output_size = self.active_output_logical_size();
    let Some(next_geom) = self.drag.flush_on_frame(output_size) else {
      return false;
    };
    let size_changed = next_geom.width != self.config.geometry.width
      || next_geom.height != self.config.geometry.height;
    self.config.geometry = next_geom;
    self.config_dirty = true;
    self.needs_redraw = true;

    let Some(rt) = &mut self.wayland else {
      return false;
    };
    if let Some(OverlayShell::Layer(layer)) = &rt.shell {
      if size_changed {
        layer.set_size(next_geom.width, next_geom.height);
      }
      apply_layer_anchor_and_margin(layer, next_geom, output_size.0);
      if size_changed && allow_resize_defer {
        rt.resize_awaiting_configure = true;
        rt.last_render_at = Instant::now();
        layer.wl_surface().commit();
        return true;
      }
    }
    false
  }

  fn effective_voice_speaking(&self) -> bool {
    self.playback.mode() == PlaybackMode::VoiceSync
      && !self.config.audio.muted
      && self.playback.state() == PlaybackState::Playing
      && self.playback.is_voice_speaking()
  }

  fn build_overlay_frame_params(&self, scroll_y: f32) -> OverlayFrameParams {
    let progress = self
      .playback
      .progress(&self.script_doc.tokens, self.content_height);
    let corner_pill =
      InputRegionState::corner_pill_rect(self.logical_size.0 as i32, self.logical_size.1 as i32);
    let voice_active = self.playback.mode() == PlaybackMode::VoiceSync;
    let voice_speaking = self.effective_voice_speaking();
    let flash = self
      .countdown_flash_until
      .map(|until| {
        let rem = until
          .saturating_duration_since(Instant::now())
          .as_secs_f32();
        (rem / 0.45).clamp(0.0, 1.0)
      })
      .unwrap_or(0.0);
    OverlayFrameParams::from_config(
      &self.config,
      self.scale.scale_factor(),
      scroll_y,
      self.playback.state(),
      progress,
      !self.script_doc.blocks.is_empty(),
      self.input_region.is_click_through(),
      corner_pill,
    )
    .with_voice_status(voice_active, voice_speaking, self.config.audio.muted)
    .with_countdown_flash(flash)
  }

  fn build_hud_snapshot(&self) -> HudSnapshot {
    let voice_active = self.playback.mode() == PlaybackMode::VoiceSync;
    let voice_speaking = self.effective_voice_speaking();
    let wpm_display = if voice_active {
      self.playback.effective_wpm().round().clamp(40.0, 320.0) as u16
    } else {
      self.playback.manual_wpm()
    };
    HudSnapshot {
      is_playing: self.playback.state() == PlaybackState::Playing,
      is_countdown: matches!(self.playback.state(), PlaybackState::Countdown { .. }),
      wpm: wpm_display,
      click_through: self.input_region.is_click_through(),
      setup_open: self.setup_open,
      theme: self.config.theme,
      playback_mode: self.playback.mode(),
      mic_muted: self.config.audio.muted,
      voice_speaking,
      voice_locked: self.playback.voice_confidence() >= 0.45,
      voice_ready: self.voice_ready(),
      webcam_mode: self.config.webcam.mode,
    }
  }

  fn render_and_schedule(&mut self, allow_drag_flush: bool) {
    if !self.overlay_visible {
      return;
    }
    let configured = self.wayland.as_ref().is_some_and(|rt| rt.configured);
    if !configured {
      return;
    }

    let awaiting_configure = self
      .wayland
      .as_ref()
      .is_some_and(|rt| rt.resize_awaiting_configure);
    if should_flush_drag_now(allow_drag_flush, awaiting_configure) && self.flush_drag_step(true) {
      return;
    }

    let now = Instant::now();
    let dt = now.saturating_duration_since(self.last_tick).as_secs_f32();
    self.last_tick = now;

    self.relayout_if_needed();

    let scroll_y = self.poll_and_tick_playback(dt);
    if !self.playback.is_settling()
      && !matches!(
        self.playback.state(),
        PlaybackState::Playing | PlaybackState::Countdown { .. }
      )
    {
      self.spring_settling_until = None;
    }

    let params = self.build_overlay_frame_params(scroll_y);
    let show_hud = self.input_region.hud_visible();
    let hud_snapshot = self.build_hud_snapshot();
    let scale = self.scale.scale_factor();

    let Some(rt) = &mut self.wayland else {
      return;
    };
    let Some(surface_format) = rt.overlay_gpu.as_ref().map(ConfiguredSurface::format) else {
      return;
    };
    if show_hud {
      let hud_needs_init =
        rt.overlay_hud.is_none() || rt.overlay_hud_format != Some(surface_format);
      if hud_needs_init {
        let mut bridge = EguiSurfaceBridge::new(&rt.wgpu, surface_format);
        bridge.set_modifiers(rt.egui_modifiers);
        rt.overlay_hud = Some(RefCell::new(bridge));
        rt.overlay_hud_format = Some(surface_format);
      }
    }

    if matches!(
      self.config.webcam.mode,
      WebcamMode::Underlay | WebcamMode::Pip
    ) {
      if rt.webcam_renderer.is_none() || rt.webcam_renderer_format != Some(surface_format) {
        rt.webcam_renderer = Some(WebcamRenderer::new(&rt.wgpu, surface_format));
        rt.webcam_renderer_format = Some(surface_format);
      }
      if let Some(webcam_renderer) = rt.webcam_renderer.as_mut() {
        webcam_renderer.upload_if_changed(&rt.wgpu, &self.video_frame_slot);
        self.last_video_seq = webcam_renderer.last_uploaded_seq();
      }
    } else {
      rt.webcam_renderer = None;
      rt.webcam_renderer_format = None;
    }

    let (Some(shell), Some(gpu_surface), Some(renderer)) = (
      rt.shell.as_ref(),
      rt.overlay_gpu.as_ref(),
      rt.overlay_renderer.as_mut(),
    ) else {
      return;
    };

    if let Some(viewport) = &rt.viewport {
      viewport
        .0
        .set_destination(self.logical_size.0 as i32, self.logical_size.1 as i32);
    }

    if !rt.frame_callback_queued {
      let surface = shell.wl_surface();
      surface.frame(&rt.qh, FrameCallbackData(surface.clone()));
      rt.frame_callback_queued = true;
    }

    let hud_opt = if show_hud {
      rt.overlay_hud.as_ref()
    } else {
      None
    };
    let prepared_hud: RefCell<Option<PreparedEguiFrame>> = RefCell::new(None);
    let hud_actions: RefCell<Vec<UiAction>> = RefCell::new(Vec::new());
    let (phys_w, phys_h) = gpu_surface.size();
    let webcam_arg = rt
      .webcam_renderer
      .as_ref()
      .map(|wr| (wr, &self.config.webcam));

    let render_res = renderer.render_frame_with_webcam(
      &rt.wgpu,
      gpu_surface,
      params,
      webcam_arg,
      |encoder| {
        let Some(hud_cell) = hud_opt else {
          return Vec::new();
        };
        let mut hud = hud_cell.borrow_mut();
        let mut prepared =
          hud.prepare_frame(&rt.wgpu, encoder, (phys_w, phys_h), scale, |egui_ctx| {
            let emitted = draw_overlay_hud(egui_ctx, &hud_snapshot);
            hud_actions.borrow_mut().extend(emitted);
          });
        let extra = prepared.take_extra_cmds();
        *prepared_hud.borrow_mut() = Some(prepared);
        extra
      },
      |rpass| {
        if let (Some(hud_cell), Some(prepared)) = (hud_opt, prepared_hud.borrow().as_ref()) {
          hud_cell.borrow().render_prepared(rpass, prepared);
        }
      },
    );

    let mut hud_wants_repaint = false;
    if let (Some(hud_cell), Some(prepared)) = (hud_opt, prepared_hud.into_inner()) {
      let mut hud = hud_cell.borrow_mut();
      hud.finish_prepared(prepared);
      let platform_out = hud.take_platform_output();
      rt.hud_cursor = platform_out.cursor_icon;
      hud_wants_repaint = hud.needs_immediate_repaint();
    } else if !show_hud {
      rt.hud_cursor = egui::CursorIcon::Default;
    }

    match render_res {
      Ok(true) => {
        rt.frame_pending = true;
        rt.last_render_at = now;
        rt.render_retry_after = None;
        self.needs_redraw = hud_wants_repaint;
      }
      Ok(false) => {
        // Swapchain skipped present (zero-size, Timeout, Occluded, or Outdated): do not wait on an
        // uncommitted frame callback and keep `needs_redraw = true` for timer/next configure retry.
        rt.frame_pending = false;
        rt.render_retry_after = Some(now + TIMER_INTERVAL);
        self.needs_redraw = true;
      }
      Err(RenderError::SurfaceLost) => {
        tracing::warn!("wgpu overlay surface lost; recreating");
        let (phys_w, phys_h) = self
          .scale
          .logical_to_physical(self.logical_size.0, self.logical_size.1);
        let raw_display = wayland_display_handle(&rt.conn);
        let raw_window = wayland_window_handle(shell.wl_surface());
        rt.overlay_gpu = None;
        if let Ok(recreated) = rt
          .wgpu
          .create_surface(raw_display, raw_window, phys_w, phys_h)
        {
          rt.overlay_gpu = Some(recreated);
        }
        rt.frame_pending = false;
        rt.render_retry_after = Some(now + TIMER_INTERVAL);
        self.needs_redraw = true;
      }
      Err(err) => {
        tracing::warn!("overlay render_frame failed: {err}");
        rt.frame_pending = false;
        rt.render_retry_after = Some(now + TIMER_INTERVAL);
        self.needs_redraw = true;
      }
    }

    for action in hud_actions.into_inner() {
      self.handle_ui_action(action);
    }
  }

  fn render_setup_window(&mut self) {
    let now = Instant::now();
    let outputs_snapshot = self.outputs.clone();
    let mut actions = Vec::new();
    let mut desired_cursor: Option<CursorIcon> = None;

    {
      let Some(rt) = &mut self.wayland else {
        return;
      };
      let Some(setup) = &mut rt.setup_window else {
        return;
      };
      if !setup.configured {
        return;
      }
      if setup.gpu_surface.is_none() {
        let (phys_w, phys_h) = setup
          .scale
          .logical_to_physical(setup.logical_size.0, setup.logical_size.1);
        let raw_display = wayland_display_handle(&rt.conn);
        let raw_window = wayland_window_handle(setup.window.wl_surface());
        match rt
          .wgpu
          .create_opaque_surface(raw_display, raw_window, phys_w, phys_h)
        {
          Ok(recreated) => {
            setup.gpu_surface = Some(recreated);
            setup.size_dirty = true;
          }
          Err(err) => {
            tracing::warn!("failed to recreate wgpu Setup window surface: {err}");
            setup.frame_pending = false;
            setup.render_retry_after = Some(now + TIMER_INTERVAL);
            setup.needs_redraw = true;
            return;
          }
        }
      }

      let mut resized_this_frame = false;
      let mut resize_ms = 0.0_f64;
      if setup.size_dirty {
        let t_resize = Instant::now();
        let (target_w, target_h) = setup
          .scale
          .logical_to_physical(setup.logical_size.0, setup.logical_size.1);
        if let Some(surface) = &mut setup.gpu_surface {
          surface.resize(&rt.wgpu, target_w, target_h);
        }
        setup
          .window
          .set_window_geometry(0, 0, setup.logical_size.0, setup.logical_size.1);
        if let Ok(region) = Region::new(&rt.compositor) {
          region.add(
            0,
            0,
            setup.logical_size.0 as i32,
            setup.logical_size.1 as i32,
          );
          setup
            .window
            .wl_surface()
            .set_opaque_region(Some(region.wl_region()));
        }
        if let Some(viewport) = &setup.viewport {
          viewport
            .0
            .set_destination(setup.logical_size.0 as i32, setup.logical_size.1 as i32);
        } else {
          let int_scale = setup.scale.scale_factor().round().max(1.0) as u32;
          let _ = setup.window.set_buffer_scale(int_scale);
        }
        setup.size_dirty = false;
        resized_this_frame = true;
        resize_ms = t_resize.elapsed().as_secs_f64() * 1000.0;
      }

      let (phys_w, phys_h) = setup
        .gpu_surface
        .as_ref()
        .expect("setup gpu_surface ensured present")
        .size();
      if phys_w == 0 || phys_h == 0 {
        return;
      }

      let t_acquire = Instant::now();
      let frame = {
        let mut acquired = None;
        for attempt in 0..2 {
          let gpu_surface = setup
            .gpu_surface
            .as_ref()
            .expect("setup gpu_surface ensured present");
          match gpu_surface.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
              acquired = Some(frame);
              break;
            }
            wgpu::CurrentSurfaceTexture::Outdated if attempt == 0 => {
              gpu_surface.reconfigure(&rt.wgpu);
              continue;
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Outdated => {
              setup.frame_pending = false;
              setup.render_retry_after = Some(now + TIMER_INTERVAL);
              setup.needs_redraw = true;
              return;
            }
            wgpu::CurrentSurfaceTexture::Lost => {
              tracing::warn!("wgpu Setup window surface lost; recreating");
              let raw_display = wayland_display_handle(&rt.conn);
              let raw_window = wayland_window_handle(setup.window.wl_surface());
              // Drop the old `ConfiguredSurface` before creating a replacement on the same `wl_surface`.
              setup.gpu_surface = None;
              if let Ok(recreated) =
                rt.wgpu
                  .create_opaque_surface(raw_display, raw_window, phys_w, phys_h)
              {
                setup.gpu_surface = Some(recreated);
                setup.size_dirty = true;
              }
              setup.frame_pending = false;
              setup.render_retry_after = Some(now + TIMER_INTERVAL);
              setup.needs_redraw = true;
              return;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
              tracing::warn!("wgpu Setup window validation error");
              setup.frame_pending = false;
              setup.render_retry_after = Some(now + TIMER_INTERVAL);
              setup.needs_redraw = true;
              return;
            }
          }
        }
        let Some(frame) = acquired else {
          return;
        };
        frame
      };
      let acquire_ms = t_acquire.elapsed().as_secs_f64() * 1000.0;

      if !setup.frame_callback_queued {
        let surface = setup.window.wl_surface();
        surface.frame(&rt.qh, FrameCallbackData(surface.clone()));
        setup.frame_callback_queued = true;
      }

      let view = frame
        .texture
        .create_view(&wgpu::TextureViewDescriptor::default());
      let mut encoder = rt
        .wgpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
          label: Some("kprompter_setup_frame_encoder"),
        });

      let t_egui = Instant::now();
      let ppp = setup.scale.scale_factor();
      let state = &mut setup.state;
      // Avoid running a second full layout pass per frame while actively dragging to resize.
      let settle_layout = resized_this_frame && !setup.is_resizing;
      setup.bridge.paint_with_clear(
        &rt.wgpu,
        &mut encoder,
        &view,
        (phys_w, phys_h),
        ppp,
        wgpu::Color {
          r: 0.137,
          g: 0.149,
          b: 0.161,
          a: 1.0,
        },
        settle_layout,
        |egui_ctx| {
          actions.extend(draw_setup_ui(egui_ctx, state, &outputs_snapshot));
        },
      );
      let egui_ms = t_egui.elapsed().as_secs_f64() * 1000.0;

      let t_present = Instant::now();
      rt.wgpu.queue.submit(std::iter::once(encoder.finish()));
      rt.wgpu.queue.present(frame);
      let submit_present_ms = t_present.elapsed().as_secs_f64() * 1000.0;
      setup.bridge.flush_freed_textures();

      if resized_this_frame {
        tracing::debug!(
          logical_w = setup.logical_size.0,
          logical_h = setup.logical_size.1,
          phys_w,
          phys_h,
          is_resizing = setup.is_resizing,
          resize_ms = format_args!("{resize_ms:.2}"),
          acquire_ms = format_args!("{acquire_ms:.2}"),
          egui_ms = format_args!("{egui_ms:.2}"),
          submit_present_ms = format_args!("{submit_present_ms:.2}"),
          "setup window resize frame"
        );
      }

      setup.frame_pending = true;
      setup.last_render_at = now;
      setup.render_retry_after = None;
      setup.needs_redraw = setup.bridge.needs_immediate_repaint();

      let platform_out = setup.bridge.take_platform_output();
      for cmd in platform_out.commands {
        if let egui::OutputCommand::CopyText(text) = cmd {
          std::thread::spawn(move || copy_clipboard_text(text));
        }
      }
      if setup.pointer_inside {
        desired_cursor = Some(egui_cursor_to_sctk(platform_out.cursor_icon));
      }
    }

    if let Some(icon) = desired_cursor {
      self.apply_cursor_to_seats(icon);
    }

    for action in actions {
      self.handle_ui_action(action);
    }
    self.ensure_playback_timer();
  }

  fn render_camera_window(&mut self) {
    let now = Instant::now();
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let Some(cam) = &mut rt.camera_window else {
      return;
    };
    if !cam.configured {
      return;
    }
    if cam.gpu_surface.is_none() {
      let (phys_w, phys_h) = cam
        .scale
        .logical_to_physical(cam.logical_size.0, cam.logical_size.1);
      let raw_display = wayland_display_handle(&rt.conn);
      let raw_window = wayland_window_handle(cam.window.wl_surface());
      match rt
        .wgpu
        .create_opaque_surface(raw_display, raw_window, phys_w, phys_h)
      {
        Ok(recreated) => {
          cam.webcam_renderer = Some(WebcamRenderer::new(&rt.wgpu, recreated.format()));
          cam.gpu_surface = Some(recreated);
          cam.size_dirty = true;
        }
        Err(err) => {
          tracing::warn!("failed to recreate wgpu Camera window surface: {err}");
          cam.frame_pending = false;
          cam.render_retry_after = Some(now + TIMER_INTERVAL);
          cam.needs_redraw = true;
          return;
        }
      }
    }

    if cam.size_dirty {
      let (target_w, target_h) = cam
        .scale
        .logical_to_physical(cam.logical_size.0, cam.logical_size.1);
      if let Some(surface) = &mut cam.gpu_surface {
        surface.resize(&rt.wgpu, target_w, target_h);
      }
      cam
        .window
        .set_window_geometry(0, 0, cam.logical_size.0, cam.logical_size.1);
      if let Some(viewport) = &cam.viewport {
        viewport
          .0
          .set_destination(cam.logical_size.0 as i32, cam.logical_size.1 as i32);
      } else {
        let int_scale = cam.scale.scale_factor().round().max(1.0) as u32;
        let _ = cam.window.set_buffer_scale(int_scale);
      }
      cam.size_dirty = false;
    }

    let (surface_format, phys_w, phys_h) = {
      let gpu_surface = cam
        .gpu_surface
        .as_ref()
        .expect("camera gpu_surface ensured present");
      let (w, h) = gpu_surface.size();
      (gpu_surface.format(), w, h)
    };
    if phys_w == 0 || phys_h == 0 {
      return;
    }

    if cam.webcam_renderer.is_none() {
      cam.webcam_renderer = Some(WebcamRenderer::new(&rt.wgpu, surface_format));
    }
    if let Some(webcam_renderer) = cam.webcam_renderer.as_mut() {
      webcam_renderer.upload_if_changed(&rt.wgpu, &self.video_frame_slot);
      self.last_video_seq = webcam_renderer.last_uploaded_seq();
      let draw_params = WebcamDrawParams::from_config(
        &self.config.webcam,
        (phys_w, phys_h),
        cam.scale.scale_factor(),
      );
      webcam_renderer.prepare_uniforms(&rt.wgpu, draw_params);
    }

    let frame = {
      let mut acquired = None;
      for attempt in 0..2 {
        let gpu_surface = cam
          .gpu_surface
          .as_ref()
          .expect("camera gpu_surface ensured present");
        match gpu_surface.surface.get_current_texture() {
          wgpu::CurrentSurfaceTexture::Success(frame)
          | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
            acquired = Some(frame);
            break;
          }
          wgpu::CurrentSurfaceTexture::Outdated if attempt == 0 => {
            gpu_surface.reconfigure(&rt.wgpu);
            continue;
          }
          wgpu::CurrentSurfaceTexture::Timeout
          | wgpu::CurrentSurfaceTexture::Occluded
          | wgpu::CurrentSurfaceTexture::Outdated => {
            cam.frame_pending = false;
            cam.render_retry_after = Some(now + TIMER_INTERVAL);
            cam.needs_redraw = true;
            return;
          }
          wgpu::CurrentSurfaceTexture::Lost => {
            tracing::warn!("wgpu Camera window surface lost; recreating");
            let raw_display = wayland_display_handle(&rt.conn);
            let raw_window = wayland_window_handle(cam.window.wl_surface());
            cam.webcam_renderer = None;
            cam.gpu_surface = None;
            if let Ok(recreated) =
              rt.wgpu
                .create_opaque_surface(raw_display, raw_window, phys_w, phys_h)
            {
              cam.webcam_renderer = Some(WebcamRenderer::new(&rt.wgpu, recreated.format()));
              cam.gpu_surface = Some(recreated);
              cam.size_dirty = true;
            }
            cam.frame_pending = false;
            cam.render_retry_after = Some(now + TIMER_INTERVAL);
            cam.needs_redraw = true;
            return;
          }
          wgpu::CurrentSurfaceTexture::Validation => {
            tracing::warn!("wgpu Camera window validation error");
            cam.frame_pending = false;
            cam.render_retry_after = Some(now + TIMER_INTERVAL);
            cam.needs_redraw = true;
            return;
          }
        }
      }
      let Some(frame) = acquired else {
        return;
      };
      frame
    };

    if !cam.frame_callback_queued {
      let surface = cam.window.wl_surface();
      surface.frame(&rt.qh, FrameCallbackData(surface.clone()));
      cam.frame_callback_queued = true;
    }

    let view = frame
      .texture
      .create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = rt
      .wgpu
      .device
      .create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("kprompter_camera_frame_encoder"),
      });

    {
      let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("kprompter_camera_render_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
          view: &view,
          depth_slice: None,
          resolve_target: None,
          ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(wgpu::Color {
              r: 0.071,
              g: 0.082,
              b: 0.094,
              a: 1.0,
            }),
            store: wgpu::StoreOp::Store,
          },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
      });
      if let Some(webcam_renderer) = &cam.webcam_renderer {
        webcam_renderer.render(&mut rpass);
      }
    }

    rt.wgpu.queue.submit(std::iter::once(encoder.finish()));
    rt.wgpu.queue.present(frame);

    cam.frame_pending = true;
    cam.last_render_at = now;
    cam.render_retry_after = None;
    cam.needs_redraw = false;
  }

  fn apply_cursor_to_seats(&mut self, icon: CursorIcon) {
    let Some(rt) = &mut self.wayland else {
      return;
    };
    if rt.current_cursor == Some(icon) {
      return;
    }
    rt.current_cursor = Some(icon);
    for seat_obj in &rt.seats {
      if let Some(PointerWrapper::Themed(themed)) = &seat_obj.pointer {
        let _ = themed.set_cursor(&rt.conn, icon);
      }
    }
  }

  fn is_pointer_in_hud(&self, x: f64, y: f64) -> bool {
    let (sw, sh) = (self.logical_size.0 as i32, self.logical_size.1 as i32);
    self.input_region.hud_visible() && InputRegionState::hud_strip_rect(sw, sh).contains(x, y)
  }

  fn apply_hud_region_transition(&mut self, prev_hud: bool, rects: Option<Vec<RectI32>>) {
    if let Some(rects) = rects {
      self.apply_input_region(&rects);
      self.sync_layer_interactivity();
      self.needs_redraw = true;
    } else if self.input_region.hud_visible() != prev_hud {
      self.needs_redraw = true;
    }
  }

  fn update_hud_hover_on_motion(&mut self, x: f64, y: f64) {
    if self.hud_pointer_captured {
      return;
    }
    let (sw, sh) = (self.logical_size.0 as i32, self.logical_size.1 as i32);
    let prev_hud = self.input_region.hud_visible();
    let rects = self.input_region.on_pointer_motion(x, y, sw, sh);
    self.apply_hud_region_transition(prev_hud, rects);
  }

  fn release_hud_pointer_capture(&mut self, x: f64, y: f64) {
    if !self.hud_pointer_captured {
      return;
    }
    self.hud_pointer_captured = false;
    self.update_hud_hover_on_motion(x, y);
    if !self.input_region.hud_visible()
      && let Some(rt) = &self.wayland
      && let Some(hud) = &rt.overlay_hud
    {
      hud.borrow_mut().push_pointer_gone();
    }
  }

  fn update_pointer_cursor(&mut self, pointer: &wl_pointer::WlPointer, pos: (f64, f64)) {
    let in_hud = self.is_pointer_in_hud(pos.0, pos.1);

    let icon = if self.drag.is_active() {
      CursorIcon::Grabbing
    } else if in_hud {
      self
        .wayland
        .as_ref()
        .map_or(CursorIcon::Default, |rt| egui_cursor_to_sctk(rt.hud_cursor))
    } else if self.input_region.is_click_through() {
      CursorIcon::Default
    } else {
      match self.drag.hit_test_edge(pos.0, pos.1, self.config.geometry) {
        DragMode::ResizeLeft => CursorIcon::WResize,
        DragMode::ResizeRight => CursorIcon::EResize,
        DragMode::ResizeBottom => CursorIcon::SResize,
        DragMode::ResizeBottomLeft => CursorIcon::SwResize,
        DragMode::ResizeBottomRight => CursorIcon::SeResize,
        DragMode::Move | DragMode::None => CursorIcon::Default,
      }
    };

    let Some(rt) = &mut self.wayland else {
      return;
    };
    if rt.current_cursor == Some(icon) {
      return;
    }
    rt.current_cursor = Some(icon);
    if let Some(seat_obj) = rt.seats.iter().find(|s| {
      s.pointer
        .as_ref()
        .is_some_and(|p| p.wl_pointer() == pointer)
    }) && let Some(PointerWrapper::Themed(themed)) = &seat_obj.pointer
    {
      let _ = themed.set_cursor(&rt.conn, icon);
    }
  }

  fn ensure_overlay_hud_ready(&mut self) {
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let Some(format) = rt.overlay_gpu.as_ref().map(ConfiguredSurface::format) else {
      return;
    };
    if rt.overlay_hud.is_none() || rt.overlay_hud_format != Some(format) {
      let mut bridge = EguiSurfaceBridge::new(&rt.wgpu, format);
      bridge.set_modifiers(rt.egui_modifiers);
      rt.overlay_hud = Some(RefCell::new(bridge));
      rt.overlay_hud_format = Some(format);
    }
  }

  fn handle_setup_pointer_event(&mut self, event: &PointerEvent) {
    let pos = (event.position.0 as f32, event.position.1 as f32);
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let Some(setup) = &mut rt.setup_window else {
      return;
    };

    match event.kind {
      PointerEventKind::Enter { .. } => {
        rt.current_cursor = None;
        setup.pointer_inside = true;
        setup.bridge.push_pointer_motion(pos);
        setup.needs_redraw = true;
      }
      PointerEventKind::Leave { .. } => {
        rt.current_cursor = None;
        setup.pointer_inside = false;
        setup.bridge.push_pointer_gone();
        setup.needs_redraw = true;
      }
      PointerEventKind::Motion { .. } => {
        setup.bridge.push_pointer_motion(pos);
        setup.needs_redraw = true;
      }
      PointerEventKind::Press { button, .. } => {
        if let Some(btn) = sctk_button_to_egui(button) {
          setup.bridge.push_pointer_button(pos, btn, true);
          setup.needs_redraw = true;
        }
      }
      PointerEventKind::Release { button, .. } => {
        if let Some(btn) = sctk_button_to_egui(button) {
          setup.bridge.push_pointer_button(pos, btn, false);
          setup.needs_redraw = true;
        }
      }
      PointerEventKind::Axis {
        horizontal,
        vertical,
        ..
      } => {
        if let Some((delta, unit)) = sctk_scroll_to_egui(&horizontal, &vertical) {
          setup.bridge.push_scroll(delta, unit);
          setup.needs_redraw = true;
        }
      }
    }
  }

  fn handle_overlay_pointer_event(
    &mut self,
    pointer: &wl_pointer::WlPointer,
    event: &PointerEvent,
  ) {
    let (sw, sh) = (self.logical_size.0 as i32, self.logical_size.1 as i32);
    let pos = (event.position.0 as f32, event.position.1 as f32);

    match event.kind {
      PointerEventKind::Enter { .. } => {
        let prev_hud = self.input_region.hud_visible();
        let rects = self
          .input_region
          .on_pointer_enter(event.position.0, event.position.1, sw, sh);
        self.apply_hud_region_transition(prev_hud, rects);
        if self.input_region.hud_visible() {
          self.ensure_overlay_hud_ready();
          if let Some(rt) = &self.wayland
            && let Some(hud) = &rt.overlay_hud
          {
            hud.borrow_mut().push_pointer_motion(pos);
          }
          self.needs_redraw = true;
        }
        if let Some(rt) = &mut self.wayland {
          rt.current_cursor = None;
        }
        self.update_pointer_cursor(pointer, event.position);
      }
      PointerEventKind::Leave { .. } => {
        let prev_hud = self.input_region.hud_visible();
        let rects = self.input_region.on_pointer_leave(sw, sh);
        self.apply_hud_region_transition(prev_hud, rects);
        if let Some(rt) = &mut self.wayland {
          rt.current_cursor = None;
          if let Some(hud) = &rt.overlay_hud {
            hud.borrow_mut().push_pointer_gone();
          }
        }
        self.hud_pointer_captured = false;
      }
      PointerEventKind::Motion { .. } => {
        if self.drag.is_active() {
          let out_w = self.active_output_logical_size().0;
          let shift = drag_surface_origin_delta(self.drag_start_geom, self.config.geometry, out_w);
          self
            .drag
            .on_motion((event.position.0 + shift.0, event.position.1 + shift.1));
          self.needs_redraw = true;
        } else {
          self.update_hud_hover_on_motion(event.position.0, event.position.1);
          if self.input_region.hud_visible() {
            self.ensure_overlay_hud_ready();
            if let Some(rt) = &self.wayland
              && let Some(hud) = &rt.overlay_hud
            {
              hud.borrow_mut().push_pointer_motion(pos);
            }
            self.needs_redraw = true;
          }
          self.update_pointer_cursor(pointer, event.position);
        }
      }
      PointerEventKind::Press { button, serial, .. } => {
        if self.is_pointer_in_hud(event.position.0, event.position.1) {
          if let Some(btn) = sctk_button_to_egui(button) {
            self.ensure_overlay_hud_ready();
            if let Some(rt) = &self.wayland
              && let Some(hud) = &rt.overlay_hud
            {
              hud.borrow_mut().push_pointer_button(pos, btn, true);
            }
            if button == BTN_LEFT {
              self.hud_pointer_captured = true;
            }
            self.needs_redraw = true;
          }
          return;
        }

        if button == BTN_LEFT && !self.input_region.is_click_through() {
          let mode =
            self
              .drag
              .hit_test_edge(event.position.0, event.position.1, self.config.geometry);
          let is_layer = self
            .wayland
            .as_ref()
            .and_then(|rt| rt.shell.as_ref())
            .is_some_and(|s| matches!(s, OverlayShell::Layer(_)));
          if is_layer {
            if mode != DragMode::None {
              self.drag.begin(mode, event.position, self.config.geometry);
              self.drag_start_geom = self.config.geometry;
              self.update_pointer_cursor(pointer, event.position);
              self.ensure_playback_timer();
            }
          } else if let Some(rt) = &self.wayland
            && let Some(OverlayShell::Xdg(window)) = &rt.shell
            && let Some(seat_obj) = rt.seats.iter().find(|s| {
              s.pointer
                .as_ref()
                .is_some_and(|p| p.wl_pointer() == pointer)
            })
          {
            if mode == DragMode::Move {
              window.move_(&seat_obj.seat, serial);
            } else if let Some(edge) = resize_edge_for_drag_mode(mode) {
              window.resize(&seat_obj.seat, serial, edge);
            }
          }
        }
      }
      PointerEventKind::Release { button, .. } => {
        if button == BTN_LEFT && self.drag.is_active() {
          self.flush_drag_step(true);
          self.drag.end();
          self.update_pointer_cursor(pointer, event.position);
          if self.config_dirty {
            self.flush_config_if_dirty();
          }
          return;
        }

        if (self.hud_pointer_captured || self.input_region.hud_visible())
          && let Some(btn) = sctk_button_to_egui(button)
        {
          if let Some(rt) = &self.wayland
            && let Some(hud) = &rt.overlay_hud
          {
            hud.borrow_mut().push_pointer_button(pos, btn, false);
          }
          self.needs_redraw = true;
        }
        if button == BTN_LEFT {
          self.release_hud_pointer_capture(event.position.0, event.position.1);
          self.update_pointer_cursor(pointer, event.position);
        }
      }
      PointerEventKind::Axis { vertical, .. } => {
        let dy_px = if vertical.absolute.abs() > f64::EPSILON {
          vertical.absolute as f32
        } else if vertical.value120 != 0 {
          (vertical.value120 as f32 / 120.0) * SCROLL_NOTCH_PX
        } else if vertical.discrete != 0 {
          vertical.discrete as f32 * SCROLL_NOTCH_PX
        } else {
          0.0
        };
        if dy_px.abs() > f32::EPSILON {
          let (ctrl, alt) = self
            .wayland
            .as_ref()
            .map(|rt| (rt.egui_modifiers.ctrl, rt.egui_modifiers.alt))
            .unwrap_or((false, false));
          if ctrl {
            self.adjust_font_size(if dy_px < 0.0 { 2.0 } else { -2.0 });
            return;
          }
          if alt {
            self.adjust_background_opacity(if dy_px < 0.0 { 0.05 } else { -0.05 });
            return;
          }
          self.pending_reanchor_token = None;
          let reading_line_y = self.reading_line_y();
          self.playback.manual_scroll_delta(
            dy_px,
            &self.script_doc.tokens,
            reading_line_y,
            self.content_height,
          );
          self.notify_speech_manual_jump(self.playback.current_token_idx());
          self.mark_spring_settling();
          self.needs_redraw = true;
        }
      }
    }
  }

  fn spawn_pointer(&mut self, qh: &QueueHandle<Self>, seat: &wl_seat::WlSeat) -> PointerWrapper {
    let Some(rt) = &mut self.wayland else {
      unreachable!("runtime must exist when spawning pointer");
    };
    if let Some(shm) = &rt.shm {
      let cursor_surface = rt.compositor.create_surface(qh);
      if let Ok(themed) = rt.seat_state.get_pointer_with_theme::<Self, ()>(
        qh,
        seat,
        shm.wl_shm(),
        cursor_surface,
        ThemeSpec::System,
      ) {
        return PointerWrapper::Themed(themed);
      }
    }
    let ptr = rt
      .seat_state
      .get_pointer(qh, seat)
      .expect("seat reported Pointer capability");
    PointerWrapper::Plain(ptr)
  }
}

fn scan_installed_models(models_dir: &Path) -> HashSet<String> {
  let mgr = ModelManager::new(models_dir.to_path_buf());
  ModelManager::registry()
    .iter()
    .filter(|spec| mgr.is_installed(spec.id))
    .map(|spec| spec.id.to_string())
    .collect()
}

fn resolve_output_logical_size(info: &smithay_client_toolkit::output::OutputInfo) -> (u32, u32) {
  if let Some((w, h)) = info.logical_size
    && w > 0
    && h > 0
  {
    return (w as u32, h as u32);
  }
  let scale = info.scale_factor.max(1) as u32;
  if let Some(mode) = info
    .modes
    .iter()
    .find(|m| m.current)
    .or_else(|| info.modes.first())
  {
    let w = (mode.dimensions.0.max(0) as u32) / scale;
    let h = (mode.dimensions.1.max(0) as u32) / scale;
    return (w.max(1), h.max(1));
  }
  (0, 0)
}

fn desired_layer_interactivity(input_region: &InputRegionState) -> KeyboardInteractivity {
  if !input_region.is_click_through() || input_region.hud_visible() {
    KeyboardInteractivity::OnDemand
  } else {
    KeyboardInteractivity::None
  }
}

fn apply_layer_anchor_and_margin(layer: &LayerSurface, geom: OverlayGeometry, output_w: u32) {
  let top = geom.top_margin.max(0);
  if geom.horizontal_offset != 0 && output_w > 0 {
    layer.set_anchor(Anchor::TOP | Anchor::LEFT);
    let left = ((i64::from(output_w) - i64::from(geom.width)) / 2
      + i64::from(geom.horizontal_offset))
    .clamp(0, i64::from(i32::MAX)) as i32;
    layer.set_margin(top, 0, 0, left);
  } else {
    layer.set_anchor(Anchor::TOP);
    layer.set_margin(top, 0, 0, 0);
  }
}

fn drag_surface_origin_delta(
  start: OverlayGeometry,
  current: OverlayGeometry,
  output_w: u32,
) -> (f64, f64) {
  let start_left =
    (i64::from(output_w) - i64::from(start.width)) / 2 + i64::from(start.horizontal_offset);
  let cur_left =
    (i64::from(output_w) - i64::from(current.width)) / 2 + i64::from(current.horizontal_offset);
  (
    (cur_left - start_left) as f64,
    f64::from(current.top_margin - start.top_margin),
  )
}

fn should_create_initial_overlay(overlay_visible: bool, has_shell: bool) -> bool {
  overlay_visible && !has_shell
}

fn should_rebind_on_output_event(initialized: bool) -> bool {
  initialized
}

fn should_flush_drag_now(allow_drag_flush: bool, resize_awaiting_configure: bool) -> bool {
  allow_drag_flush && !resize_awaiting_configure
}

pub(crate) fn select_dnd_offer_actions(
  source_actions: DndAction,
  supports_uri_list: bool,
) -> (DndAction, DndAction) {
  if supports_uri_list && source_actions.contains(DndAction::Copy) {
    (DndAction::Copy, DndAction::Copy)
  } else {
    (DndAction::None, DndAction::None)
  }
}

fn wayland_display_handle(conn: &Connection) -> RawDisplayHandle {
  let ptr = NonNull::new(conn.backend().display_ptr().cast())
    .expect("Wayland display pointer must be non-null");
  RawDisplayHandle::Wayland(wgpu::rwh::WaylandDisplayHandle::new(ptr))
}

fn wayland_window_handle(surface: &wl_surface::WlSurface) -> RawWindowHandle {
  let ptr =
    NonNull::new(surface.id().as_ptr().cast()).expect("wl_surface proxy pointer must be non-null");
  RawWindowHandle::Wayland(wgpu::rwh::WaylandWindowHandle::new(ptr))
}

/// Extracts the first Markdown (`.md` / `.markdown`) `file://` URI path from a `text/uri-list` payload.
pub(crate) fn parse_dnd_uri_list(raw: &str) -> Option<PathBuf> {
  for line in raw.lines() {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
      continue;
    }
    let Some(path) = file_uri_to_path(trimmed) else {
      continue;
    };
    let is_md = path
      .extension()
      .and_then(|ext| ext.to_str())
      .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown"));
    if is_md {
      return Some(path);
    }
  }
  None
}

fn resize_edge_for_drag_mode(mode: DragMode) -> Option<xdg_toplevel::ResizeEdge> {
  match mode {
    DragMode::ResizeLeft => Some(xdg_toplevel::ResizeEdge::Left),
    DragMode::ResizeRight => Some(xdg_toplevel::ResizeEdge::Right),
    DragMode::ResizeBottom => Some(xdg_toplevel::ResizeEdge::Bottom),
    DragMode::ResizeBottomLeft => Some(xdg_toplevel::ResizeEdge::BottomLeft),
    DragMode::ResizeBottomRight => Some(xdg_toplevel::ResizeEdge::BottomRight),
    DragMode::Move | DragMode::None => None,
  }
}

impl CompositorHandler for WaylandApp {
  fn scale_factor_changed(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    surface: &wl_surface::WlSurface,
    new_factor: i32,
  ) {
    let matches_setup = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| s.wl_surface() == surface);
    if matches_setup {
      let has_fractional = self
        .wayland
        .as_ref()
        .and_then(|rt| rt.setup_window.as_ref())
        .is_some_and(|s| s.fractional_scale.is_some() && s.viewport.is_some());
      if has_fractional {
        return;
      }
      let next = FractionalScale::from_scale_120((new_factor.max(1) as u32) * 120);
      if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
        && next != setup.scale
      {
        setup.scale = next;
        setup.size_dirty = true;
        setup.needs_redraw = true;
      }
      return;
    }

    let matches_camera = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.camera_window.as_ref())
      .is_some_and(|c| c.wl_surface() == surface);
    if matches_camera {
      let has_fractional = self
        .wayland
        .as_ref()
        .and_then(|rt| rt.camera_window.as_ref())
        .is_some_and(|c| c.fractional_scale.is_some() && c.viewport.is_some());
      if has_fractional {
        return;
      }
      let next = FractionalScale::from_scale_120((new_factor.max(1) as u32) * 120);
      if let Some(rt) = &mut self.wayland
        && let Some(cam) = &mut rt.camera_window
        && next != cam.scale
      {
        cam.scale = next;
        cam.size_dirty = true;
        cam.needs_redraw = true;
      }
      return;
    }

    if self.overlay_wl_surface().as_ref() != Some(surface) {
      return;
    }
    let has_fractional = self
      .wayland
      .as_ref()
      .is_some_and(|rt| rt.fractional_scale.is_some() && rt.viewport.is_some());
    if has_fractional {
      return;
    }
    let next = FractionalScale::from_scale_120((new_factor.max(1) as u32) * 120);
    if next != self.scale {
      self.scale = next;
      self.apply_surface_scale_and_size(self.logical_size.0, self.logical_size.1);
      self.needs_relayout = true;
      self.needs_redraw = true;
    }
  }

  fn transform_changed(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _surface: &wl_surface::WlSurface,
    _new_transform: wl_output::Transform,
  ) {
  }

  fn frame(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    surface: &wl_surface::WlSurface,
    _time: u32,
  ) {
    let matches_setup = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| s.wl_surface() == surface);
    if matches_setup {
      let should_draw = if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
      {
        setup.frame_pending = false;
        setup.frame_callback_queued = false;
        setup.needs_redraw
      } else {
        false
      };
      if should_draw {
        self.render_setup_window();
      }
      return;
    }

    let matches_camera = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.camera_window.as_ref())
      .is_some_and(|c| c.wl_surface() == surface);
    if matches_camera {
      let should_draw = if let Some(rt) = &mut self.wayland
        && let Some(cam) = &mut rt.camera_window
      {
        cam.frame_pending = false;
        cam.frame_callback_queued = false;
        cam.needs_redraw || self.has_new_camera_window_frame()
      } else {
        false
      };
      if should_draw {
        self.render_camera_window();
      }
      return;
    }

    if self.overlay_wl_surface().as_ref() != Some(surface) {
      return;
    }
    if let Some(rt) = &mut self.wayland {
      rt.frame_pending = false;
      rt.frame_callback_queued = false;
    }
    if self.needs_redraw || self.is_animating() {
      self.render_and_schedule(true);
    }
  }

  fn surface_enter(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _surface: &wl_surface::WlSurface,
    _output: &wl_output::WlOutput,
  ) {
  }

  fn surface_leave(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _surface: &wl_surface::WlSurface,
    _output: &wl_output::WlOutput,
  ) {
  }
}

impl OutputHandler for WaylandApp {
  fn output_state(&mut self) -> &mut OutputState {
    &mut self
      .wayland
      .as_mut()
      .expect("Wayland runtime initialized")
      .output_state
  }

  fn new_output(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _output: wl_output::WlOutput,
  ) {
    self.rebuild_outputs(None);
    let initialized = self.wayland.as_ref().is_some_and(|rt| rt.initialized);
    if should_rebind_on_output_event(initialized) {
      self.maybe_rebind_pinned_output();
    }
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.needs_redraw = true;
    }
  }

  fn update_output(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _output: wl_output::WlOutput,
  ) {
    self.rebuild_outputs(None);
    let initialized = self.wayland.as_ref().is_some_and(|rt| rt.initialized);
    if should_rebind_on_output_event(initialized) {
      self.maybe_rebind_pinned_output();
    }
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.needs_redraw = true;
    }
  }

  fn output_destroyed(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    output: wl_output::WlOutput,
  ) {
    self.rebuild_outputs(Some(&output));
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
    {
      setup.needs_redraw = true;
    }

    let lost_active = self
      .wayland
      .as_mut()
      .is_some_and(|rt| rt.layer_lifecycle.on_output_destroyed(&output));

    if lost_active && self.overlay_visible {
      self.drag.end();
      self.destroy_overlay_surface();
      if select_output(&self.outputs, self.config.pinned_output.as_deref()).is_some() {
        if let Err(err) = self.create_overlay_surface() {
          tracing::error!("failed to recreate overlay on fallback output: {err}");
        }
      } else {
        tracing::warn!("all Wayland outputs disconnected; waiting for output reconnect");
      }
    }
  }
}

impl LayerShellHandler for WaylandApp {
  fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
    let matches_current = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.shell.as_ref())
      .is_some_and(|s| matches!(s, OverlayShell::Layer(cur) if cur == layer));
    if !matches_current {
      return;
    }
    self.drag.end();
    if let Some(rt) = &mut self.wayland {
      rt.layer_lifecycle
        .on_layer_closed(Instant::now(), LAYER_CLOSED_GRACE_PERIOD);
    }
    self.destroy_overlay_surface();
    self.arm_layer_closed_timer();
  }

  fn configure(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    layer: &LayerSurface,
    configure: LayerSurfaceConfigure,
    _serial: u32,
  ) {
    let matches_current = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.shell.as_ref())
      .is_some_and(|s| matches!(s, OverlayShell::Layer(cur) if cur == layer));
    if !matches_current {
      return;
    }

    let (w, h) =
      DragResizeController::resolve_configure_size(configure.new_size, self.config.geometry);
    let size_changed = w != self.logical_size.0 || h != self.logical_size.1;
    self.config.geometry.width = w;
    self.config.geometry.height = h;
    self.apply_surface_scale_and_size(w, h);

    let first_configure = self.wayland.as_ref().is_some_and(|rt| !rt.configured);
    if let Some(rt) = &mut self.wayland {
      rt.configured = true;
      rt.frame_pending = false;
      rt.resize_awaiting_configure = false;
      rt.render_retry_after = None;
    }

    if first_configure || size_changed {
      let rects = self.input_region.active_rects(w as i32, h as i32);
      self.apply_input_region(&rects);
      self.sync_overlay_blur();
      self.needs_relayout = true;
    }
    self.needs_redraw = true;
    self.render_and_schedule(false);
  }
}

impl WindowHandler for WaylandApp {
  fn request_close(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, window: &Window) {
    let matches_setup = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| &s.window == window);
    if matches_setup {
      self.close_setup_window();
      return;
    }

    let matches_camera = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.camera_window.as_ref())
      .is_some_and(|c| &c.window == window);
    if matches_camera {
      self.set_webcam_mode(WebcamMode::Off);
      return;
    }

    let matches_overlay = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.shell.as_ref())
      .is_some_and(|s| matches!(s, OverlayShell::Xdg(w) if w == window));
    if !matches_overlay {
      return;
    }
    if self.has_tray || self.setup_open {
      self.set_overlay_visible(false);
    } else {
      self.overlay_visible = false;
      self.exit = true;
      self.stop_webcam_pipeline();
      self.sync_shared_status();
    }
  }

  fn configure(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    window: &Window,
    configure: WindowConfigure,
    _serial: u32,
  ) {
    let matches_setup = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| &s.window == window);
    if matches_setup {
      let resizing = configure.is_resizing();
      let was_configured = if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
      {
        let w = configure
          .new_size
          .0
          .map_or(setup.logical_size.0, |v| v.get().max(SETUP_MIN_WIDTH));
        let h = configure
          .new_size
          .1
          .map_or(setup.logical_size.1, |v| v.get().max(SETUP_MIN_HEIGHT));
        let was_configured = setup.configured;
        let size_changed = w != setup.logical_size.0 || h != setup.logical_size.1;
        setup.configured = true;
        setup.is_resizing = resizing;
        if !was_configured || size_changed {
          setup.logical_size = (w, h);
          setup.size_dirty = true;
          setup.render_retry_after = None;
          setup.needs_redraw = true;
        }
        if !was_configured {
          setup.frame_pending = false;
        }
        was_configured
      } else {
        true
      };
      if !was_configured {
        self.render_setup_window();
      }
      return;
    }

    let matches_camera = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.camera_window.as_ref())
      .is_some_and(|c| &c.window == window);
    if matches_camera {
      let resizing = configure.is_resizing();
      let was_configured = if let Some(rt) = &mut self.wayland
        && let Some(cam) = &mut rt.camera_window
      {
        let w = configure
          .new_size
          .0
          .map_or(cam.logical_size.0, |v| v.get().max(1));
        let h = configure
          .new_size
          .1
          .map_or(cam.logical_size.1, |v| v.get().max(1));
        let was_configured = cam.configured;
        let size_changed = w != cam.logical_size.0 || h != cam.logical_size.1;
        cam.configured = true;
        cam.is_resizing = resizing;
        if !was_configured || size_changed {
          cam.logical_size = (w, h);
          cam.size_dirty = true;
          cam.render_retry_after = None;
          cam.needs_redraw = true;
        }
        if !was_configured {
          cam.frame_pending = false;
        }
        was_configured
      } else {
        true
      };
      if !was_configured {
        self.render_camera_window();
      }
      return;
    }

    let matches_overlay = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.shell.as_ref())
      .is_some_and(|s| matches!(s, OverlayShell::Xdg(w) if w == window));
    if !matches_overlay {
      return;
    }

    let w = configure
      .new_size
      .0
      .map_or(self.config.geometry.width, |v| v.get())
      .max(DragResizeController::MIN_WIDTH);
    let h = configure
      .new_size
      .1
      .map_or(self.config.geometry.height, |v| v.get())
      .max(DragResizeController::MIN_HEIGHT);

    let size_changed = w != self.logical_size.0 || h != self.logical_size.1;
    let is_resizing = configure.is_resizing();
    let was_resizing = self.wayland.as_ref().is_some_and(|rt| rt.xdg_was_resizing);

    if size_changed {
      self.config.geometry.width = w;
      self.config.geometry.height = h;
      self.config_dirty = true;
    }

    window.set_window_geometry(0, 0, w, h);
    self.apply_surface_scale_and_size(w, h);

    let first_configure = self.wayland.as_ref().is_some_and(|rt| !rt.configured);
    if let Some(rt) = &mut self.wayland {
      rt.configured = true;
      rt.frame_pending = false;
      rt.resize_awaiting_configure = false;
      rt.render_retry_after = None;
      rt.xdg_was_resizing = is_resizing;
    }

    if was_resizing && !is_resizing && self.config_dirty {
      self.flush_config_if_dirty();
    }

    if first_configure || size_changed {
      let rects = self.input_region.active_rects(w as i32, h as i32);
      self.apply_input_region(&rects);
      self.sync_overlay_blur();
      self.needs_relayout = true;
    }
    self.needs_redraw = true;
    self.render_and_schedule(false);
  }
}

impl SeatHandler for WaylandApp {
  fn seat_state(&mut self) -> &mut SeatState {
    &mut self
      .wayland
      .as_mut()
      .expect("Wayland runtime initialized")
      .seat_state
  }

  fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
    self.ensure_seat_tracked(&seat);
  }

  fn new_capability(
    &mut self,
    _conn: &Connection,
    qh: &QueueHandle<Self>,
    seat: wl_seat::WlSeat,
    capability: Capability,
  ) {
    self.ensure_seat_tracked(&seat);

    if capability == Capability::Keyboard {
      let needs_kbd = self
        .wayland
        .as_ref()
        .and_then(|rt| rt.seats.iter().find(|s| s.seat == seat))
        .is_some_and(|s| s.keyboard.is_none());
      if needs_kbd {
        let kbd = self
          .wayland
          .as_mut()
          .unwrap()
          .seat_state
          .get_keyboard(qh, &seat, None);
        if let Ok(keyboard) = kbd
          && let Some(seat_obj) = self
            .wayland
            .as_mut()
            .unwrap()
            .seats
            .iter_mut()
            .find(|s| s.seat == seat)
        {
          seat_obj.keyboard = Some(keyboard);
        }
      }
    }

    if capability == Capability::Pointer {
      let needs_ptr = self
        .wayland
        .as_ref()
        .and_then(|rt| rt.seats.iter().find(|s| s.seat == seat))
        .is_some_and(|s| s.pointer.is_none());
      if needs_ptr {
        let ptr = self.spawn_pointer(qh, &seat);
        if let Some(seat_obj) = self
          .wayland
          .as_mut()
          .unwrap()
          .seats
          .iter_mut()
          .find(|s| s.seat == seat)
        {
          seat_obj.pointer = Some(ptr);
        }
      }
    }
  }

  fn remove_capability(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    seat: wl_seat::WlSeat,
    capability: Capability,
  ) {
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let Some(seat_obj) = rt.seats.iter_mut().find(|s| s.seat == seat) else {
      return;
    };
    if capability == Capability::Keyboard
      && let Some(kbd) = seat_obj.keyboard.take()
    {
      kbd.release();
    }
    if capability == Capability::Pointer {
      seat_obj.pointer = None;
    }
  }

  fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
    if let Some(rt) = &mut self.wayland {
      rt.seats.retain(|s| s.seat != seat);
    }
  }
}

impl KeyboardHandler for WaylandApp {
  fn enter(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _keyboard: &wl_keyboard::WlKeyboard,
    surface: &wl_surface::WlSurface,
    _serial: u32,
    _raw: &[u32],
    _keysyms: &[Keysym],
  ) {
    let matches_setup = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| s.wl_surface() == surface);
    if matches_setup {
      if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
      {
        setup.keyboard_focus = true;
        setup.bridge.set_focused(true);
        setup.needs_redraw = true;
      }
      return;
    }

    if self.overlay_wl_surface().as_ref() == Some(surface) {
      self.keyboard_focus = true;
      if let Some(rt) = &self.wayland
        && let Some(hud) = &rt.overlay_hud
      {
        hud.borrow_mut().set_focused(true);
      }
    }
  }

  fn leave(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _keyboard: &wl_keyboard::WlKeyboard,
    surface: &wl_surface::WlSurface,
    _serial: u32,
  ) {
    let matches_setup = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| s.wl_surface() == surface);
    if matches_setup {
      if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
      {
        setup.keyboard_focus = false;
        setup.bridge.set_focused(false);
        setup.needs_redraw = true;
      }
      return;
    }

    if self.overlay_wl_surface().as_ref() == Some(surface) {
      self.keyboard_focus = false;
      if let Some(rt) = &self.wayland
        && let Some(hud) = &rt.overlay_hud
      {
        hud.borrow_mut().set_focused(false);
      }
    }
  }

  fn press_key(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _keyboard: &wl_keyboard::WlKeyboard,
    _serial: u32,
    event: KeyEvent,
  ) {
    let ctrl_held = self
      .wayland
      .as_ref()
      .is_some_and(|rt| rt.egui_modifiers.ctrl);
    if self.handle_key_press_with_modifiers(event.keysym, ctrl_held) {
      return;
    }

    let setup_focused = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| s.keyboard_focus);
    if setup_focused {
      if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
      {
        let wants_paste = setup.bridge.push_sctk_key(&event, true, false);
        setup.needs_redraw = true;
        if wants_paste {
          let tx = rt.async_tx.clone();
          std::thread::spawn(move || {
            let res = read_clipboard_text();
            let _ = tx.send(UiAsyncEvent::ClipboardEguiPaste(res));
          });
        }
      }
      return;
    }

    if self.keyboard_focus {
      self.handle_key_shortcut(event.keysym);
    }
  }

  fn repeat_key(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _keyboard: &wl_keyboard::WlKeyboard,
    _serial: u32,
    event: KeyEvent,
  ) {
    let setup_focused = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| s.keyboard_focus);
    if setup_focused {
      if let Some(rt) = &mut self.wayland
        && let Some(setup) = &mut rt.setup_window
      {
        let wants_paste = setup.bridge.push_sctk_key(&event, true, true);
        setup.needs_redraw = true;
        if wants_paste {
          let tx = rt.async_tx.clone();
          std::thread::spawn(move || {
            let res = read_clipboard_text();
            let _ = tx.send(UiAsyncEvent::ClipboardEguiPaste(res));
          });
        }
      }
      return;
    }

    if self.keyboard_focus && matches!(event.keysym, Keysym::Up | Keysym::Down) {
      self.handle_key_shortcut(event.keysym);
    }
  }

  fn release_key(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _keyboard: &wl_keyboard::WlKeyboard,
    _serial: u32,
    event: KeyEvent,
  ) {
    if let Some(rt) = &mut self.wayland
      && let Some(setup) = &mut rt.setup_window
      && setup.keyboard_focus
    {
      let _ = setup.bridge.push_sctk_key(&event, false, false);
      setup.needs_redraw = true;
    }
  }

  fn update_modifiers(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _keyboard: &wl_keyboard::WlKeyboard,
    _serial: u32,
    modifiers: Modifiers,
    _raw_modifiers: RawModifiers,
    _layout: u32,
  ) {
    let egui_mods = sctk_modifiers_to_egui(modifiers);
    if let Some(rt) = &mut self.wayland {
      rt.egui_modifiers = egui_mods;
      if let Some(setup) = &mut rt.setup_window {
        setup.bridge.set_modifiers(egui_mods);
      }
      if let Some(hud) = &rt.overlay_hud {
        hud.borrow_mut().set_modifiers(egui_mods);
      }
    }
  }
}

impl WaylandApp {
  fn handle_camera_pointer_event(&mut self, event: &PointerEvent) {
    let PointerEventKind::Press { button, .. } = event.kind else {
      return;
    };
    const BTN_RIGHT: u32 = 273;
    if button == BTN_LEFT {
      let now = Instant::now();
      let is_double = self
        .last_camera_click_at
        .is_some_and(|prev| now.saturating_duration_since(prev) <= Duration::from_millis(400));
      if is_double {
        self.last_camera_click_at = None;
        self.config.webcam.mirror_self_view = !self.config.webcam.mirror_self_view;
        self.mark_config_dirty();
        if let Some(rt) = &mut self.wayland
          && let Some(cam) = &mut rt.camera_window
        {
          cam.needs_redraw = true;
        }
      } else {
        self.last_camera_click_at = Some(now);
      }
    } else if button == BTN_RIGHT
      && let Some(rt) = &mut self.wayland
      && let Some(cam) = &mut rt.camera_window
    {
      let w = cam.logical_size.0.max(CAMERA_MIN_WIDTH);
      let h = ((w as f32 * 9.0 / 16.0).round() as u32).max(CAMERA_MIN_HEIGHT);
      if (w, h) != cam.logical_size {
        cam.logical_size = (w, h);
        cam.size_dirty = true;
        cam.needs_redraw = true;
      }
    }
  }
}

impl PointerHandler for WaylandApp {
  fn pointer_frame(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    pointer: &wl_pointer::WlPointer,
    events: &[PointerEvent],
  ) {
    let overlay_surface = self.overlay_wl_surface();
    let setup_surface = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .map(|s| s.wl_surface().clone());
    let camera_surface = self
      .wayland
      .as_ref()
      .and_then(|rt| rt.camera_window.as_ref())
      .map(|c| c.wl_surface().clone());

    for event in events {
      if setup_surface.as_ref() == Some(&event.surface) {
        self.handle_setup_pointer_event(event);
        continue;
      }
      if camera_surface.as_ref() == Some(&event.surface) {
        self.handle_camera_pointer_event(event);
        continue;
      }
      if overlay_surface.as_ref() == Some(&event.surface) {
        self.handle_overlay_pointer_event(pointer, event);
      }
    }
  }
}

impl ShmHandler for WaylandApp {
  fn shm_state(&mut self) -> &mut Shm {
    self
      .wayland
      .as_mut()
      .expect("Wayland runtime initialized")
      .shm
      .as_mut()
      .expect("wl_shm initialized")
  }
}

impl DataDeviceHandler for WaylandApp {
  fn enter(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    data_device: &WlDataDevice,
    _x: f64,
    _y: f64,
    surface: &wl_surface::WlSurface,
  ) {
    if self.overlay_wl_surface().as_ref() != Some(surface) {
      return;
    }
    let Some(rt) = &self.wayland else {
      return;
    };
    let Some(device) = rt
      .seats
      .iter()
      .filter_map(|s| s.data_device.as_ref())
      .find(|d| d.inner() == data_device)
    else {
      return;
    };
    let Some(offer) = device.data().drag_offer() else {
      return;
    };
    let supports_uri_list =
      offer.with_mime_types(|mimes| mimes.iter().any(|m| m == "text/uri-list"));
    if supports_uri_list {
      offer.accept_mime_type(offer.serial, Some("text/uri-list".to_string()));
      let (supported, preferred) = select_dnd_offer_actions(offer.source_actions, true);
      if supported != DndAction::None {
        offer.set_actions(supported, preferred);
      }
    } else {
      offer.accept_mime_type(offer.serial, None);
      offer.set_actions(DndAction::None, DndAction::None);
    }
  }

  fn leave(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _data_device: &WlDataDevice) {}

  fn motion(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _data_device: &WlDataDevice,
    _x: f64,
    _y: f64,
  ) {
  }

  fn selection(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _data_device: &WlDataDevice,
  ) {
  }

  fn drop_performed(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    data_device: &WlDataDevice,
  ) {
    let Some(rt) = &mut self.wayland else {
      return;
    };
    let Some(device) = rt
      .seats
      .iter()
      .filter_map(|s| s.data_device.as_ref())
      .find(|d| d.inner() == data_device)
    else {
      return;
    };
    let Some(offer) = device.data().drag_offer() else {
      return;
    };
    let has_uri_list = offer.with_mime_types(|mimes| mimes.iter().any(|m| m == "text/uri-list"));
    if !has_uri_list {
      offer.finish();
      offer.destroy();
      return;
    }

    let read_pipe = match offer.receive("text/uri-list".to_string()) {
      Ok(pipe) => pipe,
      Err(err) => {
        tracing::warn!("failed to receive dropped text/uri-list offer: {err}");
        offer.finish();
        offer.destroy();
        return;
      }
    };

    let offer_clone = offer.clone();
    let loop_handle = rt.loop_handle.clone();
    rt.dnd_offers.push(PendingDndOffer {
      offer: offer.clone(),
      data: Vec::new(),
      token: None,
    });

    match loop_handle.insert_source(read_pipe, move |_, file_ev, app| {
      let Some(rt) = &mut app.wayland else {
        return PostAction::Remove;
      };
      let Some(pos) = rt.dnd_offers.iter().position(|o| o.offer == offer_clone) else {
        return PostAction::Remove;
      };
      let mut pending = rt.dnd_offers.swap_remove(pos);

      // SAFETY: `calloop` guarantees `file_ev` stays open while the callback runs.
      let file: &mut File = unsafe { file_ev.get_mut() };
      let mut reader = BufReader::new(file);
      let consumed = match reader.fill_buf() {
        Ok([]) => {
          pending.offer.finish();
          pending.offer.destroy();
          app.handle_dnd_drop_bytes(&pending.data);
          return PostAction::Remove;
        }
        Ok(buf) => {
          pending.data.extend_from_slice(buf);
          let len = buf.len();
          rt.dnd_offers.push(pending);
          len
        }
        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
          rt.dnd_offers.push(pending);
          return PostAction::Continue;
        }
        Err(err) => {
          tracing::warn!("error reading DnD URI list pipe: {err}");
          pending.offer.finish();
          pending.offer.destroy();
          return PostAction::Remove;
        }
      };
      reader.consume(consumed);
      PostAction::Continue
    }) {
      Ok(token) => {
        if let Some(last) = rt.dnd_offers.last_mut() {
          last.token = Some(token);
        }
      }
      Err(err) => {
        tracing::warn!("failed to register DnD read pipe in event loop: {err}");
        if let Some(pos) = rt.dnd_offers.iter().position(|o| o.offer == offer) {
          let pending = rt.dnd_offers.swap_remove(pos);
          pending.offer.finish();
          pending.offer.destroy();
        }
      }
    }
  }
}

impl DataOfferHandler for WaylandApp {
  fn source_actions(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    offer: &mut DragOffer,
    actions: DndAction,
  ) {
    let supports_uri_list =
      offer.with_mime_types(|mimes| mimes.iter().any(|m| m == "text/uri-list"));
    let (supported, preferred) = select_dnd_offer_actions(actions, supports_uri_list);
    offer.set_actions(supported, preferred);
  }

  fn selected_action(
    &mut self,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
    _offer: &mut DragOffer,
    _actions: DndAction,
  ) {
  }
}

impl ProvidesRegistryState for WaylandApp {
  fn registry(&mut self) -> &mut RegistryState {
    &mut self
      .wayland
      .as_mut()
      .expect("Wayland runtime initialized")
      .registry_state
  }

  registry_handlers![OutputState, SeatState];
}

impl Dispatch<WpFractionalScaleV1, SurfaceScaleTag> for WaylandApp {
  fn event(
    state: &mut Self,
    _proxy: &WpFractionalScaleV1,
    event: wp_fractional_scale_v1::Event,
    data: &SurfaceScaleTag,
    _conn: &Connection,
    _qh: &QueueHandle<Self>,
  ) {
    let wp_fractional_scale_v1::Event::PreferredScale { scale } = event else {
      return;
    };
    let next = FractionalScale::from_scale_120(scale);

    let matches_setup = state
      .wayland
      .as_ref()
      .and_then(|rt| rt.setup_window.as_ref())
      .is_some_and(|s| s.scale_tag == data.0);
    if matches_setup {
      if let Some(rt) = &mut state.wayland
        && let Some(setup) = &mut rt.setup_window
        && next != setup.scale
      {
        setup.scale = next;
        setup.size_dirty = true;
        setup.needs_redraw = true;
      }
      return;
    }

    let matches_camera = state
      .wayland
      .as_ref()
      .and_then(|rt| rt.camera_window.as_ref())
      .is_some_and(|c| c.scale_tag == data.0);
    if matches_camera {
      if let Some(rt) = &mut state.wayland
        && let Some(cam) = &mut rt.camera_window
        && next != cam.scale
      {
        cam.scale = next;
        cam.size_dirty = true;
        cam.needs_redraw = true;
      }
      return;
    }

    let is_active = state
      .wayland
      .as_ref()
      .is_some_and(|rt| rt.active_scale_tag == data.0);
    if !is_active {
      return;
    }
    if next != state.scale {
      state.scale = next;
      state.apply_surface_scale_and_size(state.logical_size.0, state.logical_size.1);
      state.needs_relayout = true;
      state.needs_redraw = true;
    }
  }
}

delegate_registry!(WaylandApp);
wayland_client::delegate_noop!(WaylandApp: ignore WpViewporter);
wayland_client::delegate_noop!(WaylandApp: ignore WpViewport);
wayland_client::delegate_noop!(WaylandApp: ignore WpFractionalScaleManagerV1);
wayland_client::delegate_noop!(WaylandApp: ignore OrgKdeKwinBlurManager);
wayland_client::delegate_noop!(WaylandApp: ignore OrgKdeKwinBlur);
wayland_client::delegate_noop!(WaylandApp: ignore XdgToplevelIconManagerV1);
wayland_client::delegate_noop!(WaylandApp: ignore XdgToplevelIconV1);

struct AppToplevelIcon {
  icon: XdgToplevelIconV1,
  _pool: Option<SlotPool>,
  _buffers: Vec<ShmBuffer>,
}

impl Drop for AppToplevelIcon {
  fn drop(&mut self) {
    self.icon.destroy();
  }
}

fn create_app_toplevel_icon(
  manager: &XdgToplevelIconManagerV1,
  shm: Option<&Shm>,
  qh: &QueueHandle<WaylandApp>,
) -> AppToplevelIcon {
  let icon = manager.create_icon(qh, ());
  icon.set_name(APP_ID.to_string());

  let mut pool_opt = None;
  let mut buffers = Vec::new();
  if let Some(shm) = shm {
    // 64x64 (scale 1) + 128x128 (scale 2) ARGB8888 = 16 KiB + 64 KiB = 80 KiB.
    if let Ok(mut pool) = SlotPool::new((64 * 64 + 128 * 128) * 4, shm) {
      for (dim, scale) in [(64_u32, 1_i32), (128_u32, 2_i32)] {
        let stride = (dim * 4) as i32;
        if let Ok((buffer, canvas)) =
          pool.create_buffer(dim as i32, dim as i32, stride, wl_shm::Format::Argb8888)
        {
          let pixels = render_app_icon_argb8888_premul(dim);
          if canvas.len() >= pixels.len() {
            canvas[..pixels.len()].copy_from_slice(&pixels);
            icon.add_buffer(buffer.wl_buffer(), scale);
            buffers.push(buffer);
          }
        }
      }
      pool_opt = Some(pool);
    }
  }

  AppToplevelIcon {
    icon,
    _pool: pool_opt,
    _buffers: buffers,
  }
}

fn apply_toplevel_icon(rt: &WaylandRuntime, window: &Window) {
  if let Some(mgr) = rt.toplevel_icon_manager.as_ref().and_then(|m| m.get().ok())
    && let Some(app_icon) = rt.app_toplevel_icon.as_ref()
  {
    mgr.set_icon(window.xdg_toplevel(), Some(&app_icon.icon));
  }
}
smithay_client_toolkit::delegate_dispatch2!(WaylandApp);

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use smithay_client_toolkit::seat::keyboard::Keysym;

  use super::*;
  use crate::config::AppConfig;
  use crate::playback::PlaybackState;

  #[test]
  fn select_output_picks_pinned_and_falls_back_without_mutating_config() {
    let cfg = AppConfig {
      pinned_output: Some("DP-2".to_string()),
      ..AppConfig::default()
    };

    let outputs = vec![
      OutputInfo {
        name: "eDP-1".to_string(),
        description: "Built-in Display".to_string(),
        logical_size: (1920, 1080),
      },
      OutputInfo {
        name: "DP-2".to_string(),
        description: "Studio Monitor".to_string(),
        logical_size: (2560, 1440),
      },
    ];

    assert_eq!(
      select_output(&outputs, cfg.pinned_output.as_deref()),
      Some(1)
    );
    assert_eq!(
      select_output(&outputs, cfg.pinned_output.as_deref()),
      Some(1)
    );

    let disconnected = vec![outputs[0].clone()];
    assert_eq!(
      select_output(&disconnected, cfg.pinned_output.as_deref()),
      Some(0)
    );
    assert_eq!(cfg.pinned_output.as_deref(), Some("DP-2"));
    assert_eq!(select_output(&outputs, None), Some(0));
  }

  #[test]
  fn select_output_returns_none_when_empty() {
    assert_eq!(select_output(&[], Some("DP-2")), None);
    assert_eq!(select_output(&[], None), None);
  }

  #[test]
  fn keyboard_shortcuts_update_playback_click_through_setup_and_exit() {
    let cfg = AppConfig::default();
    let mut app = WaylandApp::new_for_test(cfg);
    assert_eq!(app.playback().state(), PlaybackState::Paused);
    assert_eq!(app.playback().manual_wpm(), 140);
    assert!(!app.input_region_state().is_click_through());
    assert!(!app.is_setup_open());
    assert!(app.is_overlay_visible());
    assert!(!app.should_exit());

    app.handle_key_shortcut(Keysym::space);
    assert!(matches!(
      app.playback().state(),
      PlaybackState::Countdown { .. }
    ));
    app.handle_key_shortcut(Keysym::space);
    assert_eq!(app.playback().state(), PlaybackState::Paused);

    // Rewind/forward shortcuts (Left/Right/PageUp/PageDown) adjust scroll target and bump speech epoch.
    app.content_height = 1200.0;
    let epoch_before = app.speech_epoch;
    app.handle_key_shortcut(Keysym::Page_Down);
    assert!(app.speech_epoch > epoch_before);
    assert!(app.playback.is_settling());
    for _ in 0..120 {
      app.poll_and_tick_playback(1.0 / 60.0);
    }
    let after_fwd = app.playback.scroll_y();
    assert!(after_fwd > 100.0);

    app.handle_key_shortcut(Keysym::Left);
    for _ in 0..120 {
      app.poll_and_tick_playback(1.0 / 60.0);
    }
    assert!(
      app.playback.scroll_y() < after_fwd - 50.0,
      "Left shortcut should rewind scroll (before={after_fwd}, after={})",
      app.playback.scroll_y()
    );

    app.handle_key_shortcut(Keysym::Up);
    assert_eq!(app.playback().manual_wpm(), 150);
    assert_eq!(app.config().playback.manual_wpm, 150);
    app.handle_key_shortcut(Keysym::Down);
    assert_eq!(app.playback().manual_wpm(), 140);
    assert_eq!(app.config().playback.manual_wpm, 140);

    app.handle_key_shortcut(Keysym::r);
    assert!(matches!(
      app.playback().state(),
      PlaybackState::Countdown { .. }
    ));

    app.handle_key_shortcut(Keysym::Home);
    assert!(matches!(
      app.playback().state(),
      PlaybackState::Countdown { .. }
    ));

    app.handle_key_shortcut(Keysym::c);
    assert!(app.input_region_state().is_click_through());
    app.handle_key_shortcut(Keysym::C);
    assert!(!app.input_region_state().is_click_through());

    app.handle_key_shortcut(Keysym::s);
    assert!(app.is_setup_open());
    app.handle_key_shortcut(Keysym::S);
    assert!(!app.is_setup_open());

    app.handle_key_shortcut(Keysym::Escape);
    assert!(!app.is_overlay_visible());
    assert!(app.should_exit());
  }

  #[test]
  fn parse_dnd_uri_list_extracts_first_markdown_file() {
    let payload = "# comment\r\nfile:///tmp/photo.png\r\nfile:///home/user/My%20Script.md\r\n";
    assert_eq!(
      parse_dnd_uri_list(payload),
      Some(PathBuf::from("/home/user/My Script.md"))
    );

    let localhost = "file://localhost/tmp/notes.MARKDOWN\n";
    assert_eq!(
      parse_dnd_uri_list(localhost),
      Some(PathBuf::from("/tmp/notes.MARKDOWN"))
    );

    assert_eq!(parse_dnd_uri_list("file:///tmp/image.png\r\n"), None);
    assert_eq!(parse_dnd_uri_list(""), None);
  }

  #[test]
  fn drag_surface_origin_delta_compensates_for_layer_shift() {
    let start = OverlayGeometry {
      width: 780,
      height: 260,
      top_margin: 8,
      horizontal_offset: 0,
    };
    let shifted = OverlayGeometry {
      width: 780,
      height: 260,
      top_margin: 20,
      horizontal_offset: 25,
    };
    assert_eq!(
      drag_surface_origin_delta(start, shifted, 1920),
      (25.0, 12.0)
    );
  }

  #[test]
  fn startup_roundtrip_guards_prevent_premature_and_duplicate_surface_creation() {
    assert!(!should_rebind_on_output_event(false));
    assert!(should_rebind_on_output_event(true));

    assert!(should_create_initial_overlay(true, false));
    assert!(!should_create_initial_overlay(true, true));
    assert!(!should_create_initial_overlay(false, false));
  }

  #[test]
  fn layer_unplug_falls_back_regardless_of_closed_vs_output_destroyed_order() {
    let mut cfg = AppConfig {
      pinned_output: Some("DP-2".to_string()),
      ..AppConfig::default()
    };
    let edp = OutputInfo {
      name: "eDP-1".to_string(),
      description: "Built-in".to_string(),
      logical_size: (1920, 1080),
    };
    let dp2 = OutputInfo {
      name: "DP-2".to_string(),
      description: "External".to_string(),
      logical_size: (2560, 1440),
    };
    let t0 = Instant::now();

    // Order A: `output_destroyed` arrives before stale `closed`.
    let mut lifecycle_a = LayerLifecycleState::default();
    lifecycle_a.on_surface_created(Some("DP-2"));
    assert!(lifecycle_a.on_output_destroyed(&"DP-2"));
    let remaining = vec![edp.clone()];
    let fallback_idx = select_output(&remaining, cfg.pinned_output.as_deref());
    assert_eq!(fallback_idx, Some(0));
    lifecycle_a.on_surface_created(Some("eDP-1"));
    assert_eq!(cfg.pinned_output.as_deref(), Some("DP-2"));

    // Order B: `closed` arrives before `output_destroyed` (even across dispatch batches).
    let mut lifecycle_b = LayerLifecycleState::default();
    lifecycle_b.on_surface_created(Some("DP-2"));
    lifecycle_b.on_layer_closed(t0, LAYER_CLOSED_GRACE_PERIOD);
    lifecycle_b.on_surface_destroyed();
    assert_eq!(
      lifecycle_b.poll_closed_timeout(t0 + Duration::from_millis(10)),
      ClosedResolution::Pending
    );
    assert!(lifecycle_b.on_output_destroyed(&"DP-2"));
    assert_eq!(
      lifecycle_b.poll_closed_timeout(t0 + Duration::from_millis(200)),
      ClosedResolution::Idle
    );
    let fallback_idx_b = select_output(&remaining, cfg.pinned_output.as_deref());
    assert_eq!(fallback_idx_b, Some(0));
    lifecycle_b.on_surface_created(Some("eDP-1"));
    assert_eq!(cfg.pinned_output.as_deref(), Some("DP-2"));

    // Real compositor kill without `output_destroyed` expires cleanly after the grace period.
    let mut lifecycle_c = LayerLifecycleState::default();
    lifecycle_c.on_surface_created(Some("DP-2"));
    lifecycle_c.on_layer_closed(t0, LAYER_CLOSED_GRACE_PERIOD);
    lifecycle_c.on_surface_destroyed();
    assert_eq!(
      lifecycle_c.poll_closed_timeout(t0 + Duration::from_millis(200)),
      ClosedResolution::Expired
    );
    // Keep `dp2` referenced and verify mutability only via explicit clear if ever desired.
    let _ = (&dp2, &mut cfg);
  }

  #[test]
  fn drag_flush_gate_allows_configure_to_render_without_starvation() {
    // Frame callback when idle -> may flush drag resize.
    assert!(should_flush_drag_now(true, false));
    // Frame callback while previous `set_size` awaits configure -> do not stack another resize.
    assert!(!should_flush_drag_now(true, true));
    // Configure callback (`allow_drag_flush = false`) -> always proceeds to render the configured size.
    assert!(!should_flush_drag_now(false, false));
    assert!(!should_flush_drag_now(false, true));
  }

  #[test]
  fn dnd_source_actions_never_passes_multibit_preferred_action() {
    let multi = DndAction::Copy | DndAction::Move | DndAction::Ask;
    assert_eq!(
      select_dnd_offer_actions(multi, true),
      (DndAction::Copy, DndAction::Copy)
    );
    assert_eq!(
      select_dnd_offer_actions(multi, false),
      (DndAction::None, DndAction::None)
    );
    assert_eq!(
      select_dnd_offer_actions(DndAction::Move, true),
      (DndAction::None, DndAction::None)
    );
    assert_eq!(
      select_dnd_offer_actions(DndAction::None, true),
      (DndAction::None, DndAction::None)
    );
  }

  #[test]
  fn apply_updated_config_marks_relayout_on_theme_change() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.needs_relayout = false;
    app.needs_redraw = false;

    let mut updated = app.config().clone();
    updated.theme = crate::config::ThemePreset::Light;
    app.handle_ui_action(UiAction::UpdateConfig(updated));

    assert_eq!(app.config().theme, crate::config::ThemePreset::Light);
    assert!(
      app.needs_relayout,
      "changing theme must trigger glyphon text relayout so cached Attrs colors update"
    );
    assert!(app.needs_redraw);
  }

  fn setup_scrolled_app_with_script(
    initial_md: &str,
    with_font_system: bool,
  ) -> (WaylandApp, String, f32) {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    if with_font_system {
      app.test_font_system = Some(glyphon::FontSystem::new());
    }
    app.load_script_text(initial_md.to_string(), None);

    // Shape once using a local FontSystem if `with_font_system` is false, mimicking an overlay
    // that was previously laid out and scrolled before being hidden.
    if app.test_font_system.is_some() {
      app.relayout_if_needed();
    } else {
      let mut fs = glyphon::FontSystem::new();
      app.content_height = crate::render::overlay::shape_document_layout(
        &mut fs,
        &mut app.script_doc,
        &app.config,
        app.logical_size.0 as f32,
      );
      app.needs_relayout = false;
    }

    let anchor_idx = app
      .script_doc
      .tokens
      .iter()
      .position(|t| t.normalized == "anchor")
      .expect("anchor token must exist");
    let reading_line_y = app.reading_line_y();
    app
      .playback
      .set_target_token(anchor_idx, &app.script_doc.tokens, reading_line_y);
    for _ in 0..40 {
      app.playback.tick(
        0.05,
        &app.script_doc.tokens,
        reading_line_y,
        app.content_height,
      );
    }
    let initial_scroll = app.playback.scroll_y();
    assert!(
      initial_scroll > 40.0,
      "expected scrolled test baseline > 40px, got {initial_scroll}"
    );
    let settled_word = app.script_doc.tokens[app.playback.current_token_idx()]
      .normalized
      .clone();
    (app, settled_word, initial_scroll)
  }

  #[test]
  fn script_edit_and_cues_toggle_preserve_scroll_with_active_layout() {
    if !crate::render::overlay::test_fonts_available() {
      eprintln!("skipping: no system fonts available");
      return;
    }
    let initial = "# Section One\n\nOpening paragraph with plenty of words so it wraps across multiple lines comfortably inside the overlay.\n\nSecond paragraph adds even more vertical distance before the target line.\n\n> Quoted stage note here.\n\nThird paragraph brings us to the anchor marker word and continues onward.\n\nFourth paragraph trailing out at the bottom.\n";
    let (mut app, settled_word, initial_scroll) = setup_scrolled_app_with_script(initial, true);
    let old_idx = app.playback.current_token_idx();

    let edited = format!("# Section Zero\n\nInserted intro line above the reader.\n\n{initial}");
    app.handle_ui_action(UiAction::ApplyScriptEdit {
      text: edited,
      save_to_disk: false,
    });

    assert!(!app.needs_relayout);
    assert_eq!(app.pending_reanchor_token, None);

    let reading_line_y = app.reading_line_y();
    for _ in 0..20 {
      app.playback.tick(
        0.05,
        &app.script_doc.tokens,
        reading_line_y,
        app.content_height,
      );
    }
    let after_edit_scroll = app.playback.scroll_y();
    assert!(
      after_edit_scroll > initial_scroll,
      "inserting lines above anchor should advance scroll ({after_edit_scroll} > {initial_scroll}), not snap to 0"
    );
    let expected_anchor = app
      .script_doc
      .tokens
      .iter()
      .position(|t| t.normalized == settled_word)
      .unwrap();
    assert!(expected_anchor > old_idx);
    assert_eq!(app.playback.current_token_idx(), expected_anchor);

    let mut cues_cfg = app.config().clone();
    cues_cfg.blockquotes_are_cues = true;
    app.handle_ui_action(UiAction::UpdateConfig(cues_cfg));
    assert!(!app.needs_relayout);
    assert_eq!(app.pending_reanchor_token, None);

    for _ in 0..20 {
      app.playback.tick(
        0.05,
        &app.script_doc.tokens,
        reading_line_y,
        app.content_height,
      );
    }
    assert!(
      app.playback.scroll_y() > 40.0,
      "toggling blockquotes_are_cues must preserve scroll position, got {}",
      app.playback.scroll_y()
    );
  }

  #[test]
  fn script_edit_and_cues_toggle_defer_reanchor_when_overlay_hidden() {
    if !crate::render::overlay::test_fonts_available() {
      eprintln!("skipping: no system fonts available");
      return;
    }
    let initial = "# Section One\n\nOpening paragraph with plenty of words so it wraps across multiple lines comfortably inside the overlay.\n\nSecond paragraph adds even more vertical distance before the target line.\n\n> Quoted stage note here.\n\nThird paragraph brings us to the anchor marker word and continues onward.\n\nFourth paragraph trailing out at the bottom.\n";
    let (mut app, settled_word, initial_scroll) = setup_scrolled_app_with_script(initial, false);
    let old_idx = app.playback.current_token_idx();

    let edited = format!("# Section Zero\n\nInserted intro line above the reader.\n\n{initial}");
    app.handle_ui_action(UiAction::ApplyScriptEdit {
      text: edited,
      save_to_disk: false,
    });

    let expected_after_edit = app
      .script_doc
      .tokens
      .iter()
      .position(|t| t.normalized == settled_word)
      .unwrap();
    assert!(expected_after_edit > old_idx);
    assert!(app.needs_relayout);
    assert_eq!(app.pending_reanchor_token, Some(expected_after_edit));
    assert!(
      (app.playback.scroll_y() - initial_scroll).abs() < 1e-4,
      "hidden edit must not snap scroll_y before relayout"
    );

    let mut cues_cfg = app.config().clone();
    cues_cfg.blockquotes_are_cues = true;
    app.handle_ui_action(UiAction::UpdateConfig(cues_cfg));
    let expected_after_cues = app
      .script_doc
      .tokens
      .iter()
      .position(|t| t.normalized == settled_word)
      .unwrap();
    assert!(app.needs_relayout);
    assert_eq!(app.pending_reanchor_token, Some(expected_after_cues));
    assert!(
      (app.playback.scroll_y() - initial_scroll).abs() < 1e-4,
      "hidden cues toggle must not snap scroll_y before relayout"
    );

    // Simulate overlay becoming visible again and running its first relayout pass.
    app.test_font_system = Some(glyphon::FontSystem::new());
    app.relayout_if_needed();
    assert!(!app.needs_relayout);
    assert_eq!(app.pending_reanchor_token, None);

    let reading_line_y = app.reading_line_y();
    for _ in 0..20 {
      app.playback.tick(
        0.05,
        &app.script_doc.tokens,
        reading_line_y,
        app.content_height,
      );
    }
    assert!(
      app.playback.scroll_y() > initial_scroll,
      "deferred re-anchor must spring toward inserted-line offset ({} > {initial_scroll})",
      app.playback.scroll_y()
    );
    assert_eq!(app.playback.current_token_idx(), expected_after_cues);
  }

  #[test]
  fn destroy_overlay_surface_resets_hud_hover_focus_and_capture() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.handle_ui_action(UiAction::ToggleClickThrough);
    let pill =
      InputRegionState::corner_pill_rect(app.logical_size.0 as i32, app.logical_size.1 as i32);
    let _ = app.input_region.on_pointer_enter(
      (pill.x + 2) as f64,
      (pill.y + 2) as f64,
      app.logical_size.0 as i32,
      app.logical_size.1 as i32,
    );
    app.keyboard_focus = true;
    app.hud_pointer_captured = true;
    assert!(app.input_region_state().hud_visible());

    app.destroy_overlay_surface();
    assert!(!app.input_region_state().hud_visible());
    assert!(!app.keyboard_focus);
    assert!(!app.hud_pointer_captured);
    assert!(app.input_region_state().is_click_through());

    // Hiding the overlay in interactive mode also resets hover without a pointer Leave event.
    let mut interactive = WaylandApp::new_for_test(AppConfig::default());
    interactive.set_has_tray_for_test(true);
    let _ = interactive.input_region.on_pointer_enter(
      50.0,
      20.0,
      interactive.logical_size.0 as i32,
      interactive.logical_size.1 as i32,
    );
    assert!(interactive.input_region_state().hud_visible());
    interactive.set_overlay_visible(false);
    assert!(!interactive.input_region_state().hud_visible());
  }

  #[test]
  fn click_through_hud_stays_open_mid_press_and_reconciles_on_release() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.handle_ui_action(UiAction::ToggleClickThrough);
    let (sw, sh) = (app.logical_size.0 as i32, app.logical_size.1 as i32);
    let pill = InputRegionState::corner_pill_rect(sw, sh);
    let _ = app
      .input_region
      .on_pointer_enter((pill.x + 2) as f64, (pill.y + 2) as f64, sw, sh);
    assert!(app.input_region_state().hud_visible());
    assert!(app.is_pointer_in_hud((pill.x + 2) as f64, (pill.y + 2) as f64));

    // Clicking inside HUD captures BTN_LEFT; dragging below the HUD strip mid-press must NOT collapse it.
    app.hud_pointer_captured = true;
    app.update_hud_hover_on_motion(200.0, 90.0);
    assert!(
      app.input_region_state().hud_visible(),
      "HUD must remain visible while pointer is captured during press"
    );

    // Releasing BTN_LEFT while still inside the HUD keeps it visible.
    app.release_hud_pointer_capture(200.0, 20.0);
    assert!(!app.hud_pointer_captured);
    assert!(app.input_region_state().hud_visible());

    // Releasing BTN_LEFT outside the HUD collapses it back to the corner pill.
    app.hud_pointer_captured = true;
    app.release_hud_pointer_capture(200.0, 90.0);
    assert!(!app.hud_pointer_captured);
    assert!(!app.input_region_state().hud_visible());
  }

  #[test]
  fn overlay_press_routing_ignores_area_below_hud_strip() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    let (sw, sh) = (app.logical_size.0 as i32, app.logical_size.1 as i32);
    let _ = app.input_region.on_pointer_enter(200.0, 100.0, sw, sh);
    assert!(app.input_region_state().hud_visible());

    assert!(app.is_pointer_in_hud(200.0, 20.0));
    assert!(!app.is_pointer_in_hud(200.0, f64::from(InputRegionState::HUD_HEIGHT)));
    assert!(!app.is_pointer_in_hud(200.0, 80.0));

    app.input_region.reset_hover();
    assert!(!app.is_pointer_in_hud(200.0, 20.0));
  }

  #[test]
  fn open_setup_window_resets_setup_open_when_xdg_shell_missing() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.set_xdg_shell_available_for_test(false);
    app.needs_redraw = false;

    app.handle_ui_action(UiAction::OpenSetup);
    assert!(!app.is_setup_open());
    assert!(!app.needs_redraw);

    // Even if `--setup` pre-seeded `setup_open = true`, failing `xdg_shell` resets it cleanly.
    app.setup_open = true;
    app.open_setup_window();
    assert!(!app.is_setup_open());
  }

  #[test]
  fn debounced_config_save_defers_during_drags_and_flushes_on_deadline_close_and_quit() {
    struct TempConfigGuard(PathBuf);
    impl Drop for TempConfigGuard {
      fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
      }
    }

    let unique = format!(
      "kprompter-test-config-{}-{:?}.toml",
      std::process::id(),
      std::thread::current().id()
    );
    let cfg_path = std::env::temp_dir().join(unique);
    let _guard = TempConfigGuard(cfg_path.clone());
    let _ = std::fs::remove_file(&cfg_path);

    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.set_config_path_for_test(cfg_path.clone());

    // Dragging Setup sliders updates in-memory config and schedules a debounced save without disk I/O.
    let mut cfg1 = app.config().clone();
    cfg1.background_opacity = 0.52;
    app.handle_ui_action(UiAction::UpdateConfig(cfg1));
    assert!(
      !cfg_path.exists(),
      "UpdateConfig must not write synchronously"
    );
    assert!(app.config_dirty);
    let first_deadline = app
      .config_save_after
      .expect("debounced deadline must be scheduled");

    let mut cfg2 = app.config().clone();
    cfg2.background_opacity = 0.61;
    app.handle_ui_action(UiAction::UpdateConfig(cfg2));
    assert!(!cfg_path.exists());
    let second_deadline = app
      .config_save_after
      .expect("debounced deadline must remain armed");
    assert!(second_deadline >= first_deadline);

    // Polling before the deadline does not flush.
    assert!(!app.poll_debounced_config_save(second_deadline - Duration::from_millis(50)));
    assert!(!cfg_path.exists());

    // Polling at/after the deadline flushes the latest config to disk.
    assert!(app.poll_debounced_config_save(second_deadline));
    assert!(!app.config_dirty);
    assert_eq!(app.config_save_after, None);
    let loaded = AppConfig::load_or_default(&cfg_path);
    assert_eq!(loaded.warning, None);
    assert!((loaded.config.background_opacity - 0.61).abs() < 1e-4);

    // CloseSetup flushes immediately before the debounce deadline elapses.
    app.handle_ui_action(UiAction::OpenSetup);
    let mut cfg3 = app.config().clone();
    cfg3.font.base_size_px = 46.0;
    app.handle_ui_action(UiAction::UpdateConfig(cfg3));
    assert!(app.config_dirty);
    assert!(app.config_save_after.is_some());
    app.handle_ui_action(UiAction::CloseSetup);
    assert!(!app.config_dirty);
    assert_eq!(app.config_save_after, None);
    let loaded_close = AppConfig::load_or_default(&cfg_path);
    assert!((loaded_close.config.font.base_size_px - 46.0).abs() < 1e-4);

    // Quit flushes immediately as well.
    let mut cfg4 = app.config().clone();
    cfg4.reading_line_ratio = 0.35;
    app.handle_ui_action(UiAction::UpdateConfig(cfg4));
    assert!(app.config_dirty);
    app.handle_ui_action(UiAction::Quit);
    assert!(!app.config_dirty);
    assert_eq!(app.config_save_after, None);
    let loaded_quit = AppConfig::load_or_default(&cfg_path);
    assert!((loaded_quit.config.reading_line_ratio - 0.35).abs() < 1e-4);
  }

  #[test]
  fn switching_to_voice_sync_when_models_missing_falls_back_cleanly_with_actionable_status() {
    use crate::config::SpeechLanguage;
    use crate::playback::PlaybackMode;

    let unique = format!(
      "kprompter-test-empty-models-{}-{:?}",
      std::process::id(),
      std::thread::current().id()
    );
    let empty_models = std::env::temp_dir().join(unique);
    let _ = std::fs::remove_dir_all(&empty_models);

    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.set_models_dir_for_test(empty_models.clone());

    app.handle_ui_action(UiAction::SetPlaybackMode(PlaybackMode::VoiceSync));
    assert_eq!(app.playback().mode(), PlaybackMode::ManualWpm);
    assert!(app.speech_worker.is_none());
    let status = app
      .status_message()
      .expect("missing models must populate actionable status_message");
    assert!(
      status.contains("Download") || status.contains("not installed"),
      "expected actionable status message, got: {status}"
    );
    assert!(
      app.voice_status().is_some(),
      "voice_status banner must be set for Setup UI"
    );

    // `--voice` CLI startup override also falls back cleanly without panicking.
    let mut voice_cli_app = WaylandApp::new_for_test(AppConfig::default());
    voice_cli_app.set_models_dir_for_test(empty_models.clone());
    voice_cli_app.apply_voice_startup_flag(true);
    assert_eq!(voice_cli_app.playback().mode(), PlaybackMode::ManualWpm);
    assert!(voice_cli_app.status_message().is_some());

    // ToggleMicMute flips config.audio.muted and atomic flag.
    assert!(!app.config().audio.muted);
    app.handle_ui_action(UiAction::ToggleMicMute);
    assert!(app.config().audio.muted);
    assert!(app.mic_muted.load(std::sync::atomic::Ordering::Relaxed));

    // Changing speech.language re-parses active script with language-aware spoken variants.
    app.load_script_text("Son 15 cosas.".to_string(), None);
    let mut es_cfg = app.config().clone();
    es_cfg.speech.language = SpeechLanguage::Spanish;
    app.handle_ui_action(UiAction::UpdateConfig(es_cfg));
    assert_eq!(app.config().speech.language, SpeechLanguage::Spanish);
    let num_tok = app
      .script_doc
      .tokens
      .iter()
      .find(|t| t.raw_text == "15")
      .expect("numeric token must exist");
    assert!(
      num_tok.spoken_variants.iter().any(|v| v == "quince"),
      "expected Spanish variant 'quince', got {:?}",
      num_tok.spoken_variants
    );

    let _ = std::fs::remove_dir_all(&empty_models);
  }

  #[test]
  fn voice_sync_epoch_and_command_ack_preserve_subline_scroll_and_mute_resets_worker() {
    if !crate::render::overlay::test_fonts_available() {
      eprintln!("skipping: no system fonts available");
      return;
    }
    use std::sync::atomic::AtomicUsize;

    use crate::audio::{create_audio_ring, push_samples_nonblocking};
    use crate::playback::PlaybackMode;
    use crate::speech::{CursorState, SpeechWorkerHandle, StreamingAsrBackend, VadBackend};

    struct AlwaysSpeakingVad;
    impl VadBackend for AlwaysSpeakingVad {
      fn accept_chunk(&mut self, _pcm_16k: &[f32]) -> bool {
        true
      }
      fn reset(&mut self) {}
    }

    struct EchoAsr(Option<String>);
    impl StreamingAsrBackend for EchoAsr {
      fn accept_waveform(&mut self, _sample_rate: i32, _samples: &[f32]) {}
      fn poll_partial_text(&mut self) -> Option<String> {
        self.0.take()
      }
      fn reset(&mut self) {}
    }

    let initial = "# Section One\n\nAlpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima.\n\nSecond paragraph with anchor word and more spoken tokens trailing out.\n";
    let (mut app, _, baseline_scroll) = setup_scrolled_app_with_script(initial, true);
    app.playback.set_mode(PlaybackMode::VoiceSync);
    app.playback.toggle_play_pause();
    assert_eq!(app.playback.state(), PlaybackState::Playing);

    let tok = app.playback.current_token_idx();
    let reading_line_y = app.reading_line_y();
    // Apply an aligned cursor at epoch 0 so target_y settles on tok.y_top - reading_line_y.
    app.shared_cursor.publish_with_epoch(
      CursorState {
        target_word_index: tok,
        speaking_rate_wpm: 160.0,
        is_speaking: true,
        confidence: 0.9,
        timestamp_ms: 500,
      },
      app.speech_epoch,
    );
    app.poll_and_tick_playback(0.016);
    assert!(app.playback.is_voice_speaking());

    // Sub-line manual wheel scroll (+6 px on the same token) clears speaking and bumps speech_epoch.
    app.playback.manual_scroll_delta(
      6.0,
      &app.script_doc.tokens,
      reading_line_y,
      app.content_height,
    );
    let scrolled_tok = app.playback.current_token_idx();
    let expected_subline_y = (app.script_doc.tokens[tok].y_top - reading_line_y).max(0.0) + 6.0;
    app.notify_speech_manual_jump(scrolled_tok);
    let jump_epoch = app.speech_epoch;
    assert!(jump_epoch >= 1);
    assert!(!app.playback.is_voice_speaking());

    // Stale pre-jump snapshot (epoch 0) must be discarded.
    app.shared_cursor.publish_with_epoch(
      CursorState {
        target_word_index: 1,
        speaking_rate_wpm: 160.0,
        is_speaking: true,
        confidence: 0.9,
        timestamp_ms: 600,
      },
      0,
    );
    app.poll_and_tick_playback(0.016);
    assert!(!app.playback.is_voice_speaking());
    assert_eq!(app.playback.current_token_idx(), scrolled_tok);

    // Command-ack idle snapshot at jump_epoch must NOT snap the +6 px manual scroll back to y_top.
    app.shared_cursor.publish_ack_with_epoch(
      CursorState {
        target_word_index: scrolled_tok,
        speaking_rate_wpm: 160.0,
        is_speaking: false,
        confidence: 0.0,
        timestamp_ms: 650,
      },
      jump_epoch,
    );
    for _ in 0..120 {
      app.poll_and_tick_playback(1.0 / 60.0);
    }
    assert!(
      (app.playback.scroll_y() - expected_subline_y).abs() < 0.75,
      "command ack snapped sub-line scroll {} away from expected {expected_subline_y} (baseline {baseline_scroll})",
      app.playback.scroll_y()
    );

    // Genuine speech snapshot at jump_epoch activates voice speaking cleanly.
    let (mut prod, cons) = create_audio_ring(16_000);
    let _vad_chunks = Arc::new(AtomicUsize::new(0));
    let worker = SpeechWorkerHandle::spawn_with_backends(
      cons,
      Box::new(AlwaysSpeakingVad),
      Box::new(EchoAsr(Some("anchor".to_string()))),
      app.script_doc.clone(),
      scrolled_tok,
      Arc::clone(&app.shared_cursor),
    );
    app.speech_worker = Some(worker);
    app.notify_speech_manual_jump(scrolled_tok);
    let active_epoch = app.speech_epoch;

    // Wait for ManualJump ack first, then feed speaking audio so worker publishes is_speaking=true.
    let mut acked = false;
    for _ in 0..100 {
      let (_, _, ep, ack) = app.shared_cursor.load_snapshot();
      if ep == active_epoch && ack {
        acked = true;
        break;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
    assert!(acked);
    assert_eq!(push_samples_nonblocking(&mut prod, &[0.2_f32; 480]), 480);

    let mut worker_spoke = false;
    for _ in 0..100 {
      let (st, _, ep, ack) = app.shared_cursor.load_snapshot();
      if ep == active_epoch && !ack && st.is_speaking {
        worker_spoke = true;
        break;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
    assert!(worker_spoke);
    app.poll_and_tick_playback(0.016);
    assert!(app.effective_voice_speaking());

    // Muting mid-utterance clears playback speaking AND sends ManualJump so SharedCursorState drops to false.
    app.handle_ui_action(UiAction::ToggleMicMute);
    assert!(!app.playback.is_voice_speaking());
    assert!(!app.effective_voice_speaking());
    let mute_epoch = app.speech_epoch;
    let mut dropped = false;
    for _ in 0..100 {
      let (st, _, ep, _) = app.shared_cursor.load_snapshot();
      if ep == mute_epoch && !st.is_speaking {
        dropped = true;
        break;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
      dropped,
      "muting must reset worker and drop SharedCursorState.is_speaking"
    );
    app.speech_worker = None;
  }

  #[test]
  fn mic_mute_and_pause_gate_overlay_footer_hud_and_pause_worker() {
    use std::sync::atomic::AtomicUsize;

    use crate::audio::{create_audio_ring, push_samples_nonblocking};
    use crate::playback::PlaybackMode;
    use crate::render::overlay::format_overlay_footer_status;
    use crate::speech::{CursorState, SpeechWorkerHandle, StreamingAsrBackend, VadBackend};

    struct CountingVad(Arc<AtomicUsize>);
    impl VadBackend for CountingVad {
      fn accept_chunk(&mut self, _pcm_16k: &[f32]) -> bool {
        self.0.fetch_add(1, Ordering::Relaxed);
        true
      }
      fn reset(&mut self) {}
    }

    struct CountingAsr(Arc<AtomicUsize>);
    impl StreamingAsrBackend for CountingAsr {
      fn accept_waveform(&mut self, _sample_rate: i32, _samples: &[f32]) {
        self.0.fetch_add(1, Ordering::Relaxed);
      }
      fn poll_partial_text(&mut self) -> Option<String> {
        None
      }
      fn reset(&mut self) {}
    }

    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.load_script_text("One two three four.".to_string(), None);
    let (mut prod, cons) = create_audio_ring(16_000);
    let vad_calls = Arc::new(AtomicUsize::new(0));
    let asr_calls = Arc::new(AtomicUsize::new(0));
    app.speech_worker = Some(SpeechWorkerHandle::spawn_with_backends(
      cons,
      Box::new(CountingVad(Arc::clone(&vad_calls))),
      Box::new(CountingAsr(Arc::clone(&asr_calls))),
      app.script_doc.clone(),
      0,
      Arc::clone(&app.shared_cursor),
    ));

    app.playback.set_mode(PlaybackMode::VoiceSync);
    app.playback.toggle_play_pause();
    app.sync_speech_worker_paused();
    app.shared_cursor.publish_with_epoch(
      CursorState {
        target_word_index: 1,
        speaking_rate_wpm: 150.0,
        is_speaking: true,
        confidence: 0.9,
        timestamp_ms: 100,
      },
      app.speech_epoch,
    );
    app.poll_and_tick_playback(0.016);
    assert!(app.effective_voice_speaking());
    let live_params = app.build_overlay_frame_params(0.0);
    assert!(live_params.voice_speaking);
    assert!(app.build_hud_snapshot().voice_speaking);
    assert!(format_overlay_footer_status(&live_params).starts_with("Voice (Live)"));

    // Setup mute (UpdateConfig) clears voice_speaking immediately and formats Voice (Muted).
    let mut muted_cfg = app.config().clone();
    muted_cfg.audio.muted = true;
    app.handle_ui_action(UiAction::UpdateConfig(muted_cfg));
    assert!(!app.effective_voice_speaking());
    let muted_params = app.build_overlay_frame_params(0.0);
    assert!(!muted_params.voice_speaking);
    assert!(!app.build_hud_snapshot().voice_speaking);
    assert!(format_overlay_footer_status(&muted_params).starts_with("Voice (Muted)"));

    // Unmute, re-activate speaking, then pause via TogglePlayPause: worker pauses ASR while draining.
    let mut unmuted_cfg = app.config().clone();
    unmuted_cfg.audio.muted = false;
    app.handle_ui_action(UiAction::UpdateConfig(unmuted_cfg));
    app.shared_cursor.publish_with_epoch(
      CursorState {
        target_word_index: 2,
        speaking_rate_wpm: 150.0,
        is_speaking: true,
        confidence: 0.9,
        timestamp_ms: 200,
      },
      app.speech_epoch,
    );
    app.poll_and_tick_playback(0.016);
    assert!(app.effective_voice_speaking());

    app.handle_ui_action(UiAction::TogglePlayPause);
    assert_eq!(app.playback.state(), PlaybackState::Paused);
    assert!(!app.effective_voice_speaking());
    let paused_params = app.build_overlay_frame_params(0.0);
    assert!(!paused_params.voice_speaking);
    assert!(format_overlay_footer_status(&paused_params).starts_with("Voice (Paused)"));

    let mut pause_acked = false;
    for _ in 0..100 {
      let (st, _, _, ack) = app.shared_cursor.load_snapshot();
      if ack && !st.is_speaking {
        pause_acked = true;
        break;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
    assert!(pause_acked);

    let vad_before = vad_calls.load(Ordering::Relaxed);
    let asr_before = asr_calls.load(Ordering::Relaxed);
    assert_eq!(push_samples_nonblocking(&mut prod, &[0.2_f32; 480]), 480);
    std::thread::sleep(Duration::from_millis(35));
    assert_eq!(vad_calls.load(Ordering::Relaxed), vad_before);
    assert_eq!(asr_calls.load(Ordering::Relaxed), asr_before);

    // Resuming Playing unpauses worker so post-resume audio feeds VAD/ASR again.
    app.handle_ui_action(UiAction::TogglePlayPause);
    assert_eq!(app.playback.state(), PlaybackState::Playing);
    let resume_epoch = app.speech_epoch;
    let mut resume_acked = false;
    for _ in 0..100 {
      let (_, _, ep, ack) = app.shared_cursor.load_snapshot();
      if ep == resume_epoch && ack {
        resume_acked = true;
        break;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
    assert!(resume_acked);

    assert_eq!(push_samples_nonblocking(&mut prod, &[0.2_f32; 480]), 480);
    let mut resumed = false;
    for _ in 0..100 {
      if vad_calls.load(Ordering::Relaxed) > vad_before
        && asr_calls.load(Ordering::Relaxed) > asr_before
      {
        resumed = true;
        break;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
    assert!(resumed);
    app.speech_worker = None;
  }

  #[test]
  fn voice_fallback_opens_setup_when_wayland_active_and_not_already_open() {
    use crate::playback::PlaybackMode;

    let unique = format!(
      "kprompter-test-fallback-setup-{}-{:?}",
      std::process::id(),
      std::thread::current().id()
    );
    let empty_models = std::env::temp_dir().join(unique);
    let _ = std::fs::remove_dir_all(&empty_models);

    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.set_models_dir_for_test(empty_models.clone());
    app.set_open_setup_on_fallback_for_test(true);
    assert!(!app.is_setup_open());

    app.handle_ui_action(UiAction::SetPlaybackMode(PlaybackMode::VoiceSync));
    assert_eq!(app.playback().mode(), PlaybackMode::ManualWpm);
    assert!(app.is_setup_open());
    assert!(app.voice_status().is_some());

    let _ = std::fs::remove_dir_all(&empty_models);
  }

  #[test]
  fn apply_script_edit_persists_status_across_setup_voice_sync() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.set_status_message("Old status".to_string());

    app.handle_ui_action(UiAction::ApplyScriptEdit {
      text: "Updated script without file.".to_string(),
      save_to_disk: true,
    });
    assert_eq!(
      app.status_message(),
      Some("No backing file; applied to active buffer")
    );
    app.sync_setup_voice_state();
    assert_eq!(
      app.status_message(),
      Some("No backing file; applied to active buffer")
    );

    let unique = format!(
      "kprompter-test-edit-{}-{:?}.md",
      std::process::id(),
      std::thread::current().id()
    );
    let path = std::env::temp_dir().join(unique);
    app.script_path = Some(path.clone());
    app.handle_ui_action(UiAction::ApplyScriptEdit {
      text: "Saved script text.".to_string(),
      save_to_disk: true,
    });
    assert_eq!(
      app.status_message(),
      Some(format!("Saved {}", path.display()).as_str())
    );
    assert_eq!(
      std::fs::read_to_string(&path).unwrap(),
      "Saved script text."
    );
    let _ = std::fs::remove_file(&path);
  }

  #[test]
  fn debounced_speech_restart_defers_slider_drags_and_flushes_on_deadline_or_close() {
    use crate::playback::PlaybackMode;

    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.playback.set_mode(PlaybackMode::VoiceSync);

    let mut cfg1 = app.config().clone();
    cfg1.speech.vad_silence_ms = 600;
    app.handle_ui_action(UiAction::UpdateConfig(cfg1));
    let d1 = app
      .speech_restart_after
      .expect("slider drag must schedule debounced speech restart");
    assert!(!app.poll_debounced_speech_restart(d1 - Duration::from_millis(20)));
    assert_eq!(app.playback().mode(), PlaybackMode::VoiceSync);

    let mut cfg2 = app.config().clone();
    cfg2.speech.asr_threads = 2;
    app.handle_ui_action(UiAction::UpdateConfig(cfg2));
    let d2 = app
      .speech_restart_after
      .expect("second engine edit must keep restart debounced");
    assert!(d2 >= d1);

    // Unrelated visual config edit must not cancel armed speech restart.
    let mut cfg3 = app.config().clone();
    cfg3.background_opacity = 0.72;
    app.handle_ui_action(UiAction::UpdateConfig(cfg3));
    assert!(app.speech_restart_after.is_some());

    // Flushing at deadline runs restart (and falls back cleanly when models/audio unavailable).
    assert!(app.poll_debounced_speech_restart(d2));
    assert_eq!(app.speech_restart_after, None);
    assert_eq!(app.playback().mode(), PlaybackMode::ManualWpm);

    // CloseSetup flushes pending speech restart immediately.
    app.playback.set_mode(PlaybackMode::VoiceSync);
    app.handle_ui_action(UiAction::OpenSetup);
    let mut cfg4 = app.config().clone();
    cfg4.speech.hotwords_enabled = false;
    app.handle_ui_action(UiAction::UpdateConfig(cfg4));
    assert!(app.speech_restart_after.is_some());
    app.handle_ui_action(UiAction::CloseSetup);
    assert_eq!(app.speech_restart_after, None);
    assert_eq!(app.playback().mode(), PlaybackMode::ManualWpm);
  }

  #[test]
  fn download_queue_does_not_pop_when_wayland_runtime_is_absent() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.handle_ui_action(UiAction::DownloadModel("silero-vad".to_string()));
    assert!(app.active_download.is_none());
    assert_eq!(
      app.download_queue.iter().cloned().collect::<Vec<_>>(),
      vec!["silero-vad".to_string()]
    );
  }

  #[test]
  fn post_dispatch_layer_closed_expired_stops_webcam_and_clears_slot() {
    let rgba = vec![96u8; 16 * 16 * 4];

    // Kept alive by tray: stops PipeWire capture & frees buffers while preserving configured mode.
    let mut tray_cfg = AppConfig::default();
    tray_cfg.webcam.mode = WebcamMode::Pip;
    let mut tray_app = WaylandApp::new_for_test(tray_cfg);
    tray_app.set_has_tray_for_test(true);
    assert!(tray_app.video_frame_slot.write_rgba(16, 16, &rgba, 16 * 4));
    tray_app.video_capture = Some(VideoCaptureHandle::new_inert_for_test(Arc::clone(
      &tray_app.video_frame_slot,
    )));
    tray_app.last_video_seq = tray_app.video_frame_slot.latest_seq();
    tray_app.test_closed_resolution = Some(ClosedResolution::Expired);

    tray_app.post_dispatch();
    assert!(!tray_app.is_overlay_visible());
    assert!(!tray_app.should_exit());
    assert!(tray_app.video_capture.is_none());
    assert!(!tray_app.webcam_start_in_flight);
    assert_eq!(tray_app.last_video_seq, 0);
    assert_eq!(tray_app.video_frame_slot.latest_seq(), 0);
    assert_eq!(tray_app.video_frame_slot.backing_capacity_bytes(), 0);
    assert_eq!(tray_app.config().webcam.mode, WebcamMode::Pip);
    assert!(!tray_app.app_status_snapshot().overlay_visible);

    // Kept alive by Setup window while portal start is in flight: cancels start & clears banner.
    let mut setup_cfg = AppConfig::default();
    setup_cfg.webcam.mode = WebcamMode::Underlay;
    let mut setup_app = WaylandApp::new_for_test(setup_cfg);
    setup_app.setup_open = true;
    setup_app.webcam_start_in_flight = true;
    setup_app.webcam_status = Some("Starting webcam stream…".to_string());
    setup_app.test_closed_resolution = Some(ClosedResolution::Expired);

    setup_app.post_dispatch();
    assert!(!setup_app.is_overlay_visible());
    assert!(!setup_app.should_exit());
    assert!(!setup_app.webcam_start_in_flight);
    assert_eq!(setup_app.webcam_status(), None);
    assert_eq!(setup_app.video_frame_slot.backing_capacity_bytes(), 0);

    // No tray and no Setup window: exits and immediately drops capture & staging buffers.
    let mut exit_cfg = AppConfig::default();
    exit_cfg.webcam.mode = WebcamMode::Pip;
    let mut exit_app = WaylandApp::new_for_test(exit_cfg);
    assert!(exit_app.video_frame_slot.write_rgba(16, 16, &rgba, 16 * 4));
    exit_app.video_capture = Some(VideoCaptureHandle::new_inert_for_test(Arc::clone(
      &exit_app.video_frame_slot,
    )));
    exit_app.test_closed_resolution = Some(ClosedResolution::Expired);

    exit_app.post_dispatch();
    assert!(!exit_app.is_overlay_visible());
    assert!(exit_app.should_exit());
    assert!(exit_app.video_capture.is_none());
    assert_eq!(exit_app.video_frame_slot.latest_seq(), 0);
    assert_eq!(exit_app.video_frame_slot.backing_capacity_bytes(), 0);
    assert!(!exit_app.app_status_snapshot().overlay_visible);
  }

  #[test]
  fn webcam_start_result_discarded_for_current_generation_clears_in_flight_flag() {
    let rgba = vec![64u8; 16 * 16 * 4];

    // 1. Current generation discarded because overlay became hidden: must clear in-flight flag.
    let mut cfg = AppConfig::default();
    cfg.webcam.mode = WebcamMode::Pip;
    let mut app = WaylandApp::new_for_test(cfg);
    app.webcam_start_generation = 1;
    app.webcam_start_in_flight = true;
    app.webcam_status = Some("Starting webcam stream…".to_string());
    app.overlay_visible = false;

    let discarded_slot = Arc::new(VideoFrameSlot::new());
    assert!(discarded_slot.write_rgba(16, 16, &rgba, 16 * 4));
    let discarded_handle = VideoCaptureHandle::new_inert_for_test(Arc::clone(&discarded_slot));
    app.handle_ui_async_event(UiAsyncEvent::WebcamStartResult {
      generation: 1,
      slot: Arc::clone(&discarded_slot),
      result: Ok(discarded_handle),
    });

    assert!(!app.webcam_start_in_flight);
    assert!(app.video_capture.is_none());
    assert_eq!(app.webcam_status(), None);
    assert_eq!(discarded_slot.backing_capacity_bytes(), 0);

    // Subsequent webcam mode change must not be blocked by a stuck in-flight flag.
    app.overlay_visible = true;
    app.set_webcam_remote_override(Some("kprompter-nonexistent-pipewire-remote".to_string()));
    app.handle_ui_action(UiAction::SetWebcamMode(WebcamMode::Underlay));
    assert_eq!(app.config().webcam.mode, WebcamMode::Off);
    assert!(
      app
        .webcam_status()
        .is_some_and(|s| s.contains("Webcam unavailable"))
    );

    // 2. Current generation discarded because mode is Off: clears in-flight even on Err.
    let mut off_app = WaylandApp::new_for_test(AppConfig::default());
    off_app.webcam_start_generation = 3;
    off_app.webcam_start_in_flight = true;
    off_app.webcam_status = Some("Starting webcam stream…".to_string());
    off_app.handle_ui_async_event(UiAsyncEvent::WebcamStartResult {
      generation: 3,
      slot: Arc::new(VideoFrameSlot::new()),
      result: Err(crate::video::VideoError::PortalUnavailable(
        "cancelled".to_string(),
      )),
    });
    assert!(!off_app.webcam_start_in_flight);
    assert_eq!(off_app.webcam_status(), None);
    assert_eq!(off_app.config().webcam.mode, WebcamMode::Off);

    // 3. Stale older generation must NOT clear in-flight flag belonging to newer generation.
    let mut gen_cfg = AppConfig::default();
    gen_cfg.webcam.mode = WebcamMode::Pip;
    let mut gen_app = WaylandApp::new_for_test(gen_cfg);
    gen_app.webcam_start_generation = 2;
    gen_app.webcam_start_in_flight = true;
    gen_app.webcam_status = Some("Starting webcam stream…".to_string());
    gen_app.handle_ui_async_event(UiAsyncEvent::WebcamStartResult {
      generation: 1,
      slot: Arc::new(VideoFrameSlot::new()),
      result: Err(crate::video::VideoError::PortalUnavailable(
        "stale".to_string(),
      )),
    });
    assert!(gen_app.webcam_start_in_flight);
    assert_eq!(gen_app.config().webcam.mode, WebcamMode::Pip);
    assert_eq!(gen_app.webcam_status(), Some("Starting webcam stream…"));

    // 4. Successful matching generation clears prior webcam error in status_message, preserving others.
    let mut ok_cfg = AppConfig::default();
    ok_cfg.webcam.mode = WebcamMode::Pip;
    let mut ok_app = WaylandApp::new_for_test(ok_cfg);
    ok_app.webcam_start_generation = 1;
    ok_app.webcam_start_in_flight = true;
    ok_app.set_status_message("Webcam unavailable (timeout). Switched to Off.".to_string());
    let active_slot = Arc::new(VideoFrameSlot::new());
    let active_handle = VideoCaptureHandle::new_inert_for_test(Arc::clone(&active_slot));
    ok_app.handle_ui_async_event(UiAsyncEvent::WebcamStartResult {
      generation: 1,
      slot: Arc::clone(&active_slot),
      result: Ok(active_handle),
    });
    assert!(!ok_app.webcam_start_in_flight);
    assert!(ok_app.video_capture.is_some());
    assert_eq!(ok_app.status_message(), None);
    assert_eq!(ok_app.webcam_status(), None);

    // Unrelated status message must remain untouched on webcam start success.
    ok_app.webcam_start_generation = 2;
    ok_app.webcam_start_in_flight = true;
    ok_app.set_status_message("Loaded /tmp/script.md".to_string());
    let active_slot2 = Arc::new(VideoFrameSlot::new());
    let active_handle2 = VideoCaptureHandle::new_inert_for_test(Arc::clone(&active_slot2));
    ok_app.handle_ui_async_event(UiAsyncEvent::WebcamStartResult {
      generation: 2,
      slot: Arc::clone(&active_slot2),
      result: Ok(active_handle2),
    });
    assert_eq!(ok_app.status_message(), Some("Loaded /tmp/script.md"));
  }

  #[test]
  fn global_shortcuts_async_events_transition_status_and_ignore_when_disabled() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    assert!(app.config().shortcuts.enabled);
    assert_eq!(app.shortcuts_status(), None);

    // ConfigureOpened restores Active status and sets dialog-opened status message.
    app.handle_ui_async_event(UiAsyncEvent::GlobalShortcutsEvent(
      GlobalShortcutsEvent::ConfigureOpened,
    ));
    assert_eq!(
      app.shortcuts_status(),
      Some("Active (XDG GlobalShortcuts portal)")
    );
    assert_eq!(
      app.status_message(),
      Some("Opened desktop GlobalShortcuts configuration dialog")
    );

    // ConfigureFailed replaces both shortcuts_status and setup status_message with error reason.
    let err_msg =
      "GlobalShortcuts configuration failed (portal v1): unsupported. Use `kprompter ctl`."
        .to_string();
    app.handle_ui_async_event(UiAsyncEvent::GlobalShortcutsEvent(
      GlobalShortcutsEvent::ConfigureFailed(err_msg.clone()),
    ));
    assert_eq!(app.shortcuts_status(), Some(err_msg.as_str()));
    assert_eq!(app.status_message(), Some(err_msg.as_str()));

    // Inactive clears in-flight "Opening desktop GlobalShortcuts..." status and surfaces Inactive reason.
    app.set_status_message("Opening desktop GlobalShortcuts configuration…".to_string());
    let inactive_reason =
      "Inactive (bind cancelled or unavailable — use `kprompter ctl`)".to_string();
    app.handle_ui_async_event(UiAsyncEvent::GlobalShortcutsEvent(
      GlobalShortcutsEvent::Inactive(inactive_reason.clone()),
    ));
    assert_eq!(app.shortcuts_status(), Some(inactive_reason.as_str()));
    assert_eq!(app.status_message(), None);

    // Inactive preserves unrelated status messages (e.g. Loaded script).
    app.set_status_message("Loaded /tmp/script.md".to_string());
    app.handle_ui_async_event(UiAsyncEvent::GlobalShortcutsEvent(
      GlobalShortcutsEvent::Inactive(inactive_reason.clone()),
    ));
    assert_eq!(app.status_message(), Some("Loaded /tmp/script.md"));

    // ConfigureGlobalShortcuts while inactive surfaces the detailed Inactive explanation.
    app.handle_ui_action(UiAction::ConfigureGlobalShortcuts);
    assert_eq!(app.shortcuts_status(), Some(inactive_reason.as_str()));
    assert_eq!(app.status_message(), Some(inactive_reason.as_str()));

    // Once disabled via UpdateConfig, stale async GlobalShortcutsEvents are ignored.
    let mut disabled_cfg = app.config().clone();
    disabled_cfg.shortcuts.enabled = false;
    app.handle_ui_action(UiAction::UpdateConfig(disabled_cfg));
    assert_eq!(app.shortcuts_status(), Some("Disabled in configuration"));

    app.handle_ui_async_event(UiAsyncEvent::GlobalShortcutsEvent(
      GlobalShortcutsEvent::ConfigureOpened,
    ));
    app.handle_ui_async_event(UiAsyncEvent::GlobalShortcutsEvent(
      GlobalShortcutsEvent::ConfigureFailed("stale error".to_string()),
    ));
    app.handle_ui_async_event(UiAsyncEvent::GlobalShortcutsEvent(
      GlobalShortcutsEvent::Inactive("stale inactive".to_string()),
    ));
    assert_eq!(app.shortcuts_status(), Some("Disabled in configuration"));
  }

  #[test]
  fn set_webcam_mode_off_clears_prior_webcam_status_banner_but_preserves_unrelated_status() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.set_webcam_remote_override(Some("kprompter-nonexistent-pipewire-remote".to_string()));
    app.handle_ui_action(UiAction::SetWebcamMode(WebcamMode::Underlay));
    assert_eq!(app.config().webcam.mode, WebcamMode::Off);
    assert!(
      app
        .webcam_status()
        .is_some_and(|s| s.starts_with("Webcam unavailable"))
    );
    assert!(
      app
        .status_message()
        .is_some_and(|s| s.starts_with("Webcam "))
    );

    // Explicit SetWebcamMode(Off) clears both webcam_status and the "Webcam ..." top banner.
    app.handle_ui_action(UiAction::SetWebcamMode(WebcamMode::Off));
    assert_eq!(app.webcam_status(), None);
    assert_eq!(app.status_message(), None);

    // Unrelated top status banner remains intact when switching webcam Off.
    app.set_status_message("Loaded /tmp/notes.md".to_string());
    app.webcam_status = Some("Webcam paused".to_string());
    app.handle_ui_action(UiAction::SetWebcamMode(WebcamMode::Off));
    assert_eq!(app.webcam_status(), None);
    assert_eq!(app.status_message(), Some("Loaded /tmp/notes.md"));

    // UpdateConfig transitioning Pip -> Off also clears "Webcam ..." status banner cleanly.
    let mut pip_cfg = app.config().clone();
    pip_cfg.webcam.mode = WebcamMode::Pip;
    app.config.webcam.mode = WebcamMode::Pip;
    app.set_status_message("Webcam unavailable (old)".to_string());
    let mut off_cfg = pip_cfg;
    off_cfg.webcam.mode = WebcamMode::Off;
    app.handle_ui_action(UiAction::UpdateConfig(off_cfg));
    assert_eq!(app.webcam_status(), None);
    assert_eq!(app.status_message(), None);
  }

  #[test]
  fn status_banner_auto_dismisses_after_five_seconds_and_text_color_triggers_relayout() {
    let mut app = WaylandApp::new_for_test(AppConfig::default());
    app.needs_relayout = false;

    // Text color change triggers relayout cleanly.
    let mut cfg = app.config().clone();
    cfg.text_color = Some([0xA7, 0xF3, 0xD0]);
    app.handle_ui_action(UiAction::UpdateConfig(cfg));
    assert!(app.needs_relayout);
    assert_eq!(app.config().text_color, Some([0xA7, 0xF3, 0xD0]));

    // Status message stays visible before 5s and clears once the 5s deadline passes.
    app.set_status_message("Voice Sync active".to_string());
    assert_eq!(app.status_message(), Some("Voice Sync active"));
    let deadline = app
      .status_message_expires_at
      .expect("status banner must arm 5s expiry");
    assert!(app.needs_event_timer());

    assert!(!app.poll_status_message_expiry(deadline - Duration::from_millis(50)));
    assert_eq!(app.status_message(), Some("Voice Sync active"));

    assert!(app.poll_status_message_expiry(deadline + Duration::from_millis(1)));
    assert_eq!(app.status_message(), None);
    assert_eq!(app.status_message_expires_at, None);
  }
}
