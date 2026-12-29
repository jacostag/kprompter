pub mod egui_bridge;
pub mod overlay;
pub mod webcam;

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
  #[error("failed to configure GPU surface: {0}")]
  SurfaceConfigure(String),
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
    let backends =
      wgpu::Backends::from_env().unwrap_or(wgpu::Backends::VULKAN | wgpu::Backends::GL);
    let mut desc = wgpu::InstanceDescriptor {
      backends,
      ..wgpu::InstanceDescriptor::new_without_display_handle()
    };
    if let Some(raw) = raw_display {
      desc.display = Some(Box::new(RawDisplayWrapper(raw)));
    }
    let instance = wgpu::Instance::new(desc);

    let power_preference =
      wgpu::PowerPreference::from_env().unwrap_or_else(default_power_preference);
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
      power_preference,
      compatible_surface: None,
      force_fallback_adapter: false,
      ..Default::default()
    }))
    .map_err(|_| RenderError::NoAdapter)?;

    let info = adapter.get_info();
    tracing::info!(
      adapter = %info.name,
      backend = ?info.backend,
      device_type = ?info.device_type,
      driver = %info.driver,
      "selected GPU adapter"
    );

    let (device, queue) = request_device_for_adapter(&adapter)?;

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
    Self::create_surface_on(
      &self.instance,
      &self.adapter,
      &self.device,
      raw_display,
      raw_window,
      phys_w,
      phys_h,
      false,
    )
  }

  /// Creates and configures an opaque interactive `wgpu` surface (Opaque alpha, Mailbox preferred,
  /// `desired_maximum_frame_latency = 2`) for low-latency resizing of Settings and Camera windows.
  pub fn create_opaque_surface(
    &self,
    raw_display: RawDisplayHandle,
    raw_window: RawWindowHandle,
    phys_w: u32,
    phys_h: u32,
  ) -> Result<ConfiguredSurface, RenderError> {
    Self::create_surface_on(
      &self.instance,
      &self.adapter,
      &self.device,
      raw_display,
      raw_window,
      phys_w,
      phys_h,
      true,
    )
  }

  /// Creates and configures a surface on the active adapter, falling back to another compatible
  /// adapter if initial swapchain configuration fails (e.g. hybrid-GPU Wayland PRIME mismatch).
  ///
  /// Returns `(surface, adapter_switched)`. Only attempts adapter switching when `allow_adapter_switch`
  /// is `true` (i.e. no other live surfaces share `self.device`).
  pub fn create_surface_with_fallback(
    &mut self,
    raw_display: RawDisplayHandle,
    raw_window: RawWindowHandle,
    phys_w: u32,
    phys_h: u32,
    allow_adapter_switch: bool,
  ) -> Result<(ConfiguredSurface, bool), RenderError> {
    match self.create_surface(raw_display, raw_window, phys_w, phys_h) {
      Ok(configured) => Ok((configured, false)),
      Err(primary_err) if allow_adapter_switch => {
        let failed_info = self.adapter.get_info();
        tracing::warn!(
          adapter = %failed_info.name,
          backend = ?failed_info.backend,
          error = %primary_err,
          "surface configuration failed on primary GPU adapter; probing fallback adapters"
        );

        let backends =
          wgpu::Backends::from_env().unwrap_or(wgpu::Backends::VULKAN | wgpu::Backends::GL);
        let adapters = block_on(self.instance.enumerate_adapters(backends));
        let mut order: Vec<usize> = (0..adapters.len()).collect();
        order.sort_by_key(|&idx| {
          let info = adapters[idx].get_info();
          (adapter_priority_rank(info.backend, info.device_type), idx)
        });

        let mut last_err = primary_err;
        for idx in order {
          let candidate = &adapters[idx];
          let cand_info = candidate.get_info();
          if adapter_matches(&cand_info, &failed_info) {
            continue;
          }
          let Ok((device, queue)) = request_device_for_adapter(candidate) else {
            continue;
          };
          match Self::create_surface_on(
            &self.instance,
            candidate,
            &device,
            raw_display,
            raw_window,
            phys_w,
            phys_h,
            false,
          ) {
            Ok(configured) => {
              tracing::info!(
                adapter = %cand_info.name,
                backend = ?cand_info.backend,
                device_type = ?cand_info.device_type,
                driver = %cand_info.driver,
                "switched to fallback GPU adapter for Wayland surface"
              );
              self.adapter = candidate.clone();
              self.device = device;
              self.queue = queue;
              return Ok((configured, true));
            }
            Err(err) => {
              tracing::warn!(
                adapter = %cand_info.name,
                backend = ?cand_info.backend,
                error = %err,
                "fallback GPU adapter failed surface configuration"
              );
              last_err = err;
            }
          }
        }
        Err(last_err)
      }
      Err(err) => Err(err),
    }
  }

  #[allow(clippy::too_many_arguments)]
  fn create_surface_on(
    instance: &wgpu::Instance,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    raw_display: RawDisplayHandle,
    raw_window: RawWindowHandle,
    phys_w: u32,
    phys_h: u32,
    opaque_interactive: bool,
  ) -> Result<ConfiguredSurface, RenderError> {
    // SAFETY: Caller guarantees raw Wayland display and window handles outlive ConfiguredSurface.
    let surface = unsafe {
      instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: Some(raw_display),
        raw_window_handle: raw_window,
      })
    }?;

    let caps = surface.get_capabilities(adapter);
    if caps.formats.is_empty() || caps.present_modes.is_empty() || caps.alpha_modes.is_empty() {
      return Err(RenderError::SurfaceUnsupported);
    }

    let format = select_surface_format(&caps.formats);
    let (alpha_mode, present_mode, desired_maximum_frame_latency) = if opaque_interactive {
      (
        select_opaque_alpha_mode(&caps.alpha_modes),
        select_interactive_present_mode(&caps.present_modes),
        2,
      )
    } else {
      (
        select_alpha_mode(&caps.alpha_modes),
        select_present_mode(&caps.present_modes),
        2,
      )
    };

    tracing::debug!(
      opaque_interactive,
      phys_w,
      phys_h,
      ?format,
      ?alpha_mode,
      ?present_mode,
      desired_maximum_frame_latency,
      "configuring wgpu surface"
    );

    let config = wgpu::SurfaceConfiguration {
      usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
      format,
      color_space: wgpu::SurfaceColorSpace::Auto,
      width: phys_w.max(1),
      height: phys_h.max(1),
      present_mode,
      desired_maximum_frame_latency,
      alpha_mode,
      view_formats: vec![],
    };
    configure_surface_checked(device, &surface, &config)?;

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
  ///
  /// Uses a direct non-blocking `surface.configure` on the already-validated adapter/surface to
  /// avoid per-frame `push_error_scope`/`block_on` GPU sync stalls during interactive mouse resize.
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

