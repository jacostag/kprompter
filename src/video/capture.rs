use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ashpd::desktop::ResponseError;
use ashpd::desktop::camera::Camera;
use pipewire as pw;
use pw::spa;
use spa::buffer::ChunkFlags;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::format_utils;
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::pod::Pod;
use spa::pod::serialize::PodSerializer;
use spa::utils::result::AsyncSeq;
use spa::utils::{Fraction, Rectangle};

use crate::config::WebcamConfig;

use super::convert::{convert_bgrx_to_rgba, convert_yuyv_to_rgba, decode_mjpeg_to_rgba};
use super::{MAX_DECODED_VIDEO_DIM, VideoDeviceInfo, VideoError, VideoFrameSlot};

const ENUM_TIMEOUT_MS: u64 = 750;
const DEFAULT_PREF_WIDTH: u32 = 1280;
const DEFAULT_PREF_HEIGHT: u32 = 720;
const DEFAULT_PREF_FPS: u32 = 30;
const MAX_VIDEO_DIM: u32 = MAX_DECODED_VIDEO_DIM;
const MAX_VIDEO_FPS: u32 = 1000;

/// Handle controlling an active OBS-safe PipeWire webcam capture thread.
pub struct VideoCaptureHandle {
  slot: Arc<VideoFrameSlot>,
  quit_tx: Option<pw::channel::Sender<()>>,
  thread: Option<JoinHandle<()>>,
}

impl VideoCaptureHandle {
  /// Starts OBS-safe webcam capture using the `xdg-desktop-portal` Camera portal when available,
  /// falling back cleanly to the local PipeWire daemon on minimal compositors without portals.
  pub fn start(cfg: &WebcamConfig, slot: Arc<VideoFrameSlot>) -> Result<Self, VideoError> {
    Self::start_with_remote(cfg, None, slot)
  }

  /// Starts webcam capture against an explicit PipeWire remote name (`None` uses the Camera
  /// portal with automatic PipeWire daemon fallback).
  pub fn start_with_remote(
    cfg: &WebcamConfig,
    remote_name: Option<String>,
    slot: Arc<VideoFrameSlot>,
  ) -> Result<Self, VideoError> {
    let (quit_tx, quit_rx) = pw::channel::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), VideoError>>(1);

    let thread_slot = Arc::clone(&slot);
    let target_node = cfg.source_node.clone();
    let req_width = cfg.width;
    let req_height = cfg.height;
    let req_fps = cfg.fps;

    let thread = thread::Builder::new()
      .name("kprompter-pw-video".to_string())
      .spawn(move || {
        pw::init();
        run_capture_loop(
          remote_name.as_deref(),
          target_node.as_deref(),
          req_width,
          req_height,
          req_fps,
          thread_slot,
          quit_rx,
          ready_tx,
        );
      })
      .map_err(|err| VideoError::ThreadStart(err.to_string()))?;

