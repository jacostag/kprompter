use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pipewire as pw;
use pw::spa;
use spa::buffer::ChunkFlags;
use spa::param::audio::{AudioFormat, AudioInfoRaw};
use spa::param::format::{MediaSubtype, MediaType};
use spa::param::format_utils;
use spa::pod::Pod;
use spa::pod::serialize::PodSerializer;
use spa::utils::result::AsyncSeq;

use super::{
  AudioConsumer, AudioDeviceInfo, AudioProducer, MonoResampler, TARGET_SAMPLE_RATE, VuMeterAtomic,
  create_audio_ring, push_samples_nonblocking,
};

const ENUM_TIMEOUT_MS: u64 = 750;
const PROCESS_BATCH_SAMPLES: usize = 512;

/// Errors raised while connecting to PipeWire or configuring real-time audio capture.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
  #[error("PipeWire is unavailable: {0}")]
  PipeWireUnavailable(String),
  #[error("PipeWire stream error: {0}")]
  StreamError(String),
  #[error("audio capture thread error: {0}")]
  ThreadStart(String),
}

/// Handle controlling an active PipeWire real-time 16 kHz audio capture thread.
pub struct AudioCaptureHandle {
  muted: Arc<AtomicBool>,
  vu: Arc<VuMeterAtomic>,
  quit_tx: Option<pw::channel::Sender<()>>,
  thread: Option<JoinHandle<()>>,
}

impl AudioCaptureHandle {
  /// Spawns the dedicated PipeWire `MainLoop` capture thread and returns the handle paired with
  /// the lock-free 16 kHz mono SPSC consumer endpoint.
  pub fn start(
    target_node: Option<String>,
    muted: Arc<AtomicBool>,
    vu: Arc<VuMeterAtomic>,
    ring_capacity_samples: usize,
  ) -> Result<(AudioCaptureHandle, AudioConsumer), AudioError> {
    Self::start_for_remote(None, target_node, muted, vu, ring_capacity_samples)
  }

  fn start_for_remote(
    remote: Option<String>,
    target_node: Option<String>,
    muted: Arc<AtomicBool>,
    vu: Arc<VuMeterAtomic>,
    ring_capacity_samples: usize,
  ) -> Result<(AudioCaptureHandle, AudioConsumer), AudioError> {
    let (producer, consumer) = create_audio_ring(ring_capacity_samples);
    let (quit_tx, quit_rx) = pw::channel::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), AudioError>>(1);

    let thread_muted = Arc::clone(&muted);
    let thread_vu = Arc::clone(&vu);

    let thread = thread::Builder::new()
      .name("kprompter-pw-audio".to_string())
      .spawn(move || {
        pw::init();
        run_capture_loop(
          remote.as_deref(),
          target_node.as_deref(),
          thread_muted,
          thread_vu,
          producer,
          quit_rx,
          ready_tx,
        );
      })
      .map_err(|err| AudioError::ThreadStart(err.to_string()))?;

