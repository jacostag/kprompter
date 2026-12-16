use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{
  Arc, Mutex,
  atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use kprompter::config::{AppConfig, ThemePreset, WebcamMode};
use kprompter::playback::{PlaybackController, PlaybackState, ProgressStats};
use kprompter::render::overlay::OverlayFrameParams;
use kprompter::wayland::WaylandApp;
use kprompter::wayland::blur::{KwinBlurState, should_enable_kwin_blur};
use kprompter::wayland::input_region::RectI32;
use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::reexports::client::Connection;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::registry::SimpleGlobal;
use wayland_protocols_plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager;

fn push_wl_string(buf: &mut Vec<u8>, s: &str) {
  let bytes = s.as_bytes();
  let len_with_nul = (bytes.len() + 1) as u32;
  buf.extend_from_slice(&len_with_nul.to_ne_bytes());
  buf.extend_from_slice(bytes);
  buf.push(0);
  while !buf.len().is_multiple_of(4) {
    buf.push(0);
  }
}

fn push_wl_msg(buf: &mut Vec<u8>, object_id: u32, opcode: u16, payload: &[u8]) {
  let size = (8 + payload.len()) as u32;
  let header_hi = (size << 16) | u32::from(opcode);
  buf.extend_from_slice(&object_id.to_ne_bytes());
  buf.extend_from_slice(&header_hi.to_ne_bytes());
  buf.extend_from_slice(payload);
}

fn encode_wl_registry_global(
  registry_id: u32,
  name: u32,
  interface: &str,
  version: u32,
) -> Vec<u8> {
  let mut payload = Vec::new();
  payload.extend_from_slice(&name.to_ne_bytes());
  push_wl_string(&mut payload, interface);
  payload.extend_from_slice(&version.to_ne_bytes());
  let mut msg = Vec::new();
  push_wl_msg(&mut msg, registry_id, 0, &payload);
  msg
}

fn encode_wl_callback_done(callback_id: u32, data: u32) -> Vec<u8> {
  let mut msg = Vec::new();
  push_wl_msg(&mut msg, callback_id, 0, &data.to_ne_bytes());
  msg
}

struct MockWaylandServer {
  received: Arc<Mutex<Vec<u8>>>,
  stop: Arc<AtomicBool>,
  handle: Option<std::thread::JoinHandle<()>>,
}

impl MockWaylandServer {
  fn spawn(mut stream: UnixStream, advertise_blur: bool) -> Self {
    let received = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let recv_clone = Arc::clone(&received);
    let stop_clone = Arc::clone(&stop);

    let handle = std::thread::spawn(move || {
      let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
      let mut buf = Vec::new();
      let mut tmp = [0u8; 512];
      let mut registry_id = None;
      let mut sync_responded = false;
      let mut offset = 0usize;

      while !stop_clone.load(Ordering::Relaxed) {
        match stream.read(&mut tmp) {
          Ok(0) => break,
          Ok(n) => {
            buf.extend_from_slice(&tmp[..n]);
            recv_clone.lock().unwrap().extend_from_slice(&tmp[..n]);

            while !sync_responded && buf.len() >= offset + 8 {
              let obj = u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap());
              let word1 = u32::from_ne_bytes(buf[offset + 4..offset + 8].try_into().unwrap());
              let size = (word1 >> 16) as usize;
              let opcode = (word1 & 0xffff) as u16;
              if size < 8 || buf.len() < offset + size {
                break;
              }
              if obj == 1 && opcode == 1 && size >= 12 {
                // wl_display::get_registry(new_id)
                registry_id = Some(u32::from_ne_bytes(
                  buf[offset + 8..offset + 12].try_into().unwrap(),
                ));
              } else if obj == 1 && opcode == 0 && size >= 12 {
                // wl_display::sync(new_id)
                let cb_id = u32::from_ne_bytes(buf[offset + 8..offset + 12].try_into().unwrap());
                let reg_id = registry_id.unwrap_or(2);
                let mut reply = Vec::new();
                reply.extend_from_slice(&encode_wl_registry_global(reg_id, 1, "wl_compositor", 4));
                if advertise_blur {
                  reply.extend_from_slice(&encode_wl_registry_global(
                    reg_id,
                    2,
                    "org_kde_kwin_blur_manager",
                    1,
                  ));
                }
                reply.extend_from_slice(&encode_wl_callback_done(cb_id, 0));
                let _ = stream.write_all(&reply);
                let _ = stream.flush();
                sync_responded = true;
              }
              offset += size;
            }
          }
          Err(err)
            if err.kind() == std::io::ErrorKind::WouldBlock
              || err.kind() == std::io::ErrorKind::TimedOut => {}
          Err(_) => break,
        }
      }
    });

    Self {
      received,
      stop,
      handle: Some(handle),
    }
  }

  fn received_len(&self) -> usize {
    self.received.lock().unwrap().len()
  }
}