    match ready_rx.recv() {
      Ok(Ok(())) => Ok(VideoCaptureHandle {
        slot,
        quit_tx: Some(quit_tx),
        thread: Some(thread),
      }),
      Ok(Err(err)) => {
        let _ = thread.join();
        Err(err)
      }
      Err(_) => {
        let _ = thread.join();
        Err(VideoError::ThreadStart(
          "video capture thread exited before reporting readiness".to_string(),
        ))
      }
    }
  }

  /// Enumerates available PipeWire `Video/Source` nodes safely, returning an empty `Vec` if the
  /// PipeWire daemon is unavailable.
  pub fn list_video_sources() -> Vec<VideoDeviceInfo> {
    Self::list_video_sources_for_remote(None)
  }

  /// Enumerates available PipeWire `Video/Source` nodes against an explicit PipeWire remote name,
  /// returning an empty `Vec` if the remote is unavailable.
  pub fn list_video_sources_for_remote(remote: Option<&str>) -> Vec<VideoDeviceInfo> {
    pw::init();

    let Ok(mainloop) = pw::main_loop::MainLoopRc::new(None) else {
      return Vec::new();
    };
    let Ok(context) = pw::context::ContextRc::new(&mainloop, None) else {
      return Vec::new();
    };
    let connect_props = remote.map(|name| {
      pw::properties::properties! {
        *pw::keys::REMOTE_NAME => name
      }
    });
    let Ok(core) = context.connect_rc(connect_props) else {
      return Vec::new();
    };
    let Ok(registry) = core.get_registry_rc() else {
      return Vec::new();
    };

    let done = Rc::new(Cell::new(false));
    let pending_seq: Rc<Cell<Option<AsyncSeq>>> = Rc::new(Cell::new(None));
    let nodes: Rc<RefCell<Vec<(u32, String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let default_source: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let configured_default_source: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let metadata_bindings: Rc<RefCell<Vec<BoundMetadata>>> = Rc::new(RefCell::new(Vec::new()));

    let _core_listener = core
      .add_listener_local()
      .done({
        let done = Rc::clone(&done);
        let pending_seq = Rc::clone(&pending_seq);
        let ml_weak = mainloop.downgrade();
        move |id, seq| {
          if id == pw::core::PW_ID_CORE && pending_seq.get() == Some(seq) {
            done.set(true);
            if let Some(ml) = ml_weak.upgrade() {
              ml.quit();
            }
          }
        }
      })
      .error({
        let done = Rc::clone(&done);
        let ml_weak = mainloop.downgrade();
        move |id, _seq, _res, _msg| {
          if id == pw::core::PW_ID_CORE {
            done.set(true);
            if let Some(ml) = ml_weak.upgrade() {
              ml.quit();
            }
          }
        }
      })
      .register();

    let _reg_listener = registry
      .add_listener_local()
      .global({
        let reg_weak = registry.downgrade();
        let core_weak = core.downgrade();
        let pending_seq = Rc::clone(&pending_seq);
        let nodes = Rc::clone(&nodes);
        let default_source = Rc::clone(&default_source);
        let configured_default_source = Rc::clone(&configured_default_source);
        let metadata_bindings = Rc::clone(&metadata_bindings);

        move |global| {
          if global.type_ == pw::types::ObjectType::Node {
            if let Some(props) = global.props
              && let Some(media_class) = props.get(*pw::keys::MEDIA_CLASS)
              && is_video_source_media_class(media_class)
              && let Some(node_name) = props.get(*pw::keys::NODE_NAME)
              && !node_name.is_empty()
            {
              let description = props
                .get(*pw::keys::NODE_DESCRIPTION)
                .or_else(|| props.get(*pw::keys::NODE_NICK))
                .filter(|s| !s.is_empty())
                .unwrap_or(node_name);
              nodes
                .borrow_mut()
                .push((global.id, node_name.to_string(), description.to_string()));
            }
          } else if global.type_ == pw::types::ObjectType::Metadata
            && let Some(props) = global.props
            && props.get("metadata.name") == Some("default")
            && let Some(registry) = reg_weak.upgrade()
            && let Ok(meta) = registry.bind::<pw::metadata::Metadata, _>(global)
          {
            let default_source = Rc::clone(&default_source);
            let configured_default_source = Rc::clone(&configured_default_source);
            let listener = meta
              .add_listener_local()
              .property(move |subject, key, _type, value| {
                if subject == 0 {
                  if key == Some("default.video.source") {
                    *default_source.borrow_mut() = value.and_then(parse_metadata_node_name);
                  } else if key == Some("default.configured.video.source") {
                    *configured_default_source.borrow_mut() =
                      value.and_then(parse_metadata_node_name);
                  }
                }
                0
              })
              .register();

            metadata_bindings.borrow_mut().push(BoundMetadata {
              _listener: listener,
              _proxy: meta,
            });

            if let Some(core) = core_weak.upgrade()
              && let Ok(new_seq) = core.sync(0)
            {
              pending_seq.set(Some(new_seq));
            }
          }
        }
      })
      .global_remove({
        let nodes = Rc::clone(&nodes);
        move |id| {
          nodes.borrow_mut().retain(|(gid, ..)| *gid != id);
        }
      })
      .register();

    let Ok(initial_seq) = core.sync(0) else {
      return Vec::new();
    };
    pending_seq.set(Some(initial_seq));

    let _timer = mainloop.loop_().add_timer({
      let done = Rc::clone(&done);
      let ml_weak = mainloop.downgrade();
      move |_| {
        done.set(true);
        if let Some(ml) = ml_weak.upgrade() {
          ml.quit();
        }
      }
    });
    let _ = _timer.update_timer(Some(Duration::from_millis(ENUM_TIMEOUT_MS)), None);

    while !done.get() {
      mainloop.run();
    }

    drop(_timer);
    drop(_reg_listener);
    drop(_core_listener);
    metadata_bindings.borrow_mut().clear();

    let active_default = default_source
      .borrow()
      .clone()
      .or_else(|| configured_default_source.borrow().clone());

    let mut seen = HashSet::new();
    let mut devices = Vec::new();
    for (_id, node_name, description) in nodes.borrow().iter() {
      if !seen.insert(node_name.clone()) {
        continue;
      }
      devices.push(VideoDeviceInfo {
        is_default: active_default.as_deref() == Some(node_name.as_str()),
        node_name: node_name.clone(),
        description: description.clone(),
      });
    }

    devices.sort_by(|a, b| {
      b.is_default
        .cmp(&a.is_default)
        .then_with(|| {
          a.description
            .to_ascii_lowercase()
            .cmp(&b.description.to_ascii_lowercase())
        })
        .then_with(|| a.node_name.cmp(&b.node_name))
    });

    devices
  }

  /// Signals the PipeWire `MainLoop` thread to exit, joins it, and releases staging buffers.
  pub fn stop(mut self) {
    self.shutdown();
  }

  /// Creates an inert capture handle owning `slot` for unit tests without spawning PipeWire.
  #[cfg(test)]
  pub(crate) fn new_inert_for_test(slot: Arc<VideoFrameSlot>) -> Self {
    Self {
      slot,
      quit_tx: None,
      thread: None,
    }
  }

  fn shutdown(&mut self) {
    if let Some(tx) = self.quit_tx.take() {
      let _ = tx.send(());
    }
    if let Some(thread) = self.thread.take() {
      let _ = thread.join();
    }
    self.slot.clear();
  }
}

