use std::path::PathBuf;
use std::sync::Arc;

use kprompter::cli::CtlSubcommand;
use kprompter::config::WebcamMode;
use kprompter::ipc::dbus_service::{
  ControlInterface, DbusControlHandle, run_ctl_command, run_ctl_command_with_service,
  translate_adjust_wpm, translate_jump_heading, translate_load_script, translate_set_webcam_mode,
};
use kprompter::ipc::global_shortcuts::{
  GlobalShortcutsEvent, GlobalShortcutsHandle, SHORTCUT_SPECS, shortcut_id_to_action,
};
use kprompter::ipc::{
  AppStatusSnapshot, DBUS_INTERFACE_NAME, DBUS_OBJECT_PATH, DBUS_SERVICE_NAME, IpcError,
  SharedAppStatus,
};
use kprompter::playback::PlaybackMode;
use kprompter::ui::UiAction;

#[test]
fn shortcut_id_to_action_maps_all_registered_ids_and_rejects_unknown() {
  assert_eq!(SHORTCUT_SPECS.len(), 10);

  let expected = [
    ("toggle-play", UiAction::TogglePlayPause),
    (
      "reset",
      UiAction::Reset {
        with_countdown: true,
      },
    ),
    ("rewind", UiAction::StepScrollLines(-3)),
    ("speed-up", UiAction::AdjustWpm(10)),
    ("speed-down", UiAction::AdjustWpm(-10)),
    ("toggle-click-through", UiAction::ToggleClickThrough),
    ("toggle-overlay", UiAction::ToggleOverlayVisible),
    ("toggle-webcam", UiAction::ToggleWebcam),
    ("prev-heading", UiAction::JumpPrevHeading),
    ("next-heading", UiAction::JumpNextHeading),
  ];

  for (id, action) in &expected {
    assert_eq!(shortcut_id_to_action(id).as_ref(), Some(action));
    assert!(
      SHORTCUT_SPECS.iter().any(|spec| spec.id == *id
        && !spec.description.is_empty()
        && !spec.preferred_trigger.is_empty()),
      "SHORTCUT_SPECS must contain complete spec for {id}"
    );
  }

  for spec in SHORTCUT_SPECS {
    assert!(
      shortcut_id_to_action(spec.id).is_some(),
      "every spec ID ({}) must map to an action",
      spec.id
    );
  }

  assert_eq!(shortcut_id_to_action("unknown-shortcut"), None);
  assert_eq!(shortcut_id_to_action(""), None);
}

#[test]
fn shared_app_status_roundtrips_snapshot_and_serializes_valid_json() {
  assert_eq!(DBUS_SERVICE_NAME, "org.kprompter.Control");
  assert_eq!(DBUS_OBJECT_PATH, "/org/kprompter/Control");
  assert_eq!(DBUS_INTERFACE_NAME, "org.kprompter.Control");

  let initial = AppStatusSnapshot {
    overlay_visible: true,
    is_playing: false,
    playback_mode: PlaybackMode::ManualWpm,
    wpm: 140,
    click_through: false,
    mic_muted: false,
    webcam_mode: WebcamMode::Off,
    current_token_idx: 0,
    script_path: None,
  };
  let shared = SharedAppStatus::new(initial.clone());
  assert_eq!(shared.snapshot(), initial);

  let json_null_path = shared.to_json();
  assert!(json_null_path.starts_with('{') && json_null_path.ends_with('}'));
  assert!(json_null_path.contains("\"overlay_visible\":true"));
  assert!(json_null_path.contains("\"is_playing\":false"));
  assert!(json_null_path.contains("\"playback_mode\":\"manual_wpm\""));
  assert!(json_null_path.contains("\"wpm\":140"));
  assert!(json_null_path.contains("\"click_through\":false"));
  assert!(json_null_path.contains("\"mic_muted\":false"));
  assert!(json_null_path.contains("\"webcam_mode\":\"off\""));
  assert!(json_null_path.contains("\"current_token_idx\":0"));
  assert!(json_null_path.contains("\"script_path\":null"));

  let updated = AppStatusSnapshot {
    overlay_visible: false,
    is_playing: true,
    playback_mode: PlaybackMode::VoiceSync,
    wpm: 165,
    click_through: true,
    mic_muted: true,
    webcam_mode: WebcamMode::Pip,
    current_token_idx: 42,
    script_path: Some(PathBuf::from("/tmp/\"quoted\"\\script\n1.md")),
  };
  shared.update(updated.clone());
  assert_eq!(shared.snapshot(), updated);

  let json_with_path = shared.to_json();
  assert!(json_with_path.contains("\"overlay_visible\":false"));
  assert!(json_with_path.contains("\"is_playing\":true"));
  assert!(json_with_path.contains("\"playback_mode\":\"voice_sync\""));
  assert!(json_with_path.contains("\"wpm\":165"));
  assert!(json_with_path.contains("\"click_through\":true"));
  assert!(json_with_path.contains("\"mic_muted\":true"));
  assert!(json_with_path.contains("\"webcam_mode\":\"pip\""));
  assert!(json_with_path.contains("\"current_token_idx\":42"));
  let mut detached_snap = updated.clone();
  detached_snap.webcam_mode = WebcamMode::Detached;
  shared.update(detached_snap);
  assert!(shared.to_json().contains("\"webcam_mode\":\"detached\""));
}

