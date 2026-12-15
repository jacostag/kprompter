/// Fractional Wayland surface scale represented in 1/120th increments (`wp_fractional_scale_v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FractionalScale {
  scale_120: u32,
}

impl Default for FractionalScale {
  fn default() -> Self {
    Self { scale_120: 120 }
  }
}

impl FractionalScale {
  /// Constructs a `FractionalScale` from a protocol `scale_120` value, defaulting `0` to `120` (1.0x).
  pub fn from_scale_120(scale_120: u32) -> Self {
    Self {
      scale_120: if scale_120 == 0 { 120 } else { scale_120 },
    }
  }

  /// Returns the raw scale value in 1/120th units.
  pub fn scale_120(&self) -> u32 {
    self.scale_120
  }

  /// Returns the floating-point scale multiplier (`scale_120 / 120.0`).
  pub fn scale_factor(&self) -> f32 {
    self.scale_120 as f32 / 120.0
  }

  /// Converts logical surface dimensions to rounded physical buffer pixels, clamped to at least `1×1`.
  pub fn logical_to_physical(&self, logical_w: u32, logical_h: u32) -> (u32, u32) {
    (
      scale_axis(logical_w, self.scale_120),
      scale_axis(logical_h, self.scale_120),
    )
  }
}

fn scale_axis(logical: u32, scale_120: u32) -> u32 {
  ((u64::from(logical) * u64::from(scale_120) + 60) / 120)
    .max(1)
    .min(u64::from(u32::MAX)) as u32
}