impl Drop for VideoCaptureHandle {
  fn drop(&mut self) {
    self.shutdown();
  }
}

struct BoundMetadata {
  _listener: pw::metadata::MetadataListener,
  _proxy: pw::metadata::Metadata,
}

#[derive(Debug, Clone, Copy)]
enum NegotiatedVideoFormat {
  None,
  Raw(VideoInfoRaw),
  Mjpg,
}

struct VideoStreamState {
  negotiated: NegotiatedVideoFormat,
  slot: Arc<VideoFrameSlot>,
  rgba_scratch: Vec<u8>,
}

enum PortalCameraOutcome {
  Fd(OwnedFd),
  Denied(String),
  Fallback(String),
}

async fn acquire_portal_camera_fd() -> PortalCameraOutcome {
  let camera = match Camera::new().await {
    Ok(cam) => cam,
    Err(err) => return PortalCameraOutcome::Fallback(format!("Camera portal init failed: {err}")),
  };

  match camera.is_present().await {
    Ok(true) => {}
    Ok(false) => {
      return PortalCameraOutcome::Fallback("Camera portal reported no camera present".to_string());
    }
    Err(err) => {
      return PortalCameraOutcome::Fallback(format!(
        "Camera portal IsCameraPresent query failed: {err}"
      ));
    }
  }

  let request = match camera.request_access(Default::default()).await {
    Ok(req) => req,
    Err(ashpd::Error::Response(ResponseError::Cancelled)) => {
      return PortalCameraOutcome::Denied(
        "camera access was cancelled via desktop portal".to_string(),
      );
    }
    Err(err) => {
      return PortalCameraOutcome::Fallback(format!("Camera portal request_access failed: {err}"));
    }
  };

  if let Err(err) = request.response() {
    return match err {
      ashpd::Error::Response(ResponseError::Cancelled) => {
        PortalCameraOutcome::Denied("camera access was denied via desktop portal".to_string())
      }
      other => {
        PortalCameraOutcome::Fallback(format!("Camera portal access response failed: {other}"))
      }
    };
  }

  match camera.open_pipe_wire_remote(Default::default()).await {
    Ok(fd) => PortalCameraOutcome::Fd(fd),
    Err(err) => {
      PortalCameraOutcome::Fallback(format!("Camera portal open_pipe_wire_remote failed: {err}"))
    }
  }
}

fn connect_pipewire_core(
  context: &pw::context::ContextRc,
  remote: Option<&str>,
) -> Result<pw::core::CoreRc, VideoError> {
  if let Some(remote_name) = remote {
    let props = pw::properties::properties! {
      *pw::keys::REMOTE_NAME => remote_name
    };
    return context.connect_rc(Some(props)).map_err(|err| {
      VideoError::PipeWireUnavailable(format!("failed to connect to PipeWire daemon: {err}"))
    });
  }

  crate::ipc::ensure_portal_app_id_registered();
  match crate::render::block_on(acquire_portal_camera_fd()) {
    PortalCameraOutcome::Fd(fd) => match context.connect_fd_rc(fd, None) {
      Ok(core) => {
        tracing::info!("connected webcam capture through xdg-desktop-portal Camera PipeWire fd");
        return Ok(core);
      }
      Err(err) => {
        tracing::warn!(
          error = %err,
          "PipeWire connect_fd failed for Camera portal fd; falling back to standard daemon"
        );
      }
    },
    PortalCameraOutcome::Denied(msg) => {
      return Err(VideoError::PortalUnavailable(msg));
    }
    PortalCameraOutcome::Fallback(reason) => {
      tracing::debug!(reason = %reason, "falling back to direct PipeWire webcam connection");
    }
  }

  context.connect_rc(None).map_err(|err| {
    VideoError::PipeWireUnavailable(format!("failed to connect to PipeWire daemon: {err}"))
  })
}