impl Drop for MockWaylandServer {
  fn drop(&mut self) {
    self.stop.store(true, Ordering::Relaxed);
    if let Some(handle) = self.handle.take() {
      let _ = handle.join();
    }
  }
}

#[test]
fn kwin_blur_policy_guards_themes_opacity_underlay_and_toggle() {
  // Enabled only when frosted_blur == true, translucent theme, opacity < 0.99, and not Underlay.
  assert!(should_enable_kwin_blur(
    true,
    ThemePreset::DarkTranslucent,
    0.78,
    WebcamMode::Off
  ));
  assert!(should_enable_kwin_blur(
    true,
    ThemePreset::Light,
    0.85,
    WebcamMode::Pip
  ));
  assert!(should_enable_kwin_blur(
    true,
    ThemePreset::DarkTranslucent,
    0.0,
    WebcamMode::Off
  ));
  assert!(should_enable_kwin_blur(
    true,
    ThemePreset::Light,
    0.989,
    WebcamMode::Off
  ));

  // Disabled when frosted_blur == false.
  assert!(!should_enable_kwin_blur(
    false,
    ThemePreset::DarkTranslucent,
    0.78,
    WebcamMode::Off
  ));
  assert!(!should_enable_kwin_blur(
    false,
    ThemePreset::Light,
    0.5,
    WebcamMode::Pip
  ));

  // Disabled for Chroma themes.
  assert!(!should_enable_kwin_blur(
    true,
    ThemePreset::ChromaGreen,
    0.78,
    WebcamMode::Off
  ));
  assert!(!should_enable_kwin_blur(
    true,
    ThemePreset::ChromaBlue,
    0.78,
    WebcamMode::Pip
  ));

  // Disabled when opacity >= 0.99 or non-finite.
  assert!(!should_enable_kwin_blur(
    true,
    ThemePreset::DarkTranslucent,
    0.99,
    WebcamMode::Off
  ));
  assert!(!should_enable_kwin_blur(
    true,
    ThemePreset::Light,
    1.0,
    WebcamMode::Off
  ));
  assert!(!should_enable_kwin_blur(
    true,
    ThemePreset::DarkTranslucent,
    f32::NAN,
    WebcamMode::Off
  ));

  // Disabled in WebcamMode::Underlay.
  assert!(!should_enable_kwin_blur(
    true,
    ThemePreset::DarkTranslucent,
    0.78,
    WebcamMode::Underlay
  ));
  assert!(!should_enable_kwin_blur(
    true,
    ThemePreset::Light,
    0.65,
    WebcamMode::Underlay
  ));
}

