use kprompter::config::OverlayGeometry;
use kprompter::wayland::drag::{DragMode, DragResizeController};
use kprompter::wayland::fractional_scale::FractionalScale;
use kprompter::wayland::input_region::{InputRegionState, RectI32};

#[test]
fn click_through_keeps_corner_pill_and_expands_hud_on_pill_hover() {
  let mut state = InputRegionState::new(false); // interactive default
  assert_eq!(
    state.active_rects(780, 260),
    vec![RectI32 {
      x: 0,
      y: 0,
      width: 780,
      height: 260
    }]
  );

  let rects = state.toggle_click_through(780, 260);
  assert!(state.is_click_through());
  assert_eq!(rects.len(), 1);
  let pill = rects[0];
  assert_eq!((pill.width, pill.height), (28, 20));
  assert!(pill.x >= 0 && pill.x + pill.width <= 780);
  assert!(pill.y >= 0 && pill.y + pill.height <= 260);

  // Hovering the pill expands input region to include the HUD bar
  let expanded = state.on_pointer_enter((pill.x + 4) as f64, (pill.y + 4) as f64, 780, 260);
  assert!(expanded.is_some());
  assert!(state.hud_visible());

  // Pointer leave collapses back to the corner pill only
  let collapsed = state.on_pointer_leave(780, 260);
  assert_eq!(collapsed, Some(vec![pill]));
  assert!(!state.hud_visible());
}

#[test]
fn corner_pill_clamps_inside_tiny_and_zero_surfaces() {
  let tiny = InputRegionState::corner_pill_rect(20, 12);
  assert!(tiny.x >= 0 && tiny.y >= 0);
  assert!(tiny.width > 0 && tiny.height > 0);
  assert!(tiny.x + tiny.width <= 20);
  assert!(tiny.y + tiny.height <= 12);

  let tight_height = InputRegionState::corner_pill_rect(100, 22);
  assert_eq!((tight_height.width, tight_height.height), (28, 20));
  assert!(tight_height.y >= 0 && tight_height.y + tight_height.height <= 22);
  assert!(tight_height.x >= 0 && tight_height.x + tight_height.width <= 100);

  let zero = InputRegionState::corner_pill_rect(0, 0);
  assert_eq!(
    zero,
    RectI32 {
      x: 0,
      y: 0,
      width: 0,
      height: 0
    }
  );
}

#[test]
fn interactive_hover_tracks_hud_visibility_without_region_updates() {
  let mut state = InputRegionState::new(false);
  assert!(!state.hud_visible());

  assert_eq!(state.on_pointer_enter(100.0, 100.0, 780, 260), None);
  assert!(state.hud_visible());
  assert_eq!(state.on_pointer_motion(120.0, 120.0, 780, 260), None);
  assert!(state.hud_visible());
  assert_eq!(state.on_pointer_leave(780, 260), None);
  assert!(!state.hud_visible());
}

#[test]
fn click_through_motion_into_pill_expands_and_outside_hud_collapses() {
  let mut state = InputRegionState::new(true);
  let pill = InputRegionState::corner_pill_rect(780, 260);

  // Entering outside the pill in click-through mode keeps HUD collapsed
  assert_eq!(state.on_pointer_enter(10.0, 100.0, 780, 260), None);
  assert!(!state.hud_visible());

  // Moving onto the pill expands HUD
  let expanded = state.on_pointer_motion((pill.x + 1) as f64, (pill.y + 1) as f64, 780, 260);
  assert_eq!(
    expanded,
    Some(vec![RectI32 {
      x: 0,
      y: 0,
      width: 780,
      height: InputRegionState::HUD_HEIGHT,
    }])
  );
  assert!(state.hud_visible());

  // Moving within HUD keeps it open with no region change
  assert_eq!(state.on_pointer_motion(200.0, 20.0, 780, 260), None);
  assert!(state.hud_visible());

  // Moving below HUD collapses back to the pill
  let collapsed = state.on_pointer_motion(200.0, 120.0, 780, 260);
  assert_eq!(collapsed, Some(vec![pill]));
  assert!(!state.hud_visible());
}

#[test]
fn drag_throttles_to_frame_and_clamps_within_output_bounds() {
  let mut drag = DragResizeController::default();
  let start = OverlayGeometry {
    width: 780,
    height: 260,
    top_margin: 8,
    horizontal_offset: 0,
  };
  drag.begin(DragMode::Move, (100.0, 50.0), start);
  assert!(drag.is_active());
  drag.on_motion((140.0, 75.0));
  drag.on_motion((160.0, 90.0));
  let updated = drag
    .flush_on_frame((1920, 1080))
    .expect("pending drag produces update");
  assert_eq!(updated.horizontal_offset, 60);
  assert_eq!(updated.top_margin, 48);
  assert!(
    drag.flush_on_frame((1920, 1080)).is_none(),
    "second flush without motion is a no-op"
  );

  // Clamps extreme negative top margin to 0
  drag.on_motion((160.0, -500.0));
  let clamped = drag.flush_on_frame((1920, 1080)).unwrap();
  assert_eq!(clamped.top_margin, 0);

  drag.end();
  assert!(!drag.is_active());
  drag.on_motion((200.0, 200.0));
  assert!(drag.flush_on_frame((1920, 1080)).is_none());

  // Subpixel increments accumulate across frames until they cross 0.5px
  drag.begin(DragMode::Move, (10.0, 10.0), start);
  drag.on_motion((10.4, 10.0));
  assert!(drag.flush_on_frame((1920, 1080)).is_none());
  drag.on_motion((10.8, 10.0));
  let subpixel = drag.flush_on_frame((1920, 1080)).unwrap();
  assert_eq!(subpixel.horizontal_offset, 1);
}