/// Preserves the Vulkan loader / `VK_LAYER_MESA_device_select` compositor-primary GPU order
/// rather than forcing `IntegratedGpu` ahead of a compositor running on a discrete GPU.
pub(crate) fn default_power_preference() -> wgpu::PowerPreference {
  wgpu::PowerPreference::None
}

/// Priority rank for fallback adapter probing: hardware Vulkan (keeping native loader order) -> GL -> CPU.
pub(crate) fn adapter_priority_rank(backend: wgpu::Backend, device_type: wgpu::DeviceType) -> u8 {
  match (backend, device_type) {
    (wgpu::Backend::Vulkan, wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu) => 0,
    (wgpu::Backend::Vulkan, wgpu::DeviceType::Other | wgpu::DeviceType::VirtualGpu) => 1,
    (wgpu::Backend::Gl, _) => 2,
    (_, wgpu::DeviceType::Cpu) => 3,
    _ => 4,
  }
}

fn adapter_matches(a: &wgpu::AdapterInfo, b: &wgpu::AdapterInfo) -> bool {
  a.backend == b.backend
    && a.vendor == b.vendor
    && a.device == b.device
    && a.name == b.name
    && a.device_pci_bus_id == b.device_pci_bus_id
}

fn request_device_for_adapter(
  adapter: &wgpu::Adapter,
) -> Result<(wgpu::Device, wgpu::Queue), wgpu::RequestDeviceError> {
  let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits());
  block_on(adapter.request_device(&wgpu::DeviceDescriptor {
    label: Some("kprompter_wgpu_device"),
    required_features: wgpu::Features::empty(),
    required_limits: limits,
    experimental_features: wgpu::ExperimentalFeatures::disabled(),
    memory_hints: wgpu::MemoryHints::MemoryUsage,
    trace: wgpu::Trace::Off,
  }))
}