#[test]
fn dbus_command_translator_validates_inputs_and_dispatches_actions() {
  assert_eq!(
    translate_set_webcam_mode("off").unwrap(),
    UiAction::SetWebcamMode(WebcamMode::Off)
  );
  assert_eq!(
    translate_set_webcam_mode("underlay").unwrap(),
    UiAction::SetWebcamMode(WebcamMode::Underlay)
  );
  assert_eq!(
    translate_set_webcam_mode("pip").unwrap(),
    UiAction::SetWebcamMode(WebcamMode::Pip)
  );
  assert_eq!(
    translate_set_webcam_mode("detached").unwrap(),
    UiAction::SetWebcamMode(WebcamMode::Detached)
  );
  assert!(matches!(
    translate_set_webcam_mode("invalid"),
    Err(IpcError::InvalidArgument(_))
  ));
  assert!(matches!(
    translate_set_webcam_mode(""),
    Err(IpcError::InvalidArgument(_))
  ));

  assert!(matches!(
    translate_jump_heading(0),
    Err(IpcError::InvalidArgument(_))
  ));
  assert_eq!(translate_jump_heading(1).unwrap(), UiAction::JumpHeading(1));
  assert_eq!(translate_jump_heading(3).unwrap(), UiAction::JumpHeading(3));

  assert!(matches!(
    translate_load_script(""),
    Err(IpcError::InvalidArgument(_))
  ));
  assert!(matches!(
    translate_load_script("   \t\n "),
    Err(IpcError::InvalidArgument(_))
  ));
  assert_eq!(
    translate_load_script("/tmp/episode-1.md").unwrap(),
    UiAction::LoadScriptFile(PathBuf::from("/tmp/episode-1.md"))
  );

  assert_eq!(translate_adjust_wpm(-15), UiAction::AdjustWpm(-15));
  assert_eq!(translate_adjust_wpm(20), UiAction::AdjustWpm(20));

  let (tx, rx) = calloop::channel::channel::<UiAction>();
  let status = Arc::new(SharedAppStatus::new(AppStatusSnapshot {
    overlay_visible: true,
    is_playing: true,
    playback_mode: PlaybackMode::ManualWpm,
    wpm: 150,
    click_through: false,
    mic_muted: false,
    webcam_mode: WebcamMode::Underlay,
    current_token_idx: 7,
    script_path: Some(PathBuf::from("/tmp/show.md")),
  }));
  let iface = ControlInterface::new(tx, status);

  iface.play().unwrap();
  iface.pause().unwrap();
  iface.toggle_play().unwrap();
  iface.reset().unwrap();
  iface.toggle_click_through().unwrap();
  iface.toggle_overlay().unwrap();
  iface.toggle_webcam().unwrap();
  iface.set_webcam_mode("off").unwrap();
  iface.set_webcam_mode("underlay").unwrap();
  iface.set_webcam_mode("pip").unwrap();
  assert!(iface.set_webcam_mode("bogus").is_err());
  assert!(iface.jump_heading(0).is_err());
  iface.jump_heading(2).unwrap();
  assert!(iface.load_script("").is_err());
  iface.load_script("/tmp/next.md").unwrap();
  iface.adjust_wpm(-15).unwrap();

  let status_json = iface.status();
  assert!(status_json.contains("\"webcam_mode\":\"underlay\""));
  assert!(status_json.contains("\"current_token_idx\":7"));

  let received: Vec<UiAction> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
  assert_eq!(
    received,
    vec![
      UiAction::SetPlaying(true),
      UiAction::SetPlaying(false),
      UiAction::TogglePlayPause,
      UiAction::Reset {
        with_countdown: true
      },
      UiAction::ToggleClickThrough,
      UiAction::ToggleOverlayVisible,
      UiAction::ToggleWebcam,
      UiAction::SetWebcamMode(WebcamMode::Off),
      UiAction::SetWebcamMode(WebcamMode::Underlay),
      UiAction::SetWebcamMode(WebcamMode::Pip),
      UiAction::JumpHeading(2),
      UiAction::LoadScriptFile(PathBuf::from("/tmp/next.md")),
      UiAction::AdjustWpm(-15),
    ]
  );
}

