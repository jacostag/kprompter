use crate::config::OverlayGeometry;

/// Active pointer drag or edge-resize gesture on the overlay surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DragMode {
  #[default]
  None,
  Move,
  ResizeLeft,
  ResizeRight,
  ResizeBottom,
  ResizeBottomLeft,
  ResizeBottomRight,
}

/// Frame-throttled manual drag and edge-resize controller for `wlr-layer-shell` overlays.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DragResizeController {
  mode: DragMode,
  last_pointer: (f64, f64),
  pending_dx: f64,
  pending_dy: f64,
  has_pending: bool,
  geom: OverlayGeometry,
}

impl DragResizeController {
  pub const MIN_WIDTH: u32 = 320;
  pub const MIN_HEIGHT: u32 = 160;
  pub const RESIZE_EDGE_PX: f64 = 8.0;

  /// Classifies a surface-local pointer coordinate into a move or resize-edge mode.
  pub fn hit_test_edge(&self, x: f64, y: f64, geom: OverlayGeometry) -> DragMode {
    let w = f64::from(geom.width);
    let h = f64::from(geom.height);
    if !(x >= 0.0 && x < w && y >= 0.0 && y < h) {
      return DragMode::None;
    }

    let edge = Self::RESIZE_EDGE_PX;
    let near_left = x < edge;
    let near_right = x >= (w - edge);
    let near_bottom = y >= (h - edge);

    match (near_bottom, near_left, near_right) {
      (true, true, false) => DragMode::ResizeBottomLeft,
      (true, false, true) => DragMode::ResizeBottomRight,
      (true, _, _) => DragMode::ResizeBottom,
      (false, true, false) => DragMode::ResizeLeft,
      (false, false, true) => DragMode::ResizeRight,
      (false, false, false) => DragMode::Move,
      (false, true, true) => DragMode::ResizeLeft,
    }
  }

  /// Returns true while a drag or resize gesture is currently active.
  pub fn is_active(&self) -> bool {
    self.mode != DragMode::None
  }

  /// Starts a drag or resize gesture from `pointer_xy` with the current `geom`.
  pub fn begin(&mut self, mode: DragMode, pointer_xy: (f64, f64), geom: OverlayGeometry) {
    self.mode = mode;
    self.last_pointer = pointer_xy;
    self.pending_dx = 0.0;
    self.pending_dy = 0.0;
    self.has_pending = false;
    self.geom = geom;
  }

  /// Ends the active drag or resize gesture and discards any un-flushed delta.
  pub fn end(&mut self) {
    self.mode = DragMode::None;
    self.pending_dx = 0.0;
    self.pending_dy = 0.0;
    self.has_pending = false;
  }

  /// Accumulates incremental pointer motion without mutating geometry until `flush_on_frame`.
  pub fn on_motion(&mut self, pointer_xy: (f64, f64)) {
    if !self.is_active() {
      return;
    }
    let dx = pointer_xy.0 - self.last_pointer.0;
    let dy = pointer_xy.1 - self.last_pointer.1;
    self.last_pointer = pointer_xy;
    if dx.is_finite() && dy.is_finite() {
      self.pending_dx += dx;
      self.pending_dy += dy;
      self.has_pending = true;
    }
  }

  /// Applies accumulated motion on a frame callback, clamping to `output_size`.
  pub fn flush_on_frame(&mut self, output_size: (u32, u32)) -> Option<OverlayGeometry> {
    if !self.is_active() || !self.has_pending {
      return None;
    }

    let dx = self.pending_dx.round() as i64;
    let dy = self.pending_dy.round() as i64;
    if dx == 0 && dy == 0 {
      return None;
    }
    self.pending_dx -= dx as f64;
    self.pending_dy -= dy as f64;
    self.has_pending = false;

    let mut next = self.geom;
    let (out_w, out_h) = output_size;
    let max_w = if out_w == 0 {
      i64::from(u32::MAX)
    } else {
      i64::from(out_w)
    };
    let max_h = if out_h == 0 {
      i64::from(u32::MAX)
    } else {
      i64::from(out_h)
    };
    let min_w = i64::from(Self::MIN_WIDTH).min(max_w.max(1));
    let min_h = i64::from(Self::MIN_HEIGHT).min(max_h.max(1));

    match self.mode {
      DragMode::None => return None,
      DragMode::Move => {
        next.horizontal_offset = (i64::from(next.horizontal_offset) + dx)
          .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        next.top_margin =
          (i64::from(next.top_margin) + dy).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
      }
      DragMode::ResizeLeft => {
        let (w, off) = resize_horizontal(next, dx, true, min_w, max_w);
        next.width = w;
        next.horizontal_offset = off;
      }
      DragMode::ResizeRight => {
        let (w, off) = resize_horizontal(next, dx, false, min_w, max_w);
        next.width = w;
        next.horizontal_offset = off;
      }
      DragMode::ResizeBottom => {
        next.height = (i64::from(next.height) + dy).clamp(min_h, max_h) as u32;
      }
      DragMode::ResizeBottomLeft => {
        let (w, off) = resize_horizontal(next, dx, true, min_w, max_w);
        next.width = w;
        next.horizontal_offset = off;
        next.height = (i64::from(next.height) + dy).clamp(min_h, max_h) as u32;
      }
      DragMode::ResizeBottomRight => {
        let (w, off) = resize_horizontal(next, dx, false, min_w, max_w);
        next.width = w;
        next.horizontal_offset = off;
        next.height = (i64::from(next.height) + dy).clamp(min_h, max_h) as u32;
      }
    }

    clamp_to_output(&mut next, output_size);

    if next == self.geom {
      self.pending_dx = 0.0;
      self.pending_dy = 0.0;
      return None;
    }

    self.geom = next;
    Some(next)
  }

  /// Resolves compositor configure dimensions, substituting `fallback` for any `0` axis.
  pub fn resolve_configure_size(configured: (u32, u32), fallback: OverlayGeometry) -> (u32, u32) {
    let w = if configured.0 == 0 {
      fallback.width
    } else {
      configured.0
    };
    let h = if configured.1 == 0 {
      fallback.height
    } else {
      configured.1
    };
    (w, h)
  }
}

fn resize_horizontal(
  geom: OverlayGeometry,
  dx: i64,
  from_left: bool,
  min_w: i64,
  max_w: i64,
) -> (u32, i32) {
  let old_w = i64::from(geom.width);
  let old_left = i64::from(geom.horizontal_offset) - old_w / 2;
  let old_right = old_left + old_w;

  let (new_w, new_offset) = if from_left {
    let w = (old_w - dx).clamp(min_w, max_w);
    let new_left = old_right - w;
    (w, new_left + w / 2)
  } else {
    let w = (old_w + dx).clamp(min_w, max_w);
    (w, old_left + w / 2)
  };

  (
    new_w as u32,
    new_offset.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
  )
}

fn clamp_to_output(geom: &mut OverlayGeometry, output_size: (u32, u32)) {
  let (out_w, out_h) = output_size;
  if out_h > 0 {
    let max_top = (i64::from(out_h) - i64::from(geom.height)).max(0);
    geom.top_margin = i64::from(geom.top_margin).clamp(0, max_top) as i32;
  } else {
    geom.top_margin = geom.top_margin.max(0);
  }

  if out_w > 0 {
    let max_horiz = (i64::from(out_w) - i64::from(geom.width)).max(0) / 2;
    geom.horizontal_offset = i64::from(geom.horizontal_offset).clamp(-max_horiz, max_horiz) as i32;
  }
}