#[allow(clippy::too_many_arguments)]
fn run_capture_loop(
  remote: Option<&str>,
  target_node: Option<&str>,
  req_width: u32,
  req_height: u32,
  req_fps: u32,
  slot: Arc<VideoFrameSlot>,
  quit_rx: pw::channel::Receiver<()>,
  ready_tx: mpsc::SyncSender<Result<(), VideoError>>,
) {
  let mainloop = match pw::main_loop::MainLoopRc::new(None) {
    Ok(ml) => ml,
    Err(err) => {
      let _ = ready_tx.send(Err(VideoError::PipeWireUnavailable(format!(
        "failed to create PipeWire main loop: {err}"
      ))));
      return;
    }
  };

  let context = match pw::context::ContextRc::new(&mainloop, None) {
    Ok(ctx) => ctx,
    Err(err) => {
      let _ = ready_tx.send(Err(VideoError::PipeWireUnavailable(format!(
        "failed to create PipeWire context: {err}"
      ))));
      return;
    }
  };

  let core = match connect_pipewire_core(&context, remote) {
    Ok(core) => core,
    Err(err) => {
      let _ = ready_tx.send(Err(err));
      return;
    }
  };

  let _quit_receiver = quit_rx.attach(mainloop.loop_(), {
    let ml_weak = mainloop.downgrade();
    move |_| {
      if let Some(ml) = ml_weak.upgrade() {
        ml.quit();
      }
    }
  });

  let _core_listener = core
    .add_listener_local()
    .error({
      let ml_weak = mainloop.downgrade();
      move |id, seq, res, message| {
        tracing::warn!(id, seq, res, message, "PipeWire video core error");
        if id == pw::core::PW_ID_CORE
          && let Some(ml) = ml_weak.upgrade()
        {
          ml.quit();
        }
      }
    })
    .register();

  let mut stream_props = pw::properties::properties! {
    *pw::keys::MEDIA_TYPE => "Video",
    *pw::keys::MEDIA_CATEGORY => "Capture",
    *pw::keys::MEDIA_ROLE => "Camera",
    *pw::keys::APP_NAME => "Kprompter",
    *pw::keys::NODE_NAME => "kprompter-webcam",
    *pw::keys::NODE_DESCRIPTION => "Kprompter Webcam",
  };
  if let Some(target) = target_node.map(str::trim).filter(|s| !s.is_empty()) {
    stream_props.insert(*pw::keys::TARGET_OBJECT, target);
  }

  let stream = match pw::stream::StreamBox::new(&core, "kprompter-video-capture", stream_props) {
    Ok(stream) => stream,
    Err(err) => {
      let _ = ready_tx.send(Err(VideoError::StreamError(format!(
        "failed to create PipeWire video stream: {err}"
      ))));
      return;
    }
  };

  let state = VideoStreamState {
    negotiated: NegotiatedVideoFormat::None,
    slot,
    rgba_scratch: Vec::new(),
  };

  let _stream_listener = match stream
    .add_local_listener_with_user_data(state)
    .state_changed({
      let ml_weak = mainloop.downgrade();
      move |_, _, old, new| {
        tracing::debug!(?old, ?new, "PipeWire video stream state changed");
        if let pw::stream::StreamState::Error(ref msg) = new {
          tracing::warn!(error = %msg, "PipeWire video stream entered error state");
          if let Some(ml) = ml_weak.upgrade() {
            ml.quit();
          }
        }
      }
    })
    .param_changed(|stream, user_data, id, param| {
      if handle_video_param_changed(&mut user_data.negotiated, id, param)
        && !matches!(user_data.negotiated, NegotiatedVideoFormat::None)
      {
        tracing::info!(
          format = ?user_data.negotiated,
          "PipeWire video format negotiated; advertising MemPtr/MemFd buffer params"
        );
        match build_video_buffers_param_pod() {
          Ok(buf_bytes) => {
            if let Some(buf_pod) = Pod::from_bytes(&buf_bytes)
              && let Err(err) = stream.update_params(&mut [buf_pod])
            {
              tracing::warn!(
                error = %err,
                "failed to update PipeWire video SPA_PARAM_Buffers"
              );
            }
          }
          Err(err) => {
            tracing::warn!(error = %err, "failed to build PipeWire video SPA_PARAM_Buffers");
          }
        }
      }
    })
    .process(|stream, user_data| {
      let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
      };
      process_video_datas(
        buffer.datas_mut(),
        user_data.negotiated,
        &user_data.slot,
        &mut user_data.rgba_scratch,
      );
    })
    .register()
  {
    Ok(listener) => listener,
    Err(err) => {
      let _ = ready_tx.send(Err(VideoError::StreamError(format!(
        "failed to register PipeWire video stream listener: {err}"
      ))));
      return;
    }
  };

  let pod_buffers = match build_video_capture_format_pods(req_width, req_height, req_fps) {
    Ok(pods) => pods,
    Err(err) => {
      let _ = ready_tx.send(Err(err));
      return;
    }
  };
  let mut params = Vec::with_capacity(pod_buffers.len());
  for raw in &pod_buffers {
    let Some(pod) = Pod::from_bytes(raw) else {
      let _ = ready_tx.send(Err(VideoError::StreamError(
        "serialized PipeWire video format pod was invalid".to_string(),
      )));
      return;
    };
    params.push(pod);
  }

  if let Err(err) = stream.connect(
    spa::utils::Direction::Input,
    None,
    pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
    &mut params,
  ) {
    let _ = ready_tx.send(Err(VideoError::StreamError(format!(
      "failed to connect PipeWire video capture stream: {err}"
    ))));
    return;
  }

  let _ = ready_tx.send(Ok(()));
  mainloop.run();

  drop(_stream_listener);
  drop(stream);
  drop(_core_listener);
  drop(_quit_receiver);
}

