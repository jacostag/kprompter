use std::time::{Duration, Instant};

use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers as SctkModifiers};
use smithay_client_toolkit::seat::pointer::{
  AxisScroll, BTN_BACK, BTN_EXTRA, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE,
  CursorIcon as SctkCursorIcon,
};

use crate::render::WgpuContext;

/// Prepared per-frame `egui` tessellation and GPU upload payload for split-pass rendering.
pub struct PreparedEguiFrame {
  paint_jobs: Vec<egui::ClippedPrimitive>,
  screen_desc: egui_wgpu::ScreenDescriptor,
  textures_to_free: Vec<egui::TextureId>,
  extra_cmds: Vec<wgpu::CommandBuffer>,
}

impl PreparedEguiFrame {
  /// Takes any auxiliary command buffers produced by `egui-wgpu` prepare callbacks.
  pub fn take_extra_cmds(&mut self) -> Vec<wgpu::CommandBuffer> {
    std::mem::take(&mut self.extra_cmds)
  }
}

/// Self-contained `egui` context + `egui_wgpu::Renderer` bridge for an active Wayland surface.
pub struct EguiSurfaceBridge {
  egui_ctx: egui::Context,
  renderer: egui_wgpu::Renderer,
  pending_events: Vec<egui::Event>,
  pending_free_textures: Vec<egui::TextureId>,
  modifiers: egui::Modifiers,
  pointer_pos: Option<(f32, f32)>,
  focused: bool,
  start_time: Instant,
  last_platform_output: egui::PlatformOutput,
  last_repaint_delay: Duration,
}

impl EguiSurfaceBridge {
  /// Creates a new `egui` context and GPU renderer targeting `format`.
  pub fn new(ctx: &WgpuContext, format: wgpu::TextureFormat) -> Self {
    let egui_ctx = egui::Context::default();
    let renderer =
      egui_wgpu::Renderer::new(&ctx.device, format, egui_wgpu::RendererOptions::default());
    Self {
      egui_ctx,
      renderer,
      pending_events: Vec::new(),
      pending_free_textures: Vec::new(),
      modifiers: egui::Modifiers::NONE,
      pointer_pos: None,
      focused: false,
      start_time: Instant::now(),
      last_platform_output: egui::PlatformOutput::default(),
      last_repaint_delay: Duration::MAX,
    }
  }

  /// Queues a logical pointer motion event.
  pub fn push_pointer_motion(&mut self, pos: (f32, f32)) {
    self.pointer_pos = Some(pos);
    self
      .pending_events
      .push(egui::Event::PointerMoved(egui::pos2(pos.0, pos.1)));
  }

  /// Notifies `egui` that the pointer left the surface.
  pub fn push_pointer_gone(&mut self) {
    self.pointer_pos = None;
    self.pending_events.push(egui::Event::PointerGone);
  }

  /// Queues a pointer button press or release event at `pos`.
  pub fn push_pointer_button(
    &mut self,
    pos: (f32, f32),
    button: egui::PointerButton,
    pressed: bool,
  ) {
    self.pointer_pos = Some(pos);
    self.pending_events.push(egui::Event::PointerButton {
      pos: egui::pos2(pos.0, pos.1),
      button,
      pressed,
      modifiers: self.modifiers,
    });
  }

  /// Queues a scroll wheel or touchpad scroll delta in `egui` units.
  pub fn push_scroll(&mut self, delta: (f32, f32), unit: egui::MouseWheelUnit) {
    self.pending_events.push(egui::Event::MouseWheel {
      unit,
      delta: egui::vec2(delta.0, delta.1),
      phase: egui::TouchPhase::Move,
      source: egui::MouseWheelSource::Unknown,
      modifiers: self.modifiers,
    });
  }