#[test]
fn kwin_blur_state_is_safe_noop_without_manager_and_tracks_active_with_manager() {
  // Part A: Non-KWin compositor (manager = None)
  let (client_sock, server_sock) = UnixStream::pair().expect("unix stream pair");
  let _server = MockWaylandServer::spawn(server_sock, false);
  let conn = Connection::from_socket(client_sock).expect("wayland connection from socket");
  let (globals, event_queue) =
    registry_queue_init::<WaylandApp>(&conn).expect("registry_queue_init");
  let qh = event_queue.handle();
  let compositor = CompositorState::bind(&globals, &qh).expect("bind wl_compositor");
  let blur_mgr = SimpleGlobal::<OrgKdeKwinBlurManager, 1>::bind(&globals, &qh).ok();
  assert!(blur_mgr.is_none());

  let surface = compositor.create_surface(&qh);
  let mut state = KwinBlurState::default();
  assert!(!state.is_active());

  state.sync(None, &compositor, &surface, &qh, true, (780, 260));
  assert!(!state.is_active());
  state.sync(None, &compositor, &surface, &qh, false, (780, 260));
  assert!(!state.is_active());
  state.unset(None, &surface);
  assert!(!state.is_active());
  drop(_server);

  // Part B: KWin compositor (manager = Some) with dedup & teardown
  let (client_sock, server_sock) = UnixStream::pair().expect("unix stream pair");
  let server = MockWaylandServer::spawn(server_sock, true);
  let conn = Connection::from_socket(client_sock).expect("wayland connection from socket");
  let (globals, event_queue) =
    registry_queue_init::<WaylandApp>(&conn).expect("registry_queue_init");
  let qh = event_queue.handle();
  let compositor = CompositorState::bind(&globals, &qh).expect("bind wl_compositor");
  let blur_global = SimpleGlobal::<OrgKdeKwinBlurManager, 1>::bind(&globals, &qh)
    .expect("org_kde_kwin_blur_manager advertised");
  let mgr = blur_global.get().expect("bound blur manager");
  let surface = compositor.create_surface(&qh);
  let _ = conn.flush();
  std::thread::sleep(Duration::from_millis(40));

  let mut state = KwinBlurState::default();
  assert!(!state.is_active());

  // Enabling sends blur creation + region + commit + surface commit.
  let before_enable = server.received_len();
  state.sync(Some(mgr), &compositor, &surface, &qh, true, (780, 260));
  let _ = conn.flush();
  std::thread::sleep(Duration::from_millis(40));
  let after_enable = server.received_len();
  assert!(state.is_active());
  assert!(
    after_enable > before_enable,
    "enabling KWin blur must emit Wayland requests"
  );

  // Redundant sync with identical (enabled, logical_size) emits zero requests.
  state.sync(Some(mgr), &compositor, &surface, &qh, true, (780, 260));
  let _ = conn.flush();
  std::thread::sleep(Duration::from_millis(40));
  assert_eq!(
    server.received_len(),
    after_enable,
    "unchanged (enabled, logical_size) must not emit redundant Wayland requests"
  );
  assert!(state.is_active());

  // Resize updates blur region.
  state.sync(Some(mgr), &compositor, &surface, &qh, true, (920, 320));
  let _ = conn.flush();
  std::thread::sleep(Duration::from_millis(40));
  let after_resize = server.received_len();
  assert!(state.is_active());
  assert!(
    after_resize > after_enable,
    "resizing must update the KWin blur region"
  );

  // Disabling unsets and clears active state.
  state.sync(Some(mgr), &compositor, &surface, &qh, false, (920, 320));
  let _ = conn.flush();
  std::thread::sleep(Duration::from_millis(40));
  let after_disable = server.received_len();
  assert!(!state.is_active());
  assert!(after_disable > after_resize);

  // Re-enable then explicit unset before surface destruction.
  state.sync(Some(mgr), &compositor, &surface, &qh, true, (920, 320));
  assert!(state.is_active());
  state.unset(Some(mgr), &surface);
  assert!(!state.is_active());
}

#[test]
fn beam_splitter_mirror_flags_propagate_without_affecting_reading_line_or_scroll_bounds() {
  let tokens = kprompter::script::parse_markdown(
    "# Heading\n\nParagraph one with enough words to wrap cleanly.\n\nParagraph two continues down the teleprompter script.\n",
    false,
  )
  .tokens;
  let content_height = 600.0;
  let scroll_y = 142.5;
  let pill = RectI32 {
    x: 746,
    y: 6,
    width: 28,
    height: 20,
  };

  let mut baseline_playback = PlaybackController::new(140, false, 0);
  baseline_playback.manual_scroll_delta(scroll_y, &tokens, 88.4, content_height);
  let baseline_scroll = baseline_playback.scroll_y();
  baseline_playback.manual_scroll_delta(10_000.0, &tokens, 88.4, content_height);
  baseline_playback.tick(1.0, &tokens, 88.4, content_height);
  let baseline_max_scroll = baseline_playback.scroll_y();

  for (mirror_h, mirror_v) in [(false, false), (true, false), (false, true), (true, true)] {
    let cfg = AppConfig {
      reading_line_ratio: 0.34,
      mirror_horizontal: mirror_h,
      mirror_vertical: mirror_v,
      ..AppConfig::default()
    };

    let params = OverlayFrameParams::from_config(
      &cfg,
      1.25,
      scroll_y,
      PlaybackState::Playing,
      ProgressStats {
        fraction: 0.4,
        remaining_seconds: 12,
        current_word_idx: 5,
        total_spoken_words: 15,
      },
      true,
      false,
      pill,
    );

    assert_eq!(params.mirror_horizontal, mirror_h);
    assert_eq!(params.mirror_vertical, mirror_v);
    assert!((params.reading_line_ratio - 0.34).abs() < 1e-6);
    assert!((params.scroll_y - scroll_y).abs() < 1e-6);

    // Verify scroll clamping / bounds remain identical regardless of mirror flags.
    let mut pb = PlaybackController::new(cfg.playback.manual_wpm, false, 0);
    pb.manual_scroll_delta(scroll_y, &tokens, 88.4, content_height);
    assert!((pb.scroll_y() - baseline_scroll).abs() < 1e-6);
    pb.manual_scroll_delta(10_000.0, &tokens, 88.4, content_height);
    pb.tick(1.0, &tokens, 88.4, content_height);
    assert!((pb.scroll_y() - baseline_max_scroll).abs() < 1e-6);
    assert!(pb.scroll_y() <= content_height);
  }
}