    match ready_rx.recv() {
      Ok(Ok(())) => Ok((
        AudioCaptureHandle {
          muted,
          vu,
          quit_tx: Some(quit_tx),
          thread: Some(thread),
        },
        consumer,
      )),
      Ok(Err(err)) => {
        let _ = thread.join();
        Err(err)
      }
      Err(_) => {
        let _ = thread.join();
        Err(AudioError::ThreadStart(
          "audio capture thread exited before reporting readiness".to_string(),
        ))
      }
    }
  }

  /// Enumerates available PipeWire `Audio/Source` nodes safely, returning an empty `Vec` if the
  /// PipeWire daemon is unavailable.
  pub fn list_audio_sources() -> Vec<AudioDeviceInfo> {
    Self::list_audio_sources_for_remote(None)
  }

  fn list_audio_sources_for_remote(remote: Option<&str>) -> Vec<AudioDeviceInfo> {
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
              && is_audio_source_media_class(media_class)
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
                  if key == Some("default.audio.source") {
                    *default_source.borrow_mut() = value.and_then(parse_metadata_node_name);
                  } else if key == Some("default.configured.audio.source") {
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
      devices.push(AudioDeviceInfo {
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

  /// Updates the atomic mute flag read lock-free inside the PipeWire `process` callback.
  pub fn set_muted(&self, muted: bool) {
    self.muted.store(muted, Ordering::Relaxed);
    if muted {
      self.vu.store(0.0, 0.0);
    }
  }

  /// Signals the PipeWire `MainLoop` thread to exit and joins it cleanly.
  pub fn stop(mut self) {
    self.shutdown();
  }

  fn shutdown(&mut self) {
    if let Some(tx) = self.quit_tx.take() {
      let _ = tx.send(());
    }
    if let Some(thread) = self.thread.take() {
      let _ = thread.join();
    }
    self.vu.store(0.0, 0.0);
  }
}

impl Drop for AudioCaptureHandle {
  fn drop(&mut self) {
    self.shutdown();
  }
}

struct BoundMetadata {
  _listener: pw::metadata::MetadataListener,
  _proxy: pw::metadata::Metadata,
}

struct CaptureStreamState {
  format: AudioInfoRaw,
  has_format: bool,
  resampler: MonoResampler,
  producer: AudioProducer,
  muted: Arc<AtomicBool>,
  was_muted: bool,
  vu: Arc<VuMeterAtomic>,
}

fn run_capture_loop(
  remote: Option<&str>,
  target_node: Option<&str>,
  muted: Arc<AtomicBool>,
  vu: Arc<VuMeterAtomic>,
  producer: AudioProducer,
  quit_rx: pw::channel::Receiver<()>,
  ready_tx: mpsc::SyncSender<Result<(), AudioError>>,
) {
  let mainloop = match pw::main_loop::MainLoopRc::new(None) {
    Ok(ml) => ml,
    Err(err) => {
      let _ = ready_tx.send(Err(AudioError::PipeWireUnavailable(format!(
        "failed to create PipeWire main loop: {err}"
      ))));
      return;
    }
  };

  let context = match pw::context::ContextRc::new(&mainloop, None) {
    Ok(ctx) => ctx,
    Err(err) => {
      let _ = ready_tx.send(Err(AudioError::PipeWireUnavailable(format!(
        "failed to create PipeWire context: {err}"
      ))));
      return;
    }
  };

  let connect_props = remote.map(|name| {
    pw::properties::properties! {
      *pw::keys::REMOTE_NAME => name
    }
  });
  let core = match context.connect_rc(connect_props) {
    Ok(core) => core,
    Err(err) => {
      let _ = ready_tx.send(Err(AudioError::PipeWireUnavailable(format!(
        "failed to connect to PipeWire daemon: {err}"
      ))));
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
        tracing::warn!(id, seq, res, message, "PipeWire core error");
        if id == pw::core::PW_ID_CORE
          && let Some(ml) = ml_weak.upgrade()
        {
          ml.quit();
        }
      }
    })
    .register();

  let mut stream_props = pw::properties::properties! {
    *pw::keys::MEDIA_TYPE => "Audio",
    *pw::keys::MEDIA_CATEGORY => "Capture",
    *pw::keys::MEDIA_ROLE => "Communication",
    *pw::keys::APP_NAME => "Kprompter",
    *pw::keys::NODE_NAME => "kprompter-voice-capture",
    *pw::keys::NODE_DESCRIPTION => "Kprompter Voice Capture",
    *pw::keys::NODE_LATENCY => "160/16000",
  };
  if let Some(target) = target_node.map(str::trim).filter(|s| !s.is_empty()) {
    stream_props.insert(*pw::keys::TARGET_OBJECT, target);
  }

  let stream = match pw::stream::StreamBox::new(&core, "kprompter-audio-capture", stream_props) {
    Ok(stream) => stream,
    Err(err) => {
      let _ = ready_tx.send(Err(AudioError::StreamError(format!(
        "failed to create PipeWire audio stream: {err}"
      ))));
      return;
    }
  };

  let state = CaptureStreamState {
    format: AudioInfoRaw::new(),
    has_format: false,
    resampler: MonoResampler::new(TARGET_SAMPLE_RATE, 1, TARGET_SAMPLE_RATE),
    producer,
    was_muted: muted.load(Ordering::Relaxed),
    muted,
    vu: Arc::clone(&vu),
  };

  let _stream_listener = match stream
    .add_local_listener_with_user_data(state)
    .state_changed({
      let ml_weak = mainloop.downgrade();
      move |_, user_data, _old, new| {
        if let pw::stream::StreamState::Error(ref msg) = new {
          tracing::warn!(error = %msg, "PipeWire audio stream entered error state");
          user_data.vu.store(0.0, 0.0);
          if let Some(ml) = ml_weak.upgrade() {
            ml.quit();
          }
        }
      }
    })
    .param_changed(|_, user_data, id, param| {
      let Some(param) = param else {
        return;
      };
      if id != spa::param::ParamType::Format.as_raw() {
        return;
      }

      let Ok((media_type, media_subtype)) = format_utils::parse_format(param) else {
        return;
      };
      if media_type != MediaType::Audio || media_subtype != MediaSubtype::Raw {
        return;
      }
      if user_data.format.parse(param).is_err() {
        return;
      }

      user_data.has_format = true;
      let rate = user_data.format.rate();
      let channels = user_data.format.channels();
      if rate > 0 && channels > 0 {
        user_data
          .resampler
          .reconfigure(rate, channels, TARGET_SAMPLE_RATE);
      }
    })
    .process(|stream, user_data| {
      // RT callback: never allocate on the heap or acquire locks.
      let Some(mut buffer) = stream.dequeue_buffer() else {
        return;
      };

      let muted = user_data.muted.load(Ordering::Relaxed);
      if muted {
        if !user_data.was_muted {
          user_data.resampler.reset();
          user_data.was_muted = true;
        }
        user_data.vu.store(0.0, 0.0);
        return;
      }
      user_data.was_muted = false;

      if !user_data.has_format
        || user_data.format.format() != AudioFormat::F32LE
        || user_data.format.rate() == 0
        || user_data.format.channels() == 0
      {
        return;
      }

      let datas = buffer.datas_mut();
      if datas.is_empty() {
        return;
      }

      let data = &mut datas[0];
      let chunk = data.chunk();
      if chunk.flags().contains(ChunkFlags::CORRUPTED) {
        return;
      }
      let offset = chunk.offset() as usize;
      let size = chunk.size() as usize;
      if size == 0 {
        return;
      }

      let Some(raw_bytes) = data.data() else {
        return;
      };
      let start = offset.min(raw_bytes.len());
      let end = start.saturating_add(size).min(raw_bytes.len());
      let valid_bytes = &raw_bytes[start..end];
      if valid_bytes.is_empty() {
        return;
      }

      let mut batch = [0.0_f32; PROCESS_BATCH_SAMPLES];
      let mut batch_len = 0usize;
      let mut sum_sq = 0.0_f64;
      let mut peak = 0.0_f32;
      let mut total_out = 0usize;

      user_data
        .resampler
        .process_interleaved_f32_le(valid_bytes, |sample| {
          sum_sq += (sample as f64) * (sample as f64);
          peak = peak.max(sample.abs());
          total_out += 1;

          batch[batch_len] = sample;
          batch_len += 1;
          if batch_len == batch.len() {
            push_samples_nonblocking(&mut user_data.producer, &batch[..batch_len]);
            batch_len = 0;
          }
        });

      if batch_len > 0 {
        push_samples_nonblocking(&mut user_data.producer, &batch[..batch_len]);
      }

      if total_out > 0 {
        let rms = (sum_sq / total_out as f64).sqrt() as f32;
        user_data.vu.store(rms, peak);
      }
    })
    .register()
  {
    Ok(listener) => listener,
    Err(err) => {
      let _ = ready_tx.send(Err(AudioError::StreamError(format!(
        "failed to register PipeWire stream listener: {err}"
      ))));
      return;
    }
  };

  let pod_buffers = match build_capture_format_pods() {
    Ok(pods) => pods,
    Err(err) => {
      let _ = ready_tx.send(Err(err));
      return;
    }
  };
  let (Some(preferred_pod), Some(fallback_pod)) = (
    Pod::from_bytes(&pod_buffers[0]),
    Pod::from_bytes(&pod_buffers[1]),
  ) else {
    let _ = ready_tx.send(Err(AudioError::StreamError(
      "serialized PipeWire audio format pod was invalid".to_string(),
    )));
    return;
  };
  let mut params = [preferred_pod, fallback_pod];

  if let Err(err) = stream.connect(
    spa::utils::Direction::Input,
    None,
    pw::stream::StreamFlags::AUTOCONNECT
      | pw::stream::StreamFlags::MAP_BUFFERS
      | pw::stream::StreamFlags::RT_PROCESS,
    &mut params,
  ) {
    let _ = ready_tx.send(Err(AudioError::StreamError(format!(
      "failed to connect PipeWire audio capture stream: {err}"
    ))));
    return;
  }

  let _ = ready_tx.send(Ok(()));
  mainloop.run();

  vu.store(0.0, 0.0);
  drop(_stream_listener);
  drop(stream);
  drop(_core_listener);
  drop(_quit_receiver);
}

fn build_audio_enum_format_pod(
  format: AudioFormat,
  rate: Option<u32>,
  channels: Option<u32>,
) -> Result<Vec<u8>, AudioError> {
  let mut audio_info = AudioInfoRaw::new();
  audio_info.set_format(format);
  if let Some(rate) = rate {
    audio_info.set_rate(rate);
  }
  if let Some(channels) = channels {
    audio_info.set_channels(channels);
  }

  let format_obj = spa::pod::Object {
    type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
    id: spa::param::ParamType::EnumFormat.as_raw(),
    properties: audio_info.into(),
  };

  let (cursor, _) = PodSerializer::serialize(
    std::io::Cursor::new(Vec::new()),
    &spa::pod::Value::Object(format_obj),
  )
  .map_err(|err| {
    AudioError::StreamError(format!(
      "failed to serialize PipeWire audio format pod: {err}"
    ))
  })?;

  let bytes = cursor.into_inner();
  if Pod::from_bytes(&bytes).is_none() {
    return Err(AudioError::StreamError(
      "serialized PipeWire audio format pod was invalid".to_string(),
    ));
  }
  Ok(bytes)
}

fn build_capture_format_pods() -> Result<[Vec<u8>; 2], AudioError> {
  let preferred =
    build_audio_enum_format_pod(AudioFormat::F32LE, Some(TARGET_SAMPLE_RATE), Some(1))?;
  let fallback = build_audio_enum_format_pod(AudioFormat::F32LE, None, None)?;
  Ok([preferred, fallback])
}

fn is_audio_source_media_class(media_class: &str) -> bool {
  media_class == "Audio/Source" || media_class.starts_with("Audio/Source/")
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
  fn parses_default_audio_source_metadata_json() {
    assert_eq!(
      parse_metadata_node_name(r#"{"name":"alsa_input.pci-0000_00_1f.3.analog-stereo"}"#),
      Some("alsa_input.pci-0000_00_1f.3.analog-stereo".to_string())
    );
    assert_eq!(
      parse_metadata_node_name(r#"{ "name" : "usb\"mic" }"#),
      Some(r#"usb"mic"#.to_string())
    );
    assert_eq!(parse_metadata_node_name(r#"{"name":""}"#), None);
    assert_eq!(parse_metadata_node_name("not-json"), None);
  }

  #[test]
  fn matches_audio_source_media_classes() {
    assert!(is_audio_source_media_class("Audio/Source"));
    assert!(is_audio_source_media_class("Audio/Source/Virtual"));
    assert!(!is_audio_source_media_class("Audio/Sink"));
    assert!(!is_audio_source_media_class("Video/Source"));
    assert!(!is_audio_source_media_class("Stream/Input/Audio"));
  }

  #[test]
  fn nonexistent_pipewire_remote_returns_unavailable_error_and_empty_devices() {
    let devices = AudioCaptureHandle::list_audio_sources_for_remote(Some(
      "kprompter-nonexistent-pipewire-socket-test",
    ));
    assert!(devices.is_empty());

    let muted = Arc::new(AtomicBool::new(false));
    let vu = Arc::new(VuMeterAtomic::new());
    let res = AudioCaptureHandle::start_for_remote(
      Some("kprompter-nonexistent-pipewire-socket-test".to_string()),
      None,
      muted,
      vu,
      1024,
    );
    assert!(matches!(res, Err(AudioError::PipeWireUnavailable(_))));
  }

  #[test]
  fn builds_preferred_16khz_mono_and_unconstrained_f32le_fallback_pods() {
    let [preferred_bytes, fallback_bytes] =
      build_capture_format_pods().expect("format pods should serialize cleanly");

    let preferred_pod = Pod::from_bytes(&preferred_bytes).expect("valid preferred pod");
    let (media_type, media_subtype) =
      format_utils::parse_format(preferred_pod).expect("preferred format header");
    assert_eq!(media_type, MediaType::Audio);
    assert_eq!(media_subtype, MediaSubtype::Raw);
    let mut preferred_info = AudioInfoRaw::new();
    preferred_info
      .parse(preferred_pod)
      .expect("preferred AudioInfoRaw parse");
    assert_eq!(preferred_info.format(), AudioFormat::F32LE);
    assert_eq!(preferred_info.rate(), TARGET_SAMPLE_RATE);
    assert_eq!(preferred_info.channels(), 1);

    let fallback_pod = Pod::from_bytes(&fallback_bytes).expect("valid fallback pod");
    let (fb_type, fb_subtype) =
      format_utils::parse_format(fallback_pod).expect("fallback format header");
    assert_eq!(fb_type, MediaType::Audio);
    assert_eq!(fb_subtype, MediaSubtype::Raw);
    let mut fallback_info = AudioInfoRaw::new();
    fallback_info
      .parse(fallback_pod)
      .expect("fallback AudioInfoRaw parse");
    assert_eq!(fallback_info.format(), AudioFormat::F32LE);
    assert_eq!(fallback_info.rate(), 0);
    assert_eq!(fallback_info.channels(), 0);
  }
}