  /// Queues a translated key event and optional UTF-8 text input (excluding control characters).
  pub fn push_key(&mut self, key: egui::Key, pressed: bool, repeat: bool, text: Option<&str>) {
    self.pending_events.push(egui::Event::Key {
      key,
      physical_key: Some(key),
      pressed,
      repeat,
      modifiers: self.modifiers,
    });

    if pressed
      && !self.modifiers.ctrl
      && !self.modifiers.alt
      && !self.modifiers.command
      && let Some(utf8) = text
    {
      let filtered: String = utf8.chars().filter(|ch| !ch.is_control()).collect();
      if !filtered.is_empty() {
        self.pending_events.push(egui::Event::Text(filtered));
      }
    }
  }

  /// Translates and queues an SCTK [`KeyEvent`] along with clipboard copy/cut events.
  ///
  /// Returns `true` when the caller should asynchronously fetch the clipboard for a paste shortcut.
  pub fn push_sctk_key(&mut self, event: &KeyEvent, pressed: bool, repeat: bool) -> bool {
    if pressed && self.modifiers.ctrl && !self.modifiers.alt {
      if matches!(event.keysym, Keysym::c | Keysym::C) {
        self.pending_events.push(egui::Event::Copy);
      } else if matches!(event.keysym, Keysym::x | Keysym::X) {
        self.pending_events.push(egui::Event::Cut);
      } else if matches!(event.keysym, Keysym::v | Keysym::V) {
        if let Some(key) = sctk_keysym_to_egui(event.keysym) {
          self.push_key(key, true, repeat, None);
        }
        return true;
      }
    }

    if pressed && matches!(event.keysym, Keysym::XF86_Copy) {
      self.pending_events.push(egui::Event::Copy);
    } else if pressed && matches!(event.keysym, Keysym::XF86_Cut) {
      self.pending_events.push(egui::Event::Cut);
    } else if pressed && matches!(event.keysym, Keysym::XF86_Paste) {
      return true;
    }

    if let Some(key) = sctk_keysym_to_egui(event.keysym) {
      self.push_key(key, pressed, repeat, event.utf8.as_deref());
    } else if pressed
      && !self.modifiers.ctrl
      && !self.modifiers.alt
      && !self.modifiers.command
      && let Some(utf8) = &event.utf8
    {
      let filtered: String = utf8.chars().filter(|ch| !ch.is_control()).collect();
      if !filtered.is_empty() {
        self.pending_events.push(egui::Event::Text(filtered));
      }
    }

    false
  }

  /// Queues a paste payload from the Wayland clipboard.
  pub fn push_paste(&mut self, text: String) {
    self.pending_events.push(egui::Event::Paste(text));
  }

  /// Updates active modifier state and notifies `egui`.
  pub fn set_modifiers(&mut self, modifiers: egui::Modifiers) {
    self.modifiers = modifiers;
    self
      .pending_events
      .push(egui::Event::ModifiersChanged(modifiers));
  }

  /// Updates window keyboard focus state and notifies `egui`.
  pub fn set_focused(&mut self, focused: bool) {
    self.focused = focused;
    self
      .pending_events
      .push(egui::Event::WindowFocused(focused));
  }

