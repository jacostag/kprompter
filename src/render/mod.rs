pub mod egui_bridge;
pub mod overlay;

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use thiserror::Error;
pub use wgpu::rwh::{RawDisplayHandle, RawWindowHandle};

/// Errors produced by `wgpu` initialization, surface configuration, or frame rendering.
#[derive(Debug, Error)]
pub enum RenderError {
  #[error("no suitable Vulkan or GL GPU adapter found")]
  NoAdapter,
  #[error("failed to request GPU device: {0}")]
  RequestDevice(#[from] wgpu::RequestDeviceError),
  #[error("failed to create surface: {0}")]
  CreateSurface(#[from] wgpu::CreateSurfaceError),
  #[error("surface is incompatible with the selected GPU adapter")]
  SurfaceUnsupported,
  #[error("surface configuration is outdated")]
  SurfaceOutdated,
  #[error("surface lost and must be recreated")]
  SurfaceLost,
  #[error("surface validation error occurred")]
  SurfaceValidation,
  #[error("failed to prepare glyph layout: {0}")]
  TextPrepare(#[from] glyphon::PrepareError),
  #[error("failed to render glyphs: {0}")]
  TextRender(#[from] glyphon::RenderError),
}

/// Shared `wgpu` instance, adapter, device, and queue reused across overlay and setup windows.
#[derive(Debug)]
pub struct WgpuContext {
  pub instance: wgpu::Instance,
  pub adapter: wgpu::Adapter,
  pub device: wgpu::Device,
  pub queue: wgpu::Queue,
}

/// Configured Wayland `wgpu::Surface` paired with its active [`wgpu::SurfaceConfiguration`].
#[derive(Debug)]
pub struct ConfiguredSurface {
  pub surface: wgpu::Surface<'static>,
  pub config: wgpu::SurfaceConfiguration,
}

impl WgpuContext {
  /// Creates a shared GPU context using Vulkan with GL fallback.
  pub fn new() -> Result<Self, RenderError> {
    Self::new_internal(None)
  }

  /// Creates a shared GPU context bound to a platform display handle for Wayland Vulkan/GLES support.
  ///
  /// The caller must ensure that the underlying display referenced by `raw_display` remains valid
  /// until this [`WgpuContext`] is dropped.
  pub fn new_with_display(raw_display: RawDisplayHandle) -> Result<Self, RenderError> {
    Self::new_internal(Some(raw_display))
  }

  fn new_internal(raw_display: Option<RawDisplayHandle>) -> Result<Self, RenderError> {
    let mut desc = wgpu::InstanceDescriptor {
      backends: wgpu::Backends::VULKAN | wgpu::Backends::GL,
      ..wgpu::InstanceDescriptor::new_without_display_handle()
    };
    if let Some(raw) = raw_display {
      desc.display = Some(Box::new(RawDisplayWrapper(raw)));
    }
    let instance = wgpu::Instance::new(desc);

    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
      power_preference: wgpu::PowerPreference::LowPower,
      compatible_surface: None,
      force_fallback_adapter: false,
      ..Default::default()
    }))
    .map_err(|_| RenderError::NoAdapter)?;

    let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
      label: Some("kprompter_wgpu_device"),
      required_features: wgpu::Features::empty(),
      required_limits: limits,
      experimental_features: wgpu::ExperimentalFeatures::disabled(),
      memory_hints: wgpu::MemoryHints::MemoryUsage,
      trace: wgpu::Trace::Off,
    }))?;

    Ok(Self {
      instance,
      adapter,
      device,
      queue,
    })
  }

  /// Creates and configures a premultiplied, vsync-locked (`Fifo`) surface from raw Wayland handles.
  ///
  /// The caller must ensure that the underlying Wayland display and surface referenced by
  /// `raw_display` and `raw_window` remain valid until the returned [`ConfiguredSurface`] is dropped.
  pub fn create_surface(
    &self,
    raw_display: RawDisplayHandle,
    raw_window: RawWindowHandle,
    phys_w: u32,
    phys_h: u32,
  ) -> Result<ConfiguredSurface, RenderError> {
    // SAFETY: Caller guarantees raw Wayland display and window handles outlive ConfiguredSurface.
    let surface = unsafe {
      self
        .instance
        .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
          raw_display_handle: Some(raw_display),
          raw_window_handle: raw_window,
        })
    }?;

    let caps = surface.get_capabilities(&self.adapter);
    if caps.formats.is_empty() || caps.present_modes.is_empty() || caps.alpha_modes.is_empty() {
      return Err(RenderError::SurfaceUnsupported);
    }

    let format = select_surface_format(&caps.formats);
    let alpha_mode = select_alpha_mode(&caps.alpha_modes);
    let present_mode = select_present_mode(&caps.present_modes);

    let config = wgpu::SurfaceConfiguration {
      usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
      format,
      color_space: wgpu::SurfaceColorSpace::Auto,
      width: phys_w.max(1),
      height: phys_h.max(1),
      present_mode,
      desired_maximum_frame_latency: 2,
      alpha_mode,
      view_formats: vec![],
    };
    surface.configure(&self.device, &config);

    Ok(ConfiguredSurface { surface, config })
  }
}