#[test]
fn hit_test_edge_and_resize_clamping() {
  let mut drag = DragResizeController::default();
  let geom = OverlayGeometry {
    width: 780,
    height: 260,
    top_margin: 20,
    horizontal_offset: 0,
  };

  assert_eq!(drag.hit_test_edge(-1.0, 10.0, geom), DragMode::None);
  assert_eq!(drag.hit_test_edge(400.0, 100.0, geom), DragMode::Move);
  assert_eq!(drag.hit_test_edge(2.0, 100.0, geom), DragMode::ResizeLeft);
  assert_eq!(
    drag.hit_test_edge(776.0, 100.0, geom),
    DragMode::ResizeRight
  );
  assert_eq!(
    drag.hit_test_edge(400.0, 256.0, geom),
    DragMode::ResizeBottom
  );
  assert_eq!(
    drag.hit_test_edge(3.0, 256.0, geom),
    DragMode::ResizeBottomLeft
  );
  assert_eq!(
    drag.hit_test_edge(775.0, 256.0, geom),
    DragMode::ResizeBottomRight
  );

  // ResizeBottomRight shrinks below min -> clamps to MIN_WIDTH x MIN_HEIGHT
  drag.begin(DragMode::ResizeBottomRight, (775.0, 256.0), geom);
  drag.on_motion((100.0, 50.0));
  let shrunk = drag.flush_on_frame((1920, 1080)).unwrap();
  assert_eq!(shrunk.width, DragResizeController::MIN_WIDTH);
  assert_eq!(shrunk.height, DragResizeController::MIN_HEIGHT);

  // ResizeBottomLeft expands hugely -> clamps to output size
  drag.begin(DragMode::ResizeBottomLeft, (3.0, 256.0), geom);
  drag.on_motion((-3000.0, 2000.0));
  let expanded = drag.flush_on_frame((1920, 1080)).unwrap();
  assert_eq!(expanded.width, 1920);
  assert_eq!(expanded.height, 1080);
  assert_eq!(expanded.top_margin, 0);
  assert_eq!(expanded.horizontal_offset, 0);
}

#[test]
fn zero_configure_falls_back_to_saved_geometry_and_fractional_scale_rounds_cleanly() {
  let fallback = OverlayGeometry {
    width: 780,
    height: 260,
    top_margin: 8,
    horizontal_offset: 0,
  };
  assert_eq!(
    DragResizeController::resolve_configure_size((0, 0), fallback),
    (780, 260)
  );
  assert_eq!(
    DragResizeController::resolve_configure_size((0, 320), fallback),
    (780, 320)
  );
  assert_eq!(
    DragResizeController::resolve_configure_size((900, 0), fallback),
    (900, 260)
  );
  assert_eq!(
    DragResizeController::resolve_configure_size((900, 300), fallback),
    (900, 300)
  );

  let scale = FractionalScale::from_scale_120(150); // 125%
  assert!((scale.scale_factor() - 1.25).abs() < 1e-4);
  assert_eq!(scale.logical_to_physical(780, 260), (975, 325));
  assert_eq!(scale.logical_to_physical(0, 0), (1, 1));

  let default_scale = FractionalScale::from_scale_120(0);
  assert!((default_scale.scale_factor() - 1.0).abs() < 1e-4);
  assert_eq!(default_scale.logical_to_physical(780, 260), (780, 260));
}

#[test]
fn reset_hover_clears_hud_visibility_without_changing_click_through_mode() {
  let mut click_through = InputRegionState::new(true);
  let pill = InputRegionState::corner_pill_rect(780, 260);
  let _ = click_through.on_pointer_enter((pill.x + 2) as f64, (pill.y + 2) as f64, 780, 260);
  assert!(click_through.hud_visible());
  click_through.reset_hover();
  assert!(!click_through.hud_visible());
  assert!(click_through.is_click_through());
  assert_eq!(click_through.active_rects(780, 260), vec![pill]);

  let mut interactive = InputRegionState::new(false);
  let _ = interactive.on_pointer_enter(100.0, 100.0, 780, 260);
  assert!(interactive.hud_visible());
  interactive.reset_hover();
  assert!(!interactive.hud_visible());
  assert!(!interactive.is_click_through());
}