  /// Runs a UI pass, uploads font/image texture deltas, and stages vertex/index buffers on `encoder`.
  pub fn prepare_frame(
    &mut self,
    ctx: &WgpuContext,
    encoder: &mut wgpu::CommandEncoder,
    phys_size: (u32, u32),
    ppp: f32,
    ui_fn: impl FnMut(&egui::Context),
  ) -> PreparedEguiFrame {
    self.flush_freed_textures();

    let safe_ppp = if ppp.is_finite() && ppp > 0.0 {
      ppp
    } else {
      1.0
    };
    let phys_w = phys_size.0.max(1);
    let phys_h = phys_size.1.max(1);
    let logical_w = phys_w as f32 / safe_ppp;
    let logical_h = phys_h as f32 / safe_ppp;

    let mut raw_input = egui::RawInput {
      screen_rect: Some(egui::Rect::from_min_size(
        egui::Pos2::ZERO,
        egui::vec2(logical_w, logical_h),
      )),
      max_texture_side: Some(ctx.device.limits().max_texture_dimension_2d as usize),
      time: Some(self.start_time.elapsed().as_secs_f64()),
      events: std::mem::take(&mut self.pending_events),
      focused: self.focused,
      ..Default::default()
    };
    raw_input
      .viewports
      .entry(egui::ViewportId::ROOT)
      .or_default()
      .native_pixels_per_point = Some(safe_ppp);

    let mut full_output = self.egui_ctx.run_pass(raw_input, ui_fn);

    for (id, deltas) in std::mem::take(&mut full_output.textures_delta.set) {
      for delta in deltas {
        self
          .renderer
          .update_texture(&ctx.device, &ctx.queue, id, &delta);
      }
    }

    let paint_jobs = self
      .egui_ctx
      .tessellate(full_output.shapes, full_output.pixels_per_point);
    let screen_desc = egui_wgpu::ScreenDescriptor {
      size_in_pixels: [phys_w, phys_h],
      pixels_per_point: full_output.pixels_per_point,
    };

    let extra_cmds =
      self
        .renderer
        .update_buffers(&ctx.device, &ctx.queue, encoder, &paint_jobs, &screen_desc);

    self.last_platform_output = full_output.platform_output;
    self.last_repaint_delay = full_output
      .viewport_output
      .get(&egui::ViewportId::ROOT)
      .map_or(Duration::MAX, |v| v.repaint_delay);

    PreparedEguiFrame {
      paint_jobs,
      screen_desc,
      textures_to_free: std::mem::take(&mut full_output.textures_delta.free)
        .into_iter()
        .collect(),
      extra_cmds,
    }
  }

  /// Records `egui` draw calls into an active `'static` render pass.
  pub fn render_prepared(
    &self,
    rpass: &mut wgpu::RenderPass<'static>,
    prepared: &PreparedEguiFrame,
  ) {
    self
      .renderer
      .render(rpass, &prepared.paint_jobs, &prepared.screen_desc);
  }

  /// Marks `prepared.textures_to_free` for release once GPU submission has completed.
  pub fn finish_prepared(&mut self, prepared: PreparedEguiFrame) {
    self.pending_free_textures.extend(prepared.textures_to_free);
  }

  /// Frees any deferred textures retired in prior frames.
  pub fn flush_freed_textures(&mut self) {
    for id in self.pending_free_textures.drain(..) {
      self.renderer.free_texture(&id);
    }
  }