fn handle_video_param_changed(
  negotiated: &mut NegotiatedVideoFormat,
  id: u32,
  param: Option<&Pod>,
) -> bool {
  if id != spa::param::ParamType::Format.as_raw() {
    return false;
  }
  let Some(param) = param else {
    *negotiated = NegotiatedVideoFormat::None;
    return false;
  };

  let Ok((media_type, media_subtype)) = format_utils::parse_format(param) else {
    return false;
  };
  if media_type != MediaType::Video {
    return false;
  }

  if media_subtype == MediaSubtype::Raw {
    let mut info = VideoInfoRaw::new();
    if info.parse(param).is_err() {
      return false;
    }
    let size = info.size();
    if size.width == 0 || size.height == 0 {
      return false;
    }
    *negotiated = NegotiatedVideoFormat::Raw(info);
    true
  } else if media_subtype == MediaSubtype::Mjpg {
    *negotiated = NegotiatedVideoFormat::Mjpg;
    true
  } else {
    false
  }
}

/// Builds a `SPA_TYPE_OBJECT_ParamBuffers` (`ParamType::Buffers`) pod requesting CPU-mappable
/// `MemPtr | MemFd` buffers (explicitly excluding `DmaBuf` so `StreamFlags::MAP_BUFFERS` succeeds
/// across V4L2 and libcamera PipeWire sources).
fn build_video_buffers_param_pod() -> Result<Vec<u8>, VideoError> {
  let cpu_data_types = ((1_u32 << spa::buffer::DataType::MemPtr.as_raw())
    | (1_u32 << spa::buffer::DataType::MemFd.as_raw())) as i32;

  serialize_format_object(spa::pod::Object {
    type_: spa::utils::SpaTypes::ObjectParamBuffers.as_raw(),
    id: spa::param::ParamType::Buffers.as_raw(),
    properties: vec![
      spa::pod::Property {
        key: spa::sys::SPA_PARAM_BUFFERS_buffers,
        flags: spa::pod::PropertyFlags::empty(),
        value: spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(spa::utils::Choice(
          spa::utils::ChoiceFlags::empty(),
          spa::utils::ChoiceEnum::Range {
            default: 4,
            min: 2,
            max: 16,
          },
        ))),
      },
      spa::pod::Property {
        key: spa::sys::SPA_PARAM_BUFFERS_dataType,
        flags: spa::pod::PropertyFlags::empty(),
        value: spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(spa::utils::Choice(
          spa::utils::ChoiceFlags::empty(),
          spa::utils::ChoiceEnum::Flags {
            default: cpu_data_types,
            flags: Vec::new(),
          },
        ))),
      },
    ],
  })
}

fn process_video_datas(
  datas: &mut [spa::buffer::Data],
  negotiated: NegotiatedVideoFormat,
  slot: &VideoFrameSlot,
  rgba_scratch: &mut Vec<u8>,
) {
  if datas.is_empty() {
    return;
  }

  match negotiated {
    NegotiatedVideoFormat::None => {}
    NegotiatedVideoFormat::Raw(info) => {
      let width = info.size().width;
      let height = info.size().height;
      if width == 0 || height == 0 {
        return;
      }

      match info.format() {
        VideoFormat::NV12 => {
          let uv_default_stride = (width as usize).div_ceil(2) * 2;
          if datas.len() >= 2 {
            let (first, rest) = datas.split_at_mut(1);
            let Some((y_bytes, y_raw_stride)) = extract_plane_bytes(&mut first[0]) else {
              return;
            };
            let Some((uv_bytes, uv_raw_stride)) = extract_plane_bytes(&mut rest[0]) else {
              return;
            };
            let Some(y_stride) = resolve_positive_stride(y_raw_stride, width as usize) else {
              return;
            };
            let Some(uv_stride) = resolve_positive_stride(uv_raw_stride, uv_default_stride) else {
              return;
            };
            let _ = slot.write_nv12(width, height, y_bytes, y_stride, uv_bytes, uv_stride);
          } else {
            let Some((bytes, raw_stride)) = extract_plane_bytes(&mut datas[0]) else {
              return;
            };
            let Some(y_stride) = resolve_positive_stride(raw_stride, width as usize) else {
              return;
            };
            let Some(y_plane_bytes) = y_stride.checked_mul(height as usize) else {
              return;
            };
            if bytes.len() <= y_plane_bytes {
              return;
            }
            let (y_bytes, uv_bytes) = bytes.split_at(y_plane_bytes);
            let uv_stride = y_stride.max(uv_default_stride);
            let _ = slot.write_nv12(width, height, y_bytes, y_stride, uv_bytes, uv_stride);
          }
        }
        VideoFormat::YUY2 => {
          let Some((bytes, raw_stride)) = extract_plane_bytes(&mut datas[0]) else {
            return;
          };
          let Some(min_stride) = (width as usize).checked_mul(2) else {
            return;
          };
          let Some(stride) = resolve_positive_stride(raw_stride, min_stride) else {
            return;
          };
          if convert_yuyv_to_rgba(bytes, width, height, stride, rgba_scratch).is_ok()
            && let Some(dst_stride) = (width as usize).checked_mul(4)
          {
            let _ = slot.write_rgba(width, height, rgba_scratch, dst_stride);
          }
        }
        VideoFormat::BGRx => {
          let Some((bytes, raw_stride)) = extract_plane_bytes(&mut datas[0]) else {
            return;
          };
          let Some(min_stride) = (width as usize).checked_mul(4) else {
            return;
          };
          let Some(stride) = resolve_positive_stride(raw_stride, min_stride) else {
            return;
          };
          if convert_bgrx_to_rgba(bytes, width, height, stride, rgba_scratch).is_ok() {
            let _ = slot.write_rgba(width, height, rgba_scratch, min_stride);
          }
        }
        _ => {}
      }
    }
    NegotiatedVideoFormat::Mjpg => {
      let Some((bytes, _)) = extract_plane_bytes(&mut datas[0]) else {
        return;
      };
      if let Ok((dec_w, dec_h)) = decode_mjpeg_to_rgba(bytes, rgba_scratch)
        && let Some(dst_stride) = (dec_w as usize).checked_mul(4)
      {
        let _ = slot.write_rgba(dec_w, dec_h, rgba_scratch, dst_stride);
      }
    }
  }
}