impl ConfiguredSurface {
  /// Returns the active surface pixel format.
  pub fn format(&self) -> wgpu::TextureFormat {
    self.config.format
  }

  /// Returns the configured physical surface dimensions `(width, height)`.
  pub fn size(&self) -> (u32, u32) {
    (self.config.width, self.config.height)
  }

  /// Resizes and reconfigures the surface if `phys_w` or `phys_h` changed (ignoring zeros).
  pub fn resize(&mut self, ctx: &WgpuContext, phys_w: u32, phys_h: u32) {
    if phys_w == 0 || phys_h == 0 {
      return;
    }
    if self.config.width == phys_w && self.config.height == phys_h {
      return;
    }
    self.config.width = phys_w;
    self.config.height = phys_h;
    self.surface.configure(&ctx.device, &self.config);
  }

  /// Re-applies the stored surface configuration (e.g. after `Outdated` or `Suboptimal`).
  pub fn reconfigure(&self, ctx: &WgpuContext) {
    self.surface.configure(&ctx.device, &self.config);
  }
}

/// Selects a non-sRGB surface format when supported so `glyphon` and `egui-wgpu` share sRGB blending cleanly.
pub(crate) fn select_surface_format(formats: &[wgpu::TextureFormat]) -> wgpu::TextureFormat {
  let preferred = [
    wgpu::TextureFormat::Bgra8Unorm,
    wgpu::TextureFormat::Rgba8Unorm,
  ];
  for fmt in preferred {
    if formats.contains(&fmt) {
      return fmt;
    }
  }
  formats
    .iter()
    .copied()
    .find(|f| !f.is_srgb())
    .unwrap_or(formats[0])
}

/// Explicitly prefers `PreMultiplied` alpha compositing for clean Wayland transparency.
pub(crate) fn select_alpha_mode(modes: &[wgpu::CompositeAlphaMode]) -> wgpu::CompositeAlphaMode {
  if modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
    wgpu::CompositeAlphaMode::PreMultiplied
  } else if modes.contains(&wgpu::CompositeAlphaMode::Inherit) {
    wgpu::CompositeAlphaMode::Inherit
  } else {
    modes[0]
  }
}

/// Explicitly selects `PresentMode::Fifo` for vsync-locked frame pacing.
pub(crate) fn select_present_mode(modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
  if modes.contains(&wgpu::PresentMode::Fifo) {
    wgpu::PresentMode::Fifo
  } else {
    modes[0]
  }
}

#[derive(Debug)]
struct RawDisplayWrapper(RawDisplayHandle);

// SAFETY: Caller of `WgpuContext::new_with_display` guarantees the underlying platform display
// handle remains valid for the lifetime of `WgpuContext` and is safe to pass to GPU backends.
unsafe impl Send for RawDisplayWrapper {}
// SAFETY: Same display-lifetime guarantee as `Send` for `RawDisplayWrapper`.
unsafe impl Sync for RawDisplayWrapper {}

impl wgpu::rwh::HasDisplayHandle for RawDisplayWrapper {
  fn display_handle(&self) -> Result<wgpu::rwh::DisplayHandle<'_>, wgpu::rwh::HandleError> {
    // SAFETY: Caller guarantees `self.0` outlives `WgpuContext`.
    Ok(unsafe { wgpu::rwh::DisplayHandle::borrow_raw(self.0) })
  }
}

pub(crate) fn block_on<F: Future>(fut: F) -> F::Output {
  struct ThreadWaker(Thread);
  impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
      self.0.unpark();
    }
  }

  let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
  let mut cx = Context::from_waker(&waker);
  let mut pinned = pin!(fut);
  loop {
    match pinned.as_mut().poll(&mut cx) {
      Poll::Ready(val) => return val,
      Poll::Pending => thread::park(),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn surface_selection_prefers_premultiplied_fifo_and_unorm() {
    let formats = [
      wgpu::TextureFormat::Bgra8UnormSrgb,
      wgpu::TextureFormat::Bgra8Unorm,
      wgpu::TextureFormat::Rgba8Unorm,
    ];
    assert_eq!(
      select_surface_format(&formats),
      wgpu::TextureFormat::Bgra8Unorm
    );

    let alphas = [
      wgpu::CompositeAlphaMode::Opaque,
      wgpu::CompositeAlphaMode::PreMultiplied,
      wgpu::CompositeAlphaMode::Inherit,
    ];
    assert_eq!(
      select_alpha_mode(&alphas),
      wgpu::CompositeAlphaMode::PreMultiplied
    );

    let presents = [
      wgpu::PresentMode::Immediate,
      wgpu::PresentMode::Mailbox,
      wgpu::PresentMode::Fifo,
    ];
    assert_eq!(select_present_mode(&presents), wgpu::PresentMode::Fifo);
  }
}