  /// Runs `ui_fn`, stages GPU uploads, and draws `egui` directly into `view` on `encoder`
  /// in a single render pass with `clear_color`.
  ///
  /// When `settle_layout` is `true` (e.g. on a window resize frame) and `egui` requests an
  /// immediate layout follow-up pass, runs one extra pass before tessellating so width-dependent
  /// widgets settle in the same frame without 1-frame layout jitter.
  #[allow(clippy::too_many_arguments)]
  pub fn paint_with_clear(
    &mut self,
    ctx: &WgpuContext,
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    phys_size: (u32, u32),
    ppp: f32,
    clear_color: wgpu::Color,
    settle_layout: bool,
    mut ui_fn: impl FnMut(&egui::Context),
  ) {
    let mut prepared =
      self.prepare_frame_inner(ctx, encoder, phys_size, ppp, settle_layout, &mut ui_fn);
    let extra_cmds = prepared.take_extra_cmds();
    if !extra_cmds.is_empty() {
      ctx.queue.submit(extra_cmds);
    }

    {
      let mut rpass = encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
          label: Some("kprompter_egui_pass"),
          color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
              load: wgpu::LoadOp::Clear(clear_color),
              store: wgpu::StoreOp::Store,
            },
          })],
          depth_stencil_attachment: None,
          timestamp_writes: None,
          occlusion_query_set: None,
          multiview_mask: None,
        })
        .forget_lifetime();

      self.render_prepared(&mut rpass, &prepared);
    }

    self.finish_prepared(prepared);
  }

  /// Runs `ui_fn`, stages GPU uploads, and draws `egui` directly into `view` on `encoder`.
  #[cfg(test)]
  pub fn paint(
    &mut self,
    ctx: &WgpuContext,
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    phys_size: (u32, u32),
    ppp: f32,
    ui_fn: impl FnMut(&egui::Context),
  ) {
    let mut prepared = self.prepare_frame(ctx, encoder, phys_size, ppp, ui_fn);
    let extra_cmds = prepared.take_extra_cmds();
    if !extra_cmds.is_empty() {
      ctx.queue.submit(extra_cmds);
    }

    {
      let mut rpass = encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
          label: Some("kprompter_egui_pass"),
          color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
              load: wgpu::LoadOp::Load,
              store: wgpu::StoreOp::Store,
            },
          })],
          depth_stencil_attachment: None,
          timestamp_writes: None,
          occlusion_query_set: None,
          multiview_mask: None,
        })
        .forget_lifetime();

      self.render_prepared(&mut rpass, &prepared);
    }

    self.finish_prepared(prepared);
  }

  fn prepare_frame_inner(
    &mut self,
    ctx: &WgpuContext,
    encoder: &mut wgpu::CommandEncoder,
    phys_size: (u32, u32),
    ppp: f32,
    settle_layout: bool,
    ui_fn: &mut impl FnMut(&egui::Context),
  ) -> PreparedEguiFrame {
    let safe_ppp = if ppp.is_finite() && ppp > 0.0 {
      ppp
    } else {
      1.0
    };
    let phys_w = phys_size.0.max(1);
    let phys_h = phys_size.1.max(1);
    let logical_w = phys_w as f32 / safe_ppp;
    let logical_h = phys_h as f32 / safe_ppp;
    let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(logical_w, logical_h));

    let make_raw_input = |events: Vec<egui::Event>, elapsed: f64, focused: bool| {
      let mut raw = egui::RawInput {
        screen_rect: Some(screen_rect),
        time: Some(elapsed),
        events,
        focused,
        ..Default::default()
      };
      raw
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = Some(safe_ppp);
      raw
    };

    let elapsed = self.start_time.elapsed().as_secs_f64();
    let events = std::mem::take(&mut self.pending_events);
    let mut full_output = self
      .egui_ctx
      .run_pass(make_raw_input(events, elapsed, self.focused), |ctx| {
        ui_fn(ctx)
      });

    let needs_settle = settle_layout
      && full_output
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .is_some_and(|v| v.repaint_delay.is_zero());
    if needs_settle {
      let prev_textures = std::mem::take(&mut full_output.textures_delta);
      let mut second = self
        .egui_ctx
        .run_pass(make_raw_input(Vec::new(), elapsed, self.focused), |ctx| {
          ui_fn(ctx)
        });
      let mut merged_textures = prev_textures;
      merged_textures.append(std::mem::take(&mut second.textures_delta));
      second.textures_delta = merged_textures;
      full_output = second;
    }

    for (id, deltas) in std::mem::take(&mut full_output.textures_delta.set) {
      for delta in deltas {
        self
          .renderer
          .update_texture(&ctx.device, &ctx.queue, id, &delta);
      }
    }

    let paint_jobs = self
      .egui_ctx
      .tessellate(full_output.shapes, full_output.pixels_per_point);
    let screen_desc = egui_wgpu::ScreenDescriptor {
      size_in_pixels: [phys_w, phys_h],
      pixels_per_point: full_output.pixels_per_point,
    };

    let extra_cmds =
      self
        .renderer
        .update_buffers(&ctx.device, &ctx.queue, encoder, &paint_jobs, &screen_desc);

    self.last_platform_output = full_output.platform_output;
    self.last_repaint_delay = full_output
      .viewport_output
      .get(&egui::ViewportId::ROOT)
      .map_or(Duration::MAX, |v| v.repaint_delay);

    PreparedEguiFrame {
      paint_jobs,
      screen_desc,
      textures_to_free: std::mem::take(&mut full_output.textures_delta.free)
        .into_iter()
        .collect(),
      extra_cmds,
    }
  }

  /// Takes the ephemeral [`egui::PlatformOutput`] produced by the latest frame.
  pub fn take_platform_output(&mut self) -> egui::PlatformOutput {
    self.last_platform_output.take()
  }

  /// Returns true if `egui` requested an immediate follow-up repaint (`repaint_delay == 0`).
  pub fn needs_immediate_repaint(&self) -> bool {
    self.last_repaint_delay.is_zero()
  }
}