fn resolve_positive_stride(raw_stride: i32, min_stride: usize) -> Option<usize> {
  if raw_stride < 0 {
    return None;
  }
  Some(if raw_stride > 0 {
    raw_stride as usize
  } else {
    min_stride
  })
}

fn extract_plane_bytes(data: &mut spa::buffer::Data) -> Option<(&[u8], i32)> {
  let chunk = data.chunk();
  if chunk.flags().contains(ChunkFlags::CORRUPTED) {
    return None;
  }
  let offset = chunk.offset() as usize;
  let size = chunk.size() as usize;
  let stride = chunk.stride();
  if size == 0 {
    return None;
  }
  let raw_bytes = data.data()?;
  let start = offset.min(raw_bytes.len());
  let end = start.saturating_add(size).min(raw_bytes.len());
  let valid_bytes = &raw_bytes[start..end];
  (!valid_bytes.is_empty()).then_some((valid_bytes, stride))
}

fn build_video_capture_format_pods(
  width: u32,
  height: u32,
  fps: u32,
) -> Result<Vec<Vec<u8>>, VideoError> {
  let pref_size = Rectangle {
    width: if width > 0 {
      width.min(MAX_VIDEO_DIM)
    } else {
      DEFAULT_PREF_WIDTH
    },
    height: if height > 0 {
      height.min(MAX_VIDEO_DIM)
    } else {
      DEFAULT_PREF_HEIGHT
    },
  };
  let pref_fps = Fraction {
    num: if fps > 0 {
      fps.min(MAX_VIDEO_FPS)
    } else {
      DEFAULT_PREF_FPS
    },
    denom: 1,
  };

  let mut pods = Vec::with_capacity(8);
  let raw_formats = [VideoFormat::NV12, VideoFormat::YUY2, VideoFormat::BGRx];

  if width > 0 && height > 0 && fps > 0 {
    for &fmt in &raw_formats {
      pods.push(build_video_enum_format_pod(
        MediaSubtype::Raw,
        Some(fmt),
        pref_size,
        pref_fps,
        true,
      )?);
    }
    pods.push(build_video_enum_format_pod(
      MediaSubtype::Mjpg,
      None,
      pref_size,
      pref_fps,
      true,
    )?);
  }

  for &fmt in &raw_formats {
    pods.push(build_video_enum_format_pod(
      MediaSubtype::Raw,
      Some(fmt),
      pref_size,
      pref_fps,
      false,
    )?);
  }
  pods.push(build_video_enum_format_pod(
    MediaSubtype::Mjpg,
    None,
    pref_size,
    pref_fps,
    false,
  )?);

  Ok(pods)
}

fn build_video_enum_format_pod(
  subtype: MediaSubtype,
  raw_format: Option<VideoFormat>,
  pref_size: Rectangle,
  pref_fps: Fraction,
  exact: bool,
) -> Result<Vec<u8>, VideoError> {
  let mut properties = vec![
    spa::pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
    spa::pod::property!(FormatProperties::MediaSubtype, Id, subtype),
  ];

  if let Some(format) = raw_format {
    properties.push(spa::pod::property!(
      FormatProperties::VideoFormat,
      Id,
      format
    ));
  }

  if exact {
    properties.push(spa::pod::property!(
      FormatProperties::VideoSize,
      Rectangle,
      pref_size
    ));
    properties.push(spa::pod::property!(
      FormatProperties::VideoFramerate,
      Fraction,
      pref_fps
    ));
  } else {
    properties.push(spa::pod::property!(
      FormatProperties::VideoSize,
      Choice,
      Range,
      Rectangle,
      pref_size,
      Rectangle {
        width: 1,
        height: 1,
      },
      Rectangle {
        width: MAX_VIDEO_DIM,
        height: MAX_VIDEO_DIM,
      }
    ));
    properties.push(spa::pod::property!(
      FormatProperties::VideoFramerate,
      Choice,
      Range,
      Fraction,
      pref_fps,
      Fraction { num: 0, denom: 1 },
      Fraction {
        num: MAX_VIDEO_FPS,
        denom: 1,
      }
    ));
  }

  serialize_format_object(spa::pod::Object {
    type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
    id: spa::param::ParamType::EnumFormat.as_raw(),
    properties,
  })
}

