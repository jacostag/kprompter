use smithay_client_toolkit::compositor::{CompositorState, Region};
use smithay_client_toolkit::reexports::client::QueueHandle;
use smithay_client_toolkit::reexports::client::protocol::wl_surface;
use wayland_protocols_plasma::blur::client::org_kde_kwin_blur::OrgKdeKwinBlur;
use wayland_protocols_plasma::blur::client::org_kde_kwin_blur_manager::OrgKdeKwinBlurManager;

use crate::config::{ThemePreset, WebcamMode};

use super::WaylandApp;

/// Returns `true` when KWin frosted glass blur should be requested for the overlay surface.
///
/// Blur is enabled only when `frosted_blur` is turned on, the active theme uses a translucent
/// backdrop (`DarkTranslucent` or `Light`) with `background_opacity < 0.99`, and webcam underlay
/// mode is inactive.
pub fn should_enable_kwin_blur(
  frosted_blur: bool,
  theme: ThemePreset,
  background_opacity: f32,
  webcam_mode: WebcamMode,
) -> bool {
  frosted_blur
    && matches!(theme, ThemePreset::DarkTranslucent | ThemePreset::Light)
    && background_opacity.is_finite()
    && background_opacity < 0.99
    && webcam_mode != WebcamMode::Underlay
}

/// Tracks optional KDE Plasma `org_kde_kwin_blur` state for the overlay surface.
#[derive(Debug, Default)]
pub struct KwinBlurState {
  blur: Option<OrgKdeKwinBlur>,
  last_state: Option<(bool, (u32, u32))>,
}

impl KwinBlurState {
  /// Returns `true` when an `org_kde_kwin_blur` object is currently active on the surface.
  pub fn is_active(&self) -> bool {
    self.blur.is_some()
  }

  /// Synchronizes KWin blur state and logical region with `(enabled, logical_size)`.
  ///
  /// Safely no-ops when `manager` is `None` (non-KWin compositors) or when `(enabled, logical_size)`
  /// has not changed since the previous sync.
  pub fn sync(
    &mut self,
    manager: Option<&OrgKdeKwinBlurManager>,
    compositor: &CompositorState,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<WaylandApp>,
    enabled: bool,
    logical_size: (u32, u32),
  ) {
    let Some(manager) = manager else {
      if let Some(blur) = self.blur.take() {
        blur.release();
      }
      self.last_state = None;
      return;
    };

    let effective_enabled = enabled && logical_size.0 > 0 && logical_size.1 > 0;
    if !effective_enabled {
      if self.blur.is_some() {
        self.unset(Some(manager), surface);
        surface.commit();
      }
      self.last_state = Some((false, logical_size));
      return;
    }

    if self.last_state == Some((true, logical_size)) && self.blur.is_some() {
      return;
    }

    let blur = self
      .blur
      .get_or_insert_with(|| manager.create(surface, qh, ()));

    match Region::new(compositor) {
      Ok(region) => {
        let w = i32::try_from(logical_size.0).unwrap_or(i32::MAX);
        let h = i32::try_from(logical_size.1).unwrap_or(i32::MAX);
        region.add(0, 0, w, h);
        blur.set_region(Some(region.wl_region()));
      }
      Err(err) => {
        tracing::warn!("failed to allocate wl_region for KWin blur: {err}");
        blur.set_region(None);
      }
    }

    blur.commit();
    surface.commit();
    self.last_state = Some((true, logical_size));
  }

  /// Releases any active `org_kde_kwin_blur` handle and unsets blur on `surface`.
  pub fn unset(
    &mut self,
    manager: Option<&OrgKdeKwinBlurManager>,
    surface: &wl_surface::WlSurface,
  ) {
    if let Some(blur) = self.blur.take() {
      blur.release();
      if let Some(manager) = manager {
        manager.unset(surface);
      }
    }
    self.last_state = None;
  }
}

impl Drop for KwinBlurState {
  fn drop(&mut self) {
    if let Some(blur) = self.blur.take() {
      blur.release();
    }
  }
}