/// Converts a Linux evdev mouse button constant from SCTK into an [`egui::PointerButton`].
pub fn sctk_button_to_egui(button: u32) -> Option<egui::PointerButton> {
  match button {
    BTN_LEFT => Some(egui::PointerButton::Primary),
    BTN_RIGHT => Some(egui::PointerButton::Secondary),
    BTN_MIDDLE => Some(egui::PointerButton::Middle),
    BTN_SIDE | BTN_BACK => Some(egui::PointerButton::Extra1),
    BTN_EXTRA | BTN_FORWARD => Some(egui::PointerButton::Extra2),
    _ => None,
  }
}

/// Converts SCTK keyboard modifier state into [`egui::Modifiers`].
pub fn sctk_modifiers_to_egui(mods: SctkModifiers) -> egui::Modifiers {
  egui::Modifiers {
    alt: mods.alt,
    ctrl: mods.ctrl,
    shift: mods.shift,
    mac_cmd: false,
    command: mods.ctrl,
  }
}

/// Converts Wayland `AxisScroll` values into `(delta, unit)` matching `egui`'s content-scroll sign.
pub fn sctk_scroll_to_egui(
  horizontal: &AxisScroll,
  vertical: &AxisScroll,
) -> Option<((f32, f32), egui::MouseWheelUnit)> {
  if vertical.value120 != 0 || horizontal.value120 != 0 {
    let dx = -(horizontal.value120 as f32 / 120.0);
    let dy = -(vertical.value120 as f32 / 120.0);
    return Some(((dx, dy), egui::MouseWheelUnit::Line));
  }
  if vertical.discrete != 0 || horizontal.discrete != 0 {
    let dx = -(horizontal.discrete as f32);
    let dy = -(vertical.discrete as f32);
    return Some(((dx, dy), egui::MouseWheelUnit::Line));
  }
  if vertical.absolute.abs() > f64::EPSILON || horizontal.absolute.abs() > f64::EPSILON {
    let dx = -(horizontal.absolute as f32);
    let dy = -(vertical.absolute as f32);
    return Some(((dx, dy), egui::MouseWheelUnit::Point));
  }
  None
}

/// Maps an [`egui::CursorIcon`] request to the matching Wayland cursor shape.
pub fn egui_cursor_to_sctk(cursor: egui::CursorIcon) -> SctkCursorIcon {
  match cursor {
    egui::CursorIcon::Default => SctkCursorIcon::Default,
    egui::CursorIcon::None => SctkCursorIcon::Default,
    egui::CursorIcon::ContextMenu => SctkCursorIcon::ContextMenu,
    egui::CursorIcon::Help => SctkCursorIcon::Help,
    egui::CursorIcon::PointingHand => SctkCursorIcon::Pointer,
    egui::CursorIcon::Progress => SctkCursorIcon::Progress,
    egui::CursorIcon::Wait => SctkCursorIcon::Wait,
    egui::CursorIcon::Cell => SctkCursorIcon::Cell,
    egui::CursorIcon::Crosshair => SctkCursorIcon::Crosshair,
    egui::CursorIcon::Text => SctkCursorIcon::Text,
    egui::CursorIcon::VerticalText => SctkCursorIcon::VerticalText,
    egui::CursorIcon::Alias => SctkCursorIcon::Alias,
    egui::CursorIcon::Copy => SctkCursorIcon::Copy,
    egui::CursorIcon::Move => SctkCursorIcon::Move,
    egui::CursorIcon::NoDrop => SctkCursorIcon::NoDrop,
    egui::CursorIcon::NotAllowed => SctkCursorIcon::NotAllowed,
    egui::CursorIcon::Grab => SctkCursorIcon::Grab,
    egui::CursorIcon::Grabbing => SctkCursorIcon::Grabbing,
    egui::CursorIcon::AllScroll => SctkCursorIcon::AllScroll,
    egui::CursorIcon::ResizeHorizontal => SctkCursorIcon::EwResize,
    egui::CursorIcon::ResizeNeSw => SctkCursorIcon::NeswResize,
    egui::CursorIcon::ResizeNwSe => SctkCursorIcon::NwseResize,
    egui::CursorIcon::ResizeVertical => SctkCursorIcon::NsResize,
    egui::CursorIcon::ResizeEast => SctkCursorIcon::EResize,
    egui::CursorIcon::ResizeSouthEast => SctkCursorIcon::SeResize,
    egui::CursorIcon::ResizeSouth => SctkCursorIcon::SResize,
    egui::CursorIcon::ResizeSouthWest => SctkCursorIcon::SwResize,
    egui::CursorIcon::ResizeWest => SctkCursorIcon::WResize,
    egui::CursorIcon::ResizeNorthWest => SctkCursorIcon::NwResize,
    egui::CursorIcon::ResizeNorth => SctkCursorIcon::NResize,
    egui::CursorIcon::ResizeNorthEast => SctkCursorIcon::NeResize,
    egui::CursorIcon::ResizeColumn => SctkCursorIcon::ColResize,
    egui::CursorIcon::ResizeRow => SctkCursorIcon::RowResize,
    egui::CursorIcon::ZoomIn => SctkCursorIcon::ZoomIn,
    egui::CursorIcon::ZoomOut => SctkCursorIcon::ZoomOut,
  }
}