#[test]
fn run_ctl_command_against_unavailable_service_returns_clear_error_without_panicking() {
  let err_named = run_ctl_command_with_service(
    CtlSubcommand::Status,
    "org.kprompter.Control.UnavailableTest",
  )
  .expect_err("unowned service name must return Err(IpcError)");
  assert!(!err_named.to_string().trim().is_empty());

  assert!(matches!(
    run_ctl_command(CtlSubcommand::JumpHeading { index: 0 }),
    Err(IpcError::InvalidArgument(_))
  ));
  assert!(matches!(
    run_ctl_command(CtlSubcommand::Load {
      path: PathBuf::from("")
    }),
    Err(IpcError::InvalidArgument(_))
  ));

  if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
    && std::env::var_os("XDG_RUNTIME_DIR").is_none()
  {
    let err_default = run_ctl_command(CtlSubcommand::Status)
      .expect_err("unavailable session bus must return Err(IpcError)");
    assert!(!err_default.to_string().trim().is_empty());

    let (tx, _rx) = calloop::channel::channel::<UiAction>();
    let status = Arc::new(SharedAppStatus::default());
    assert!(DbusControlHandle::spawn(tx.clone(), status).is_err());
    assert!(GlobalShortcutsHandle::spawn(tx.clone()).is_err());

    let observed = Arc::new(std::sync::Mutex::new(Vec::<GlobalShortcutsEvent>::new()));
    let observed_cb = Arc::clone(&observed);
    let err = GlobalShortcutsHandle::spawn_with_status(tx, move |ev| {
      observed_cb.lock().unwrap().push(ev);
    })
    .expect_err("unavailable session bus must fail GlobalShortcutsHandle::spawn_with_status");
    assert!(matches!(err, IpcError::Portal(_)));
    assert!(
      observed.lock().unwrap().is_empty(),
      "startup failure must not emit post-ready GlobalShortcutsEvent"
    );
  }
}

#[test]
fn global_shortcuts_event_variants_preserve_reasons_and_equality() {
  let inactive = GlobalShortcutsEvent::Inactive("bind cancelled".to_string());
  let opened = GlobalShortcutsEvent::ConfigureOpened;
  let failed = GlobalShortcutsEvent::ConfigureFailed("portal v1 unsupported".to_string());

  assert_eq!(inactive.clone(), inactive);
  assert_ne!(inactive, opened);
  assert_ne!(opened, failed);
  assert!(format!("{inactive:?}").contains("bind cancelled"));
  assert!(format!("{failed:?}").contains("portal v1 unsupported"));
}

#[test]
fn portal_app_id_is_valid_and_app_id_error_hint_is_actionable() {
  use kprompter::ipc::PORTAL_APP_ID;
  use kprompter::ipc::global_shortcuts::format_shortcuts_portal_error;

  assert_eq!(PORTAL_APP_ID, "org.kprompter.Kprompter");
  assert!(ashpd::AppID::try_from(PORTAL_APP_ID).is_ok());

  let enriched = format_shortcuts_portal_error("an app id is required");
  assert!(enriched.contains("org.kprompter.Kprompter.desktop"));
  assert!(enriched.contains("kprompter ctl"));

  let other = format_shortcuts_portal_error("portal disconnected");
  assert_eq!(other, "portal disconnected");
}
