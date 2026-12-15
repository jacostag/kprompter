/// Integer rectangle in surface-local logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectI32 {
  pub x: i32,
  pub y: i32,
  pub width: i32,
  pub height: i32,
}

impl RectI32 {
  /// Returns true if `(x, y)` lies inside `[self.x, self.x + self.width) × [self.y, self.y + self.height)`.
  pub fn contains(&self, x: f64, y: f64) -> bool {
    if self.width <= 0 || self.height <= 0 {
      return false;
    }
    let x0 = f64::from(self.x);
    let y0 = f64::from(self.y);
    let x1 = f64::from(self.x.saturating_add(self.width));
    let y1 = f64::from(self.y.saturating_add(self.height));
    x >= x0 && x < x1 && y >= y0 && y < y1
  }
}

/// Manages Wayland `wl_surface` input-region state for interactive vs. click-through mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputRegionState {
  click_through: bool,
  hud_visible: bool,
}

impl InputRegionState {
  pub const CORNER_PILL_W: i32 = 28;
  pub const CORNER_PILL_H: i32 = 20;
  pub const HUD_HEIGHT: i32 = 44;
  pub const PILL_MARGIN: i32 = 6;

  /// Creates an input-region tracker starting in interactive (`false`) or click-through (`true`) mode.
  pub fn new(click_through: bool) -> Self {
    Self {
      click_through,
      hud_visible: false,
    }
  }

  /// Returns true when the overlay is currently in click-through mode.
  pub fn is_click_through(&self) -> bool {
    self.click_through
  }

  /// Returns true when the hover HUD bar should be visible.
  pub fn hud_visible(&self) -> bool {
    self.hud_visible
  }

  /// Resets transient pointer-hover HUD visibility (e.g., when the overlay surface is destroyed).
  pub fn reset_hover(&mut self) {
    self.hud_visible = false;
  }

  /// Computes the top-right corner pill rectangle clamped inside `(surface_w, surface_h)`.
  pub fn corner_pill_rect(surface_w: i32, surface_h: i32) -> RectI32 {
    let sw = surface_w.max(0);
    let sh = surface_h.max(0);
    if sw == 0 || sh == 0 {
      return RectI32 {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
      };
    }

    let width = Self::CORNER_PILL_W.min(sw);
    let height = Self::CORNER_PILL_H.min(sh);
    let x = (sw - width - Self::PILL_MARGIN).max(0);
    let y = Self::PILL_MARGIN.min(sh - height);

    RectI32 {
      x,
      y,
      width,
      height,
    }
  }

  /// Returns the top hover HUD rectangle clamped inside `(surface_w, surface_h)`.
  pub fn hud_strip_rect(surface_w: i32, surface_h: i32) -> RectI32 {
    let sw = surface_w.max(0);
    let sh = surface_h.max(0);
    RectI32 {
      x: 0,
      y: 0,
      width: sw,
      height: Self::HUD_HEIGHT.min(sh),
    }
  }

  /// Returns the `wl_region` rectangles that should currently accept pointer input.
  pub fn active_rects(&self, surface_w: i32, surface_h: i32) -> Vec<RectI32> {
    let sw = surface_w.max(0);
    let sh = surface_h.max(0);
    if !self.click_through {
      return vec![RectI32 {
        x: 0,
        y: 0,
        width: sw,
        height: sh,
      }];
    }
    if self.hud_visible {
      vec![Self::hud_strip_rect(sw, sh)]
    } else {
      vec![Self::corner_pill_rect(sw, sh)]
    }
  }

  /// Toggles click-through mode, collapsing any hover HUD expansion and returning the new region.
  pub fn toggle_click_through(&mut self, surface_w: i32, surface_h: i32) -> Vec<RectI32> {
    self.click_through = !self.click_through;
    self.hud_visible = false;
    self.active_rects(surface_w, surface_h)
  }

  /// Handles `wl_pointer::enter`, returning a new input region only if `wl_region` must change.
  pub fn on_pointer_enter(
    &mut self,
    x: f64,
    y: f64,
    surface_w: i32,
    surface_h: i32,
  ) -> Option<Vec<RectI32>> {
    if !self.click_through {
      self.hud_visible = true;
      return None;
    }

    if !self.hud_visible && Self::corner_pill_rect(surface_w, surface_h).contains(x, y) {
      self.hud_visible = true;
      return Some(self.active_rects(surface_w, surface_h));
    }

    None
  }

  /// Handles `wl_pointer::motion`, returning a new input region only if `wl_region` must change.
  pub fn on_pointer_motion(
    &mut self,
    x: f64,
    y: f64,
    surface_w: i32,
    surface_h: i32,
  ) -> Option<Vec<RectI32>> {
    if !self.click_through {
      self.hud_visible = true;
      return None;
    }

    if !self.hud_visible {
      if Self::corner_pill_rect(surface_w, surface_h).contains(x, y) {
        self.hud_visible = true;
        return Some(self.active_rects(surface_w, surface_h));
      }
      return None;
    }

    if !Self::hud_strip_rect(surface_w, surface_h).contains(x, y) {
      self.hud_visible = false;
      return Some(self.active_rects(surface_w, surface_h));
    }

    None
  }

  /// Handles `wl_pointer::leave`, returning a collapsed pill region when in click-through mode.
  pub fn on_pointer_leave(&mut self, surface_w: i32, surface_h: i32) -> Option<Vec<RectI32>> {
    if !self.click_through {
      self.hud_visible = false;
      return None;
    }

    if self.hud_visible {
      self.hud_visible = false;
      return Some(self.active_rects(surface_w, surface_h));
    }

    None
  }
}