/// Maps an XKB [`Keysym`] from SCTK to an [`egui::Key`].
pub fn sctk_keysym_to_egui(keysym: Keysym) -> Option<egui::Key> {
  match keysym {
    Keysym::Down | Keysym::KP_Down => Some(egui::Key::ArrowDown),
    Keysym::Left | Keysym::KP_Left => Some(egui::Key::ArrowLeft),
    Keysym::Right | Keysym::KP_Right => Some(egui::Key::ArrowRight),
    Keysym::Up | Keysym::KP_Up => Some(egui::Key::ArrowUp),

    Keysym::Escape => Some(egui::Key::Escape),
    Keysym::Tab | Keysym::ISO_Left_Tab => Some(egui::Key::Tab),
    Keysym::BackSpace => Some(egui::Key::Backspace),
    Keysym::Return | Keysym::KP_Enter => Some(egui::Key::Enter),
    Keysym::space | Keysym::KP_Space => Some(egui::Key::Space),

    Keysym::Insert | Keysym::KP_Insert => Some(egui::Key::Insert),
    Keysym::Delete | Keysym::KP_Delete => Some(egui::Key::Delete),
    Keysym::Home | Keysym::KP_Home => Some(egui::Key::Home),
    Keysym::End | Keysym::KP_End => Some(egui::Key::End),
    Keysym::Page_Up | Keysym::KP_Page_Up => Some(egui::Key::PageUp),
    Keysym::Page_Down | Keysym::KP_Page_Down => Some(egui::Key::PageDown),

    Keysym::XF86_Copy => Some(egui::Key::Copy),
    Keysym::XF86_Cut => Some(egui::Key::Cut),
    Keysym::XF86_Paste => Some(egui::Key::Paste),

    Keysym::colon => Some(egui::Key::Colon),
    Keysym::comma => Some(egui::Key::Comma),
    Keysym::backslash => Some(egui::Key::Backslash),
    Keysym::slash => Some(egui::Key::Slash),
    Keysym::bar => Some(egui::Key::Pipe),
    Keysym::question => Some(egui::Key::Questionmark),
    Keysym::exclam => Some(egui::Key::Exclamationmark),
    Keysym::bracketleft => Some(egui::Key::OpenBracket),
    Keysym::bracketright => Some(egui::Key::CloseBracket),
    Keysym::braceleft => Some(egui::Key::OpenCurlyBracket),
    Keysym::braceright => Some(egui::Key::CloseCurlyBracket),
    Keysym::grave => Some(egui::Key::Backtick),
    Keysym::minus | Keysym::KP_Subtract => Some(egui::Key::Minus),
    Keysym::period | Keysym::KP_Decimal => Some(egui::Key::Period),
    Keysym::plus | Keysym::KP_Add => Some(egui::Key::Plus),
    Keysym::equal => Some(egui::Key::Equals),
    Keysym::semicolon => Some(egui::Key::Semicolon),
    Keysym::apostrophe => Some(egui::Key::Quote),

    Keysym::_0 | Keysym::KP_0 => Some(egui::Key::Num0),
    Keysym::_1 | Keysym::KP_1 => Some(egui::Key::Num1),
    Keysym::_2 | Keysym::KP_2 => Some(egui::Key::Num2),
    Keysym::_3 | Keysym::KP_3 => Some(egui::Key::Num3),
    Keysym::_4 | Keysym::KP_4 => Some(egui::Key::Num4),
    Keysym::_5 | Keysym::KP_5 => Some(egui::Key::Num5),
    Keysym::_6 | Keysym::KP_6 => Some(egui::Key::Num6),
    Keysym::_7 | Keysym::KP_7 => Some(egui::Key::Num7),
    Keysym::_8 | Keysym::KP_8 => Some(egui::Key::Num8),
    Keysym::_9 | Keysym::KP_9 => Some(egui::Key::Num9),

    Keysym::a | Keysym::A => Some(egui::Key::A),
    Keysym::b | Keysym::B => Some(egui::Key::B),
    Keysym::c | Keysym::C => Some(egui::Key::C),
    Keysym::d | Keysym::D => Some(egui::Key::D),
    Keysym::e | Keysym::E => Some(egui::Key::E),
    Keysym::f | Keysym::F => Some(egui::Key::F),
    Keysym::g | Keysym::G => Some(egui::Key::G),
    Keysym::h | Keysym::H => Some(egui::Key::H),
    Keysym::i | Keysym::I => Some(egui::Key::I),
    Keysym::j | Keysym::J => Some(egui::Key::J),
    Keysym::k | Keysym::K => Some(egui::Key::K),
    Keysym::l | Keysym::L => Some(egui::Key::L),
    Keysym::m | Keysym::M => Some(egui::Key::M),
    Keysym::n | Keysym::N => Some(egui::Key::N),
    Keysym::o | Keysym::O => Some(egui::Key::O),
    Keysym::p | Keysym::P => Some(egui::Key::P),
    Keysym::q | Keysym::Q => Some(egui::Key::Q),
    Keysym::r | Keysym::R => Some(egui::Key::R),
    Keysym::s | Keysym::S => Some(egui::Key::S),
    Keysym::t | Keysym::T => Some(egui::Key::T),
    Keysym::u | Keysym::U => Some(egui::Key::U),
    Keysym::v | Keysym::V => Some(egui::Key::V),
    Keysym::w | Keysym::W => Some(egui::Key::W),
    Keysym::x | Keysym::X => Some(egui::Key::X),
    Keysym::y | Keysym::Y => Some(egui::Key::Y),
    Keysym::z | Keysym::Z => Some(egui::Key::Z),

    Keysym::F1 => Some(egui::Key::F1),
    Keysym::F2 => Some(egui::Key::F2),
    Keysym::F3 => Some(egui::Key::F3),
    Keysym::F4 => Some(egui::Key::F4),
    Keysym::F5 => Some(egui::Key::F5),
    Keysym::F6 => Some(egui::Key::F6),
    Keysym::F7 => Some(egui::Key::F7),
    Keysym::F8 => Some(egui::Key::F8),
    Keysym::F9 => Some(egui::Key::F9),
    Keysym::F10 => Some(egui::Key::F10),
    Keysym::F11 => Some(egui::Key::F11),
    Keysym::F12 => Some(egui::Key::F12),

    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sctk_event_translations_cover_buttons_modifiers_scroll_and_keys() {
    assert_eq!(
      sctk_button_to_egui(BTN_LEFT),
      Some(egui::PointerButton::Primary)
    );
    assert_eq!(
      sctk_button_to_egui(BTN_RIGHT),
      Some(egui::PointerButton::Secondary)
    );
    assert_eq!(
      sctk_button_to_egui(BTN_MIDDLE),
      Some(egui::PointerButton::Middle)
    );
    assert_eq!(sctk_button_to_egui(0x999), None);

    let mods = sctk_modifiers_to_egui(SctkModifiers {
      ctrl: true,
      alt: false,
      shift: true,
      caps_lock: false,
      logo: false,
      num_lock: false,
    });
    assert!(mods.ctrl && mods.command && mods.shift && !mods.alt);

    let line_scroll = sctk_scroll_to_egui(
      &AxisScroll::default(),
      &AxisScroll {
        value120: 120,
        ..Default::default()
      },
    );
    assert_eq!(line_scroll, Some(((0.0, -1.0), egui::MouseWheelUnit::Line)));

    let pt_scroll = sctk_scroll_to_egui(
      &AxisScroll::default(),
      &AxisScroll {
        absolute: 15.0,
        ..Default::default()
      },
    );
    assert_eq!(pt_scroll, Some(((0.0, -15.0), egui::MouseWheelUnit::Point)));

    assert_eq!(sctk_keysym_to_egui(Keysym::Return), Some(egui::Key::Enter));
    assert_eq!(
      sctk_keysym_to_egui(Keysym::BackSpace),
      Some(egui::Key::Backspace)
    );
    assert_eq!(sctk_keysym_to_egui(Keysym::a), Some(egui::Key::A));
    assert_eq!(
      egui_cursor_to_sctk(egui::CursorIcon::PointingHand),
      SctkCursorIcon::Pointer
    );
  }

  #[test]
  fn egui_default_fonts_provide_proportional_and_monospace_glyphs() {
    let fonts = egui::FontDefinitions::default();
    assert!(
      !fonts.font_data.is_empty(),
      "egui default fonts must be enabled so HUD and Setup text render visibly"
    );
    assert!(
      fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .is_some_and(|f| !f.is_empty())
    );
    assert!(
      fonts
        .families
        .get(&egui::FontFamily::Monospace)
        .is_some_and(|f| !f.is_empty())
    );
  }

  #[test]
  fn egui_bridge_paints_offscreen_when_gpu_available() {
    let Ok(ctx) = WgpuContext::new() else {
      return;
    };
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut bridge = EguiSurfaceBridge::new(&ctx, format);
    bridge.set_focused(true);
    bridge.push_pointer_motion((40.0, 20.0));

    let tex = ctx.device.create_texture(&wgpu::TextureDescriptor {
      label: Some("test_egui_bridge_target"),
      size: wgpu::Extent3d {
        width: 320,
        height: 160,
        depth_or_array_layers: 1,
      },
      mip_level_count: 1,
      sample_count: 1,
      dimension: wgpu::TextureDimension::D2,
      format,
      usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
      view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = ctx
      .device
      .create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("test_egui_bridge_encoder"),
      });

    bridge.paint(&ctx, &mut encoder, &view, (320, 160), 1.0, |egui_ctx| {
      egui_ctx.root_ui(|ui| {
        ui.label("Bridge smoke test");
      });
    });

    ctx.queue.submit(std::iter::once(encoder.finish()));
    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
    bridge.flush_freed_textures();
  }

  #[test]
  fn settle_layout_false_runs_ui_once_even_on_immediate_repaint() {
    let Ok(ctx) = WgpuContext::new() else {
      return;
    };
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let mut bridge = EguiSurfaceBridge::new(&ctx, format);
    let tex = ctx.device.create_texture(&wgpu::TextureDescriptor {
      label: Some("test_settle_layout_target"),
      size: wgpu::Extent3d {
        width: 320,
        height: 160,
        depth_or_array_layers: 1,
      },
      mip_level_count: 1,
      sample_count: 1,
      dimension: wgpu::TextureDimension::D2,
      format,
      usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
      view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = ctx
      .device
      .create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("test_settle_layout_encoder"),
      });

    let mut calls = 0usize;
    bridge.paint_with_clear(
      &ctx,
      &mut encoder,
      &view,
      (320, 160),
      1.0,
      wgpu::Color::BLACK,
      false,
      |egui_ctx| {
        calls += 1;
        egui_ctx.request_repaint();
        egui_ctx.root_ui(|ui| {
          ui.label("single pass");
        });
      },
    );
    assert_eq!(calls, 1);
  }
}