fn serialize_format_object(obj: spa::pod::Object) -> Result<Vec<u8>, VideoError> {
  let (cursor, _) = PodSerializer::serialize(
    std::io::Cursor::new(Vec::new()),
    &spa::pod::Value::Object(obj),
  )
  .map_err(|err| {
    VideoError::StreamError(format!(
      "failed to serialize PipeWire video format pod: {err}"
    ))
  })?;

  let bytes = cursor.into_inner();
  if Pod::from_bytes(&bytes).is_none() {
    return Err(VideoError::StreamError(
      "serialized PipeWire video format pod was invalid".to_string(),
    ));
  }
  Ok(bytes)
}

fn is_video_source_media_class(media_class: &str) -> bool {
  media_class == "Video/Source" || media_class.starts_with("Video/Source/")
}

fn parse_metadata_node_name(raw: &str) -> Option<String> {
  let key_idx = raw.find("\"name\"")?;
  let after_key = &raw[key_idx + "\"name\"".len()..];
  let colon_idx = after_key.find(':')?;
  let after_colon = after_key[colon_idx + 1..].trim_start();
  let mut chars = after_colon.chars();
  if chars.next()? != '"' {
    return None;
  }

  let mut out = String::new();
  let mut escaped = false;
  for ch in chars {
    if escaped {
      out.push(ch);
      escaped = false;
    } else if ch == '\\' {
      escaped = true;
    } else if ch == '"' {
      return (!out.is_empty()).then_some(out);
    } else {
      out.push(ch);
    }
  }
  None
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn matches_video_source_media_classes() {
    assert!(is_video_source_media_class("Video/Source"));
    assert!(is_video_source_media_class("Video/Source/Virtual"));
    assert!(!is_video_source_media_class("Video/Sink"));
    assert!(!is_video_source_media_class("Audio/Source"));
    assert!(!is_video_source_media_class("Video/SourceOther"));
  }

  #[test]
  fn parses_default_video_source_metadata_json() {
    assert_eq!(
      parse_metadata_node_name(r#"{"name":"v4l2_input.pci-0000_00_14.0-usb-0_2_1.0"}"#),
      Some("v4l2_input.pci-0000_00_14.0-usb-0_2_1.0".to_string())
    );
    assert_eq!(parse_metadata_node_name(r#"{"name":""}"#), None);
    assert_eq!(parse_metadata_node_name("invalid"), None);
  }

  #[test]
  fn builds_ordered_video_format_pods_with_unconstrained_fallbacks() {
    let pods =
      build_video_capture_format_pods(1280, 720, 30).expect("video pods should serialize cleanly");
    assert_eq!(pods.len(), 8);

    let expected_raw = [VideoFormat::NV12, VideoFormat::YUY2, VideoFormat::BGRx];
    for (idx, &expected_fmt) in expected_raw.iter().enumerate() {
      let pod = Pod::from_bytes(&pods[idx]).expect("valid exact raw pod");
      let (mtype, msub) = format_utils::parse_format(pod).expect("raw format header");
      assert_eq!(mtype, MediaType::Video);
      assert_eq!(msub, MediaSubtype::Raw);

      let mut info = VideoInfoRaw::new();
      info.parse(pod).expect("raw VideoInfoRaw parse");
      assert_eq!(info.format(), expected_fmt);
      assert_eq!(
        info.size(),
        Rectangle {
          width: 1280,
          height: 720
        }
      );
      assert_eq!(info.framerate(), Fraction { num: 30, denom: 1 });
    }

    let mjpg_exact = Pod::from_bytes(&pods[3]).expect("valid exact mjpg pod");
    let (mtype, msub) = format_utils::parse_format(mjpg_exact).expect("mjpg format header");
    assert_eq!(mtype, MediaType::Video);
    assert_eq!(msub, MediaSubtype::Mjpg);

    for (offset, &expected_fmt) in expected_raw.iter().enumerate() {
      let fb_pod = Pod::from_bytes(&pods[4 + offset]).expect("valid fallback raw pod");
      let (fb_type, fb_sub) = format_utils::parse_format(fb_pod).expect("fallback format header");
      assert_eq!(fb_type, MediaType::Video);
      assert_eq!(fb_sub, MediaSubtype::Raw);
      let mut info = VideoInfoRaw::new();
      info.parse(fb_pod).expect("fallback VideoInfoRaw parse");
      assert_eq!(info.format(), expected_fmt);
    }

    let mjpg_fb = Pod::from_bytes(&pods[7]).expect("valid fallback mjpg pod");
    let (fb_type, fb_sub) = format_utils::parse_format(mjpg_fb).expect("fallback mjpg header");
    assert_eq!(fb_type, MediaType::Video);
    assert_eq!(fb_sub, MediaSubtype::Mjpg);

    // Zero hints still produce the 4 unconstrained fallback pods.
    let zero_pods =
      build_video_capture_format_pods(0, 0, 0).expect("zero-hint fallback pods should serialize");
    assert_eq!(zero_pods.len(), 4);
  }

  #[test]
  fn param_changed_resets_negotiated_format_only_on_format_none() {
    let raw_bytes = build_video_enum_format_pod(
      MediaSubtype::Raw,
      Some(VideoFormat::NV12),
      Rectangle {
        width: 1280,
        height: 720,
      },
      Fraction { num: 30, denom: 1 },
      true,
    )
    .expect("raw NV12 pod must serialize");
    let raw_pod = Pod::from_bytes(&raw_bytes).expect("valid raw pod");

    let mut negotiated = NegotiatedVideoFormat::None;
    handle_video_param_changed(
      &mut negotiated,
      spa::param::ParamType::Format.as_raw(),
      Some(raw_pod),
    );
    assert!(matches!(negotiated, NegotiatedVideoFormat::Raw(_)));

    // Clearing an unrelated param ID must not clear the negotiated video format.
    handle_video_param_changed(
      &mut negotiated,
      spa::param::ParamType::Buffers.as_raw(),
      None,
    );
    assert!(matches!(negotiated, NegotiatedVideoFormat::Raw(_)));

    // Clearing ParamType::Format (`param == None`) must reset negotiated format to None.
    handle_video_param_changed(
      &mut negotiated,
      spa::param::ParamType::Format.as_raw(),
      None,
    );
    assert!(matches!(negotiated, NegotiatedVideoFormat::None));

    // Also verify MJPG -> Format(None) -> None and process_video_datas safety.
    let mjpg_bytes = build_video_enum_format_pod(
      MediaSubtype::Mjpg,
      None,
      Rectangle {
        width: 640,
        height: 480,
      },
      Fraction { num: 30, denom: 1 },
      true,
    )
    .expect("MJPG pod must serialize");
    let mjpg_pod = Pod::from_bytes(&mjpg_bytes).expect("valid MJPG pod");
    handle_video_param_changed(
      &mut negotiated,
      spa::param::ParamType::Format.as_raw(),
      Some(mjpg_pod),
    );
    assert!(matches!(negotiated, NegotiatedVideoFormat::Mjpg));

    handle_video_param_changed(
      &mut negotiated,
      spa::param::ParamType::Format.as_raw(),
      None,
    );
    assert!(matches!(negotiated, NegotiatedVideoFormat::None));
    process_video_datas(&mut [], negotiated, &VideoFrameSlot::new(), &mut Vec::new());
  }

  #[test]
  fn builds_video_buffers_param_pod_for_memptr_and_memfd_without_dmabuf() {
    use spa::pod::deserialize::PodDeserializer;

    let bytes = build_video_buffers_param_pod().expect("ParamBuffers pod should serialize");
    let (_, value) = PodDeserializer::deserialize_any_from(&bytes)
      .expect("ParamBuffers pod should deserialize cleanly");
    let spa::pod::Value::Object(obj) = value else {
      panic!("expected SPA Object pod, got {value:?}");
    };
    assert_eq!(obj.type_, spa::utils::SpaTypes::ObjectParamBuffers.as_raw());
    assert_eq!(obj.id, spa::param::ParamType::Buffers.as_raw());

    let expected_mask = ((1_u32 << spa::buffer::DataType::MemPtr.as_raw())
      | (1_u32 << spa::buffer::DataType::MemFd.as_raw())) as i32;
    let dmabuf_bit = (1_u32 << spa::buffer::DataType::DmaBuf.as_raw()) as i32;

    let mut saw_buffers = false;
    let mut saw_data_type = false;
    for prop in &obj.properties {
      if prop.key == spa::sys::SPA_PARAM_BUFFERS_buffers {
        assert_eq!(
          prop.value,
          spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(spa::utils::Choice(
            spa::utils::ChoiceFlags::empty(),
            spa::utils::ChoiceEnum::Range {
              default: 4,
              min: 2,
              max: 16,
            },
          )))
        );
        saw_buffers = true;
      } else if prop.key == spa::sys::SPA_PARAM_BUFFERS_dataType {
        assert_eq!(
          prop.value,
          spa::pod::Value::Choice(spa::pod::ChoiceValue::Int(spa::utils::Choice(
            spa::utils::ChoiceFlags::empty(),
            spa::utils::ChoiceEnum::Flags {
              default: expected_mask,
              flags: Vec::new(),
            },
          )))
        );
        assert_eq!(expected_mask & dmabuf_bit, 0);
        saw_data_type = true;
      }
    }
    assert!(saw_buffers, "ParamBuffers pod must specify buffers range");
    assert!(
      saw_data_type,
      "ParamBuffers pod must specify CPU-mappable MemPtr|MemFd dataType flags"
    );
  }
}