fn configure_surface_checked(
  device: &wgpu::Device,
  surface: &wgpu::Surface<'_>,
  config: &wgpu::SurfaceConfiguration,
) -> Result<(), RenderError> {
  let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
  let internal_scope = device.push_error_scope(wgpu::ErrorFilter::Internal);
  let validation_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);

  surface.configure(device, config);

  let val_err = block_on(validation_scope.pop());
  let int_err = block_on(internal_scope.pop());
  let oom_err = block_on(oom_scope.pop());

  if let Some(err) = oom_err.or(int_err).or(val_err) {
    return Err(RenderError::SurfaceConfigure(err.to_string()));
  }
  Ok(())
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

/// Explicitly prefers `Opaque` alpha compositing so KWin uses its opaque fast path for solid windows.
pub(crate) fn select_opaque_alpha_mode(
  modes: &[wgpu::CompositeAlphaMode],
) -> wgpu::CompositeAlphaMode {
  if modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
    wgpu::CompositeAlphaMode::Opaque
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

/// Prefers non-blocking `PresentMode::Mailbox` for low-latency interactive window resizing,
/// falling back cleanly to `PresentMode::Fifo`.
pub(crate) fn select_interactive_present_mode(modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
  if modes.contains(&wgpu::PresentMode::Mailbox) {
    wgpu::PresentMode::Mailbox
  } else if modes.contains(&wgpu::PresentMode::Fifo) {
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

  #[test]
  fn opaque_interactive_surface_selection_prefers_opaque_and_mailbox_with_fallbacks() {
    let alphas = [
      wgpu::CompositeAlphaMode::PreMultiplied,
      wgpu::CompositeAlphaMode::Opaque,
      wgpu::CompositeAlphaMode::Inherit,
    ];
    assert_eq!(
      select_opaque_alpha_mode(&alphas),
      wgpu::CompositeAlphaMode::Opaque
    );
    assert_eq!(
      select_opaque_alpha_mode(&[
        wgpu::CompositeAlphaMode::PreMultiplied,
        wgpu::CompositeAlphaMode::Inherit,
      ]),
      wgpu::CompositeAlphaMode::Inherit
    );

    let presents = [
      wgpu::PresentMode::Immediate,
      wgpu::PresentMode::Fifo,
      wgpu::PresentMode::Mailbox,
    ];
    assert_eq!(
      select_interactive_present_mode(&presents),
      wgpu::PresentMode::Mailbox
    );
    assert_eq!(
      select_interactive_present_mode(&[wgpu::PresentMode::Immediate, wgpu::PresentMode::Fifo]),
      wgpu::PresentMode::Fifo
    );
  }

  #[test]
  fn default_power_preference_preserves_compositor_primary_gpu_order() {
    assert_eq!(default_power_preference(), wgpu::PowerPreference::None);
  }

  #[test]
  fn adapter_candidate_ordering_prefers_vulkan_hardware_in_loader_order_then_gl_then_cpu() {
    let candidates = [
      (wgpu::Backend::Gl, wgpu::DeviceType::Other),
      (wgpu::Backend::Vulkan, wgpu::DeviceType::Cpu),
      (wgpu::Backend::Vulkan, wgpu::DeviceType::DiscreteGpu),
      (wgpu::Backend::Vulkan, wgpu::DeviceType::IntegratedGpu),
    ];
    let mut indices: Vec<usize> = (0..candidates.len()).collect();
    indices.sort_by_key(|&i| (adapter_priority_rank(candidates[i].0, candidates[i].1), i));
    // Vulkan hardware adapters keep their native loader order (index 2 then 3),
    // followed by GL (index 0) and software/CPU Vulkan (index 1).
    assert_eq!(indices, vec![2, 3, 0, 1]);
  }
}
