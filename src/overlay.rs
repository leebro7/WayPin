//! Fullscreen layer-shell overlays for region capture/annotation and for the
//! color picker. One overlay surface is created per output, all showing the
//! same frozen workspace screenshot.

use crate::annotate::{self, Doc, RenderCache, Shape, Tool};
use crate::app::{App, BTN_LEFT, BTN_RIGHT, paint_buffer};
use crate::clipboard;
use crate::config::Config;
use crate::frame::{Frame, hex};
use crate::history;
use crate::notify;
use crate::text::{draw_text, measure_text, rounded_rect_path};
use crate::ui;
use cairo::{Context as CairoContext, Filter, ImageSurface};
use smithay_client_toolkit::reexports::client::Proxy;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_surface};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{CursorIcon, PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerSurface,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayMode {
    Capture,
    PickColor,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Selecting,
    Annotating,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SelHandle {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

#[derive(Clone, Copy, Debug)]
pub struct Adjust {
    pub handle: SelHandle,
    pub orig: (f64, f64, f64, f64),
}

/// Active "left+right mouse chord" drag that moves the whole selection.
#[derive(Clone, Copy, Debug)]
pub struct SelMove {
    pub orig: (f64, f64, f64, f64),
    pub start: (f64, f64),
}

/// Return which selection handle (corner or edge) is under `(wx, wy)`.
pub fn selection_handle_at(o: &Overlay, wx: f64, wy: f64) -> Option<SelHandle> {
    let (x, y, w, h) = o.sel?;
    let (l, t, r, b) = (x, y, x + w, y + h);
    let tol = 9.0;
    let near_l = (wx - l).abs() <= tol;
    let near_r = (wx - r).abs() <= tol;
    let near_t = (wy - t).abs() <= tol;
    let near_b = (wy - b).abs() <= tol;
    let in_x = wx >= l - tol && wx <= r + tol;
    let in_y = wy >= t - tol && wy <= b + tol;
    // Corners first.
    if near_l && near_t && in_x && in_y {
        return Some(SelHandle::NW);
    }
    if near_r && near_t && in_x && in_y {
        return Some(SelHandle::NE);
    }
    if near_r && near_b && in_x && in_y {
        return Some(SelHandle::SE);
    }
    if near_l && near_b && in_x && in_y {
        return Some(SelHandle::SW);
    }
    if near_t && wx >= l && wx <= r {
        return Some(SelHandle::N);
    }
    if near_b && wx >= l && wx <= r {
        return Some(SelHandle::S);
    }
    if near_l && wy >= t && wy <= b {
        return Some(SelHandle::W);
    }
    if near_r && wy >= t && wy <= b {
        return Some(SelHandle::E);
    }
    None
}

/// Apply a selection resize gesture with the pointer at `(wx, wy)`.
pub fn apply_adjust(o: &mut Overlay, adj: &Adjust, wx: f64, wy: f64) {
    let (ox, oy, ow, oh) = adj.orig;
    let mut l = ox;
    let mut t = oy;
    let mut r = ox + ow;
    let mut b = oy + oh;
    let min_size = 8.0;
    match adj.handle {
        SelHandle::NW => {
            l = wx.min(r - min_size);
            t = wy.min(b - min_size);
        }
        SelHandle::N => {
            t = wy.min(b - min_size);
        }
        SelHandle::NE => {
            r = wx.max(l + min_size);
            t = wy.min(b - min_size);
        }
        SelHandle::E => {
            r = wx.max(l + min_size);
        }
        SelHandle::SE => {
            r = wx.max(l + min_size);
            b = wy.max(t + min_size);
        }
        SelHandle::S => {
            b = wy.max(t + min_size);
        }
        SelHandle::SW => {
            l = wx.min(r - min_size);
            b = wy.max(t + min_size);
        }
        SelHandle::W => {
            l = wx.min(r - min_size);
        }
    }
    l = l.clamp(0.0, o.ws_w - min_size);
    t = t.clamp(0.0, o.ws_h - min_size);
    r = r.clamp(l + min_size, o.ws_w);
    b = b.clamp(t + min_size, o.ws_h);
    o.sel = Some((l, t, r - l, b - t));
    o.toolbar_layout();
}

pub struct OverlaySurface {
    pub layer: LayerSurface,
    pub wl: wl_surface::WlSurface,
    pub output: wl_output::WlOutput,
    pub ox: i32,
    pub oy: i32,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub configured: bool,
    pub closed: bool,
    pub dirty: bool,
}

pub struct TextSession {
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub preedit: String,
}

pub struct Overlay {
    pub mode: OverlayMode,
    pub base: Frame,
    pub base_surface: ImageSurface,
    pub origin: (i32, i32),
    pub sx: f64,
    pub sy: f64,
    pub ws_w: f64,
    pub ws_h: f64,
    pub surfaces: Vec<OverlaySurface>,
    pub phase: Phase,
    /// Selection in workspace logical coordinates: (x, y, w, h), normalized.
    pub sel: Option<(f64, f64, f64, f64)>,
    pub sel_from: Option<(f64, f64)>,
    pub selecting: bool,
    /// Auto-detected UI element rectangles in workspace coordinates.
    pub ui_boxes: Vec<(f64, f64, f64, f64)>,
    /// Smallest detected element under the pointer while selecting.
    pub ui_hover: Option<(f64, f64, f64, f64)>,
    /// Element hovered when the mouse button went down (click = select it).
    pub ui_press: Option<(f64, f64, f64, f64)>,
    pub doc: Doc,
    pub tool: Tool,
    pub color_idx: usize,
    /// Color currently shown in the temporary palette slot.
    pub temp_color: annotate::Color,
    /// While true, the next left click samples a color from the frozen
    /// screenshot instead of drawing.
    pub picking: bool,
    pub width: f64,
    /// Fill rect/ellipse outlines with the current color (toggle `G`/toolbar).
    pub fill: bool,
    pub drawing: Option<Shape>,
    pub erasing: bool,
    pub cursor: Option<(f64, f64)>,
    pub active: Option<usize>,
    pub hover: Option<ui::Item>,
    pub toolbar_rect: Option<(f64, f64, f64, f64)>,
    pub toolbar_hits: Vec<ui::Hit>,
    pub text: Option<TextSession>,
    pub last_click: Option<(std::time::Instant, f64, f64)>,
    pub adjust: Option<Adjust>,
    /// Mouse/select mode: the toolbar highlights the pointer button and
    /// dragging a box re-selects the region instead of drawing a shape.
    pub pointer_mode: bool,
    /// Selection to restore if a pointer-mode re-selection press turned out
    /// to be a plain click (no drag).
    pub reselect_prev: Option<(f64, f64, f64, f64)>,
    /// Left mouse button currently held on the overlay.
    pub left_down: bool,
    /// Left+right chord drag moving the selection.
    pub move_sel: Option<SelMove>,
    pub config: Config,
}

impl Overlay {
    pub fn any_dirty(&self) -> bool {
        self.surfaces.iter().any(|s| s.dirty && !s.closed)
    }

    pub fn mark_all(&mut self) {
        for s in self.surfaces.iter_mut() {
            s.dirty = true;
        }
    }

    pub fn mark_surface(&mut self, idx: usize) {
        if let Some(s) = self.surfaces.get_mut(idx) {
            s.dirty = true;
        }
    }

    /// Mark every surface whose workspace rect intersects `rect`.
    pub fn mark_rect(&mut self, rect: (f64, f64, f64, f64)) {
        let (x, y, w, h) = rect;
        for s in self.surfaces.iter_mut() {
            let sx = s.ox as f64;
            let sy = s.oy as f64;
            if x < sx + s.width as f64 && x + w > sx && y < sy + s.height as f64 && y + h > sy {
                s.dirty = true;
            }
        }
    }

    pub fn ws_to_img(&self, x: f64, y: f64) -> (f64, f64) {
        (
            (x - self.origin.0 as f64) * self.sx,
            (y - self.origin.1 as f64) * self.sy,
        )
    }

    pub fn img_to_ws(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x / self.sx + self.origin.0 as f64,
            y / self.sy + self.origin.1 as f64,
        )
    }

    pub fn sel_img_rect(&self) -> Option<(f64, f64, f64, f64)> {
        let (x, y, w, h) = self.sel?;
        let (ix, iy) = self.ws_to_img(x, y);
        let (ix2, iy2) = self.ws_to_img(x + w, y + h);
        Some((ix, iy, ix2 - ix, iy2 - iy))
    }

    pub fn selection_ws_rect(&self) -> Option<(f64, f64, f64, f64)> {
        self.sel
    }

    pub fn toolbar_layout(&mut self) {
        let Some((sx, sy, sw, sh)) = self.sel else {
            self.toolbar_rect = None;
            return;
        };
        let tw = ui::toolbar_width(true);
        let th = ui::TOOLBAR_H;
        let mut x = sx + sw - tw;
        let mut y = sy + sh + 10.0;
        if y + th + 8.0 > self.ws_h {
            if sy - th - 10.0 >= 8.0 {
                y = sy - th - 10.0;
            } else {
                y = (sy + sh - th - 10.0).max(8.0);
            }
        }
        if x + tw + 8.0 > self.ws_w {
            x = self.ws_w - tw - 8.0;
        }
        if x < 8.0 {
            x = 8.0;
        }
        if y < 8.0 {
            y = 8.0;
        }
        self.toolbar_rect = Some((x, y, tw, th));
        self.toolbar_hits = ui::toolbar_hits(tw, true);
    }

    fn hit_toolbar(&self, wx: f64, wy: f64) -> Option<ui::Item> {
        let (tx, ty, _, _) = self.toolbar_rect?;
        if wx < tx || wy < ty {
            return None;
        }
        ui::toolbar_hit_at(&self.toolbar_hits, wx - tx, wy - ty).map(|h| h.item)
    }

    fn current_color(&self) -> annotate::Color {
        ui::slot_color(self.color_idx, self.temp_color)
    }

    fn text_font_size(&self) -> f64 {
        (16.0 + self.width * 2.0).clamp(16.0, 64.0)
    }
}

// ---------------------------------------------------------------------------
// App integration
// ---------------------------------------------------------------------------

impl App {
    /// Capture the workspace with every one of our own surfaces (old overlay,
    /// pins, toolbars, menus, popups) unmapped and acknowledged by the
    /// compositor, so the frozen background never contains our own UI.
    fn capture_without_self(&mut self) -> Option<Frame> {
        if self.overlays.is_some() {
            self.close_overlay();
        }
        self.hide_own_windows();
        match crate::capture::capture_workspace() {
            Ok(f) => Some(f),
            Err(e) => {
                self.restore_own_windows();
                log::error!("capture failed: {e:#}");
                notify::notify("WayPin 截图失败", &format!("{e:#}"));
                None
            }
        }
    }

    pub fn start_capture(&mut self) {
        let Some(frame) = self.capture_without_self() else {
            return;
        };
        log::info!(
            "captured {}x{} via {:?}",
            frame.width,
            frame.height,
            crate::capture::last_backend()
        );
        self.open_overlay(OverlayMode::Capture, frame);
    }

    pub fn start_pick_color(&mut self) {
        let Some(frame) = self.capture_without_self() else {
            return;
        };
        self.open_overlay(OverlayMode::PickColor, frame);
    }

    fn open_overlay(&mut self, mode: OverlayMode, frame: Frame) {
        if self.overlays.is_some() {
            self.close_overlay();
        }
        let outs = self.outputs();
        if outs.is_empty() {
            log::error!("no outputs known yet; cannot place overlay");
            return;
        }
        let (min_x, min_y, ws_w, ws_h) = self.workspace_bounds();
        let base_surface = match frame.to_cairo() {
            Ok(s) => s,
            Err(e) => {
                log::error!("to_cairo failed: {e:#}");
                return;
            }
        };
        let sx = frame.width as f64 / ws_w as f64;
        let sy = frame.height as f64 / ws_h as f64;
        let ui_boxes: Vec<(f64, f64, f64, f64)> = if mode == OverlayMode::Capture {
            crate::detect::detect_ui_elements(&frame)
                .into_iter()
                .map(|(x, y, w, h)| (x / sx + min_x as f64, y / sy + min_y as f64, w / sx, h / sy))
                .collect()
        } else {
            Vec::new()
        };

        let mut surfaces = Vec::new();
        for (out_wl, x, y, w, h, scale, _name) in outs {
            let wl = self.compositor.create_surface(&self.qh);
            let layer = self.layer_shell.create_layer_surface(
                &self.qh,
                wl.clone(),
                Layer::Top,
                Some("waypin-overlay"),
                Some(&out_wl),
            );
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            layer.set_size(0, 0);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            layer.set_margin(0, 0, 0, 0);
            layer.commit();
            surfaces.push(OverlaySurface {
                layer,
                wl,
                output: out_wl,
                ox: x,
                oy: y,
                width: w as u32,
                height: h as u32,
                scale,
                configured: false,
                closed: false,
                dirty: false,
            });
        }

        let config = self.config.clone();
        let width = config.default_width;
        let color_idx = ui::color_index(&config.default_color).unwrap_or(0);

        let overlay = Overlay {
            mode,
            base: frame,
            base_surface,
            origin: (min_x, min_y),
            sx,
            sy,
            ws_w: ws_w as f64,
            ws_h: ws_h as f64,
            surfaces,
            phase: Phase::Selecting,
            sel: None,
            sel_from: None,
            selecting: false,
            ui_boxes,
            ui_hover: None,
            ui_press: None,
            doc: Doc::default(),
            tool: Tool::Rect,
            pointer_mode: true,
            reselect_prev: None,
            left_down: false,
            move_sel: None,
            color_idx,
            temp_color: self.temp_color.unwrap_or(ui::TEMP_DEFAULT),
            picking: false,
            width,
            fill: false,
            drawing: None,
            erasing: false,
            cursor: None,
            active: None,
            hover: None,
            toolbar_rect: None,
            toolbar_hits: Vec::new(),
            text: None,
            last_click: None,
            adjust: None,
            config,
        };
        self.overlays = Some(overlay);
        self.focus = crate::app::Focus::Overlay;
    }

    pub fn close_overlay(&mut self) {
        if self
            .overlays
            .as_ref()
            .map(|o| o.text.is_some())
            .unwrap_or(false)
        {
            self.finish_text_edit(true);
        }
        if self.overlays.take().is_some() {
            if let Some(ti) = self.text_input.as_ref() {
                ti.disable();
                ti.commit();
            }
        }
        if self.focus == crate::app::Focus::Overlay {
            self.focus = crate::app::Focus::None;
        }
        self.restore_own_windows();
    }

    pub fn overlay_surface_index(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        let o = self.overlays.as_ref()?;
        o.surfaces.iter().position(|s| s.wl.id() == surface.id())
    }

    pub fn overlay_configure(&mut self, layer: &LayerSurface, w: u32, h: u32) {
        let Some(o) = self.overlays.as_mut() else {
            return;
        };
        let Some(idx) = o.surfaces.iter().position(|s| &s.layer == layer) else {
            return;
        };
        let s = &mut o.surfaces[idx];
        if w > 0 {
            s.width = w;
        }
        if h > 0 {
            s.height = h;
        }
        s.configured = true;
        s.dirty = true;
        log::debug!("overlay surface configured {w}x{h}");
    }

    pub fn overlay_redraw_dirty(&mut self) {
        let Some(o) = self.overlays.as_ref() else {
            return;
        };
        let indices: Vec<usize> = o
            .surfaces
            .iter()
            .enumerate()
            .filter(|(_, s)| s.dirty && s.configured && !s.closed)
            .map(|(i, _)| i)
            .collect();
        for idx in indices {
            self.overlay_draw(idx);
        }
    }

    fn overlay_draw(&mut self, idx: usize) {
        let Some(o) = self.overlays.as_mut() else {
            return;
        };
        if let Some(s) = o.surfaces.get_mut(idx) {
            s.dirty = false;
        }
        let o = self.overlays.as_ref().unwrap();
        let Some(s) = o.surfaces.get(idx) else { return };
        if !s.configured || s.closed {
            return;
        }
        let scale = s.scale.max(1) as u32;
        let bw = s.width * scale;
        let bh = s.height * scale;
        let wl = s.wl.clone();
        let pool = &mut self.pool;
        paint_buffer(pool, &wl, bw, bh, |ctx| {
            draw_overlay_surface(ctx, o, idx, scale);
        });
        // The buffer is `scale` times larger than the logical surface size;
        // tell the compositor so logical size = buffer pixels / buffer_scale.
        wl.set_buffer_scale(scale as i32);
        wl.commit();
        log::debug!("overlay drawn idx={idx} {bw}x{bh}");
    }

    // -- input ------------------------------------------------------------

    pub fn overlay_pointer(&mut self, idx: usize, event: &PointerEvent) {
        let Some(o) = self.overlays.as_ref() else {
            return;
        };
        let Some(s) = o.surfaces.get(idx) else { return };
        let (ox, oy) = (s.ox as f64, s.oy as f64);
        let wx = ox + event.position.0;
        let wy = oy + event.position.1;
        let time = std::time::Instant::now();

        match event.kind {
            PointerEventKind::Enter { .. } => {
                self.cursor_pos = Some((wx, wy));
                if let Some(o) = self.overlays.as_mut() {
                    o.active = Some(idx);
                    o.cursor = Some((wx, wy));
                    o.mark_surface(idx);
                }
                // Use a crosshair OS cursor so the pointer is always visible
                // (we additionally draw full-screen guide lines while selecting).
                if let Some(p) = self.themed_pointer.as_ref() {
                    let _ = p.set_cursor(&self.conn, CursorIcon::Crosshair);
                }
            }
            PointerEventKind::Leave { .. } => {
                if let Some(p) = self.themed_pointer.as_ref() {
                    let _ = p.set_cursor(&self.conn, CursorIcon::Default);
                }
                if let Some(o) = self.overlays.as_mut() {
                    if o.active == Some(idx) {
                        o.active = None;
                        o.cursor = None;
                    }
                    o.mark_surface(idx);
                }
            }
            PointerEventKind::Motion { .. } => {
                self.cursor_pos = Some((wx, wy));
                self.overlay_motion(idx, wx, wy);
            }
            PointerEventKind::Press { button, .. } => {
                self.cursor_pos = Some((wx, wy));
                if button == BTN_LEFT {
                    if let Some(o) = self.overlays.as_mut() {
                        o.left_down = true;
                    }
                    self.overlay_left_press(idx, wx, wy, time);
                } else if button == BTN_RIGHT {
                    self.overlay_right_press(idx, wx, wy);
                }
            }
            PointerEventKind::Release { button, .. } => {
                if button == BTN_LEFT {
                    if let Some(o) = self.overlays.as_mut() {
                        o.left_down = false;
                    }
                    if self
                        .overlays
                        .as_mut()
                        .map(|o| o.move_sel.take().is_some())
                        .unwrap_or(false)
                    {
                        // Finished moving the selection with the left+right chord.
                        if let Some(o) = self.overlays.as_mut() {
                            o.enter_annotating();
                            o.mark_all();
                        }
                    } else {
                        self.overlay_left_release(idx, wx, wy);
                    }
                } else if button == BTN_RIGHT {
                    if self
                        .overlays
                        .as_mut()
                        .map(|o| o.move_sel.take().is_some())
                        .unwrap_or(false)
                    {
                        if let Some(o) = self.overlays.as_mut() {
                            o.enter_annotating();
                            o.mark_all();
                        }
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                if self
                    .overlays
                    .as_ref()
                    .map(|o| o.phase == Phase::Annotating)
                    .unwrap_or(false)
                {
                    let delta = crate::app::axis_steps(&vertical);
                    if delta != 0.0 {
                        if let Some(o) = self.overlays.as_mut() {
                            o.width = (o.width - delta.signum()).clamp(1.0, 40.0);
                            o.mark_all();
                        }
                    }
                }
            }
        }
    }

    fn overlay_motion(&mut self, idx: usize, wx: f64, wy: f64) {
        let shift = self.modifiers.shift;
        let pressure = self.input_pressure.clamp(0.05, 1.0);
        let Some(o) = self.overlays.as_mut() else {
            return;
        };
        o.active = Some(idx);
        o.cursor = Some((wx, wy));

        if o.mode == OverlayMode::PickColor {
            o.mark_surface(idx);
            return;
        }
        if o.picking {
            // Only the crosshair and magnifier follow the pointer while
            // sampling a custom color.
            o.mark_surface(idx);
            return;
        }

        if let Some(mv) = o.move_sel {
            // Left+right chord: translate the whole selection, clamped to the
            // workspace while keeping its size.
            let old_sel = o.sel;
            let old_tb = o.toolbar_rect;
            let (ox, oy, ow, oh) = mv.orig;
            let nx = (ox + (wx - mv.start.0)).clamp(0.0, (o.ws_w - ow).max(0.0));
            let ny = (oy + (wy - mv.start.1)).clamp(0.0, (o.ws_h - oh).max(0.0));
            o.sel = Some((nx, ny, ow, oh));
            o.toolbar_layout();
            let pad = 96.0;
            for r in [old_sel, o.sel] {
                if let Some((x, y, w, h)) = r {
                    o.mark_rect((x - pad, y - pad, w + pad * 2.0, h + pad * 2.0));
                }
            }
            for r in [old_tb, o.toolbar_rect] {
                if let Some((x, y, w, h)) = r {
                    o.mark_rect((x - 8.0, y - 8.0, w + 16.0, h + 16.0));
                }
            }
            return;
        }
        match o.phase {
            Phase::Selecting => {
                if o.selecting {
                    let old_sel = o.sel;
                    if let Some((fx, fy)) = o.sel_from {
                        let (sx, sy) = snap_point(wx, wy, o.config.edge_snap, o);
                        let rect = norm_rect(fx, fy, sx, sy, o.ws_w, o.ws_h);
                        o.sel = Some(rect);
                    }
                    // Only redraw outputs touched by the old or new selection
                    // (plus room for the border, shadow and size label).
                    let pad = 48.0;
                    if let Some((x, y, w, h)) = old_sel {
                        o.mark_rect((x - pad, y - pad, w + pad * 2.0, h + pad * 2.0));
                    }
                    if let Some((x, y, w, h)) = o.sel {
                        o.mark_rect((x - pad, y - pad, w + pad * 2.0, h + pad * 2.0));
                    }
                    // The active surface also carries the moving crosshair.
                    o.mark_surface(idx);
                } else {
                    // Hover highlights automatically detected UI elements.
                    let hit = if o.mode == OverlayMode::Capture {
                        crate::detect::hit_element(&o.ui_boxes, wx, wy)
                    } else {
                        None
                    };
                    if hit != o.ui_hover {
                        let pad = 6.0;
                        for r in [o.ui_hover, hit].into_iter().flatten() {
                            o.mark_rect((r.0 - pad, r.1 - pad, r.2 + pad * 2.0, r.3 + pad * 2.0));
                        }
                        o.ui_hover = hit;
                    }
                    o.mark_surface(idx);
                }
            }
            Phase::Annotating => {
                // Resizing the selection with a handle takes priority.
                if let Some(adj) = o.adjust {
                    let old_sel = o.sel;
                    let old_tb = o.toolbar_rect;
                    let (sx2, sy2) = snap_point(wx, wy, o.config.edge_snap, o);
                    apply_adjust(o, &adj, sx2, sy2);
                    // Redraw only the outputs affected by the selection change.
                    let pad = 96.0;
                    for r in [old_sel, o.sel] {
                        if let Some((x, y, w, h)) = r {
                            o.mark_rect((x - pad, y - pad, w + pad * 2.0, h + pad * 2.0));
                        }
                    }
                    for r in [old_tb, o.toolbar_rect] {
                        if let Some((x, y, w, h)) = r {
                            o.mark_rect((x - 8.0, y - 8.0, w + 16.0, h + 16.0));
                        }
                    }
                    return;
                }
                // Toolbar hover.
                let hover = o.hit_toolbar(wx, wy);
                if hover != o.hover {
                    o.hover = hover;
                    if let Some(r) = o.toolbar_rect {
                        o.mark_rect((r.0 - 4.0, r.1 - 44.0, r.2 + 8.0, r.3 + 52.0));
                    }
                }
                let mut dirty_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
                let (sx, sy, origin) = (o.sx, o.sy, o.origin);
                let (ix, iy) = o.ws_to_img(wx, wy);
                if let Some(shape) = o.drawing.as_mut() {
                    if shape.is_brush() {
                        let append = match shape.points.last() {
                            Some(&(lx, ly)) => (lx - ix).hypot(ly - iy) >= 1.5,
                            None => true,
                        };
                        if append {
                            shape.points.push((ix, iy));
                            shape.pressures.push(pressure);
                        }
                    } else {
                        shape.x1 = ix;
                        shape.y1 = iy;
                        shape.pressure = shape.pressure.max(pressure);
                        annotate::constrain_drag(shape, shift);
                    }
                    if let Some((bx, by, bw, bh)) = shape_ws_bbox(shape, sx, sy, origin) {
                        dirty_rects.push((bx - 20.0, by - 20.0, bw + 40.0, bh + 40.0));
                    }
                }
                if o.erasing {
                    let (ix, iy) = o.ws_to_img(wx, wy);
                    let rad = 4.0 * annotate::pressure_factor(pressure).max(0.35);
                    if o.doc.erase_at(ix, iy, rad) {
                        o.mark_all();
                    }
                }
                for r in dirty_rects {
                    o.mark_rect(r);
                }
            }
        }
    }

    fn overlay_left_press(&mut self, idx: usize, wx: f64, wy: f64, now: std::time::Instant) {
        let shift = self.modifiers.shift;
        let pressure = self.input_pressure.clamp(0.05, 1.0);
        let eraser_input = self.input_eraser;
        let Some(o) = self.overlays.as_mut() else {
            return;
        };
        o.active = Some(idx);
        o.cursor = Some((wx, wy));

        if o.picking {
            let (ix, iy) = o.ws_to_img(wx, wy);
            let p = o.base.pixel(ix.floor() as i64, iy.floor() as i64);
            let color = ui::color_from_rgba8(p);
            let notifications = o.config.notifications;
            o.picking = false;
            o.temp_color = color;
            o.color_idx = ui::TEMP_SLOT;
            o.hover = None;
            o.mark_all();
            self.set_temp_color(color);
            log::info!("picked temporary color {}", ui::color_to_hex(color));
            if shift {
                self.copy_color_hex_only(color, notifications);
            }
            return;
        }

        if o.mode == OverlayMode::PickColor {
            let (ix, iy) = o.ws_to_img(wx, wy);
            let p = o.base.pixel(ix.floor() as i64, iy.floor() as i64);
            let notifications = o.config.notifications;
            if shift {
                let color = ui::color_from_rgba8(p);
                self.copy_color_hex_only(color, notifications);
            } else {
                self.copy_color_pixel(p, notifications);
            }
            self.close_overlay();
            return;
        }

        match o.phase {
            Phase::Selecting => {
                // Remember an auto-detected UI element under the click; a
                // click without dragging selects it, a drag still creates a
                // manual rectangle.
                o.ui_press = if o.mode == OverlayMode::Capture && !o.selecting {
                    crate::detect::hit_element(&o.ui_boxes, wx, wy).or(o.ui_hover)
                } else {
                    None
                };
                if let Some((fx, fy)) = o.sel_from {
                    // Double click without moving: select the output under cursor.
                    if (fx - wx).abs() < 3.0
                        && (fy - wy).abs() < 3.0
                        && o.sel.map(|s| s.2 < 4.0).unwrap_or(true)
                    {
                        if let Some(s) = o.surfaces.get(idx) {
                            o.sel =
                                Some((s.ox as f64, s.oy as f64, s.width as f64, s.height as f64));
                            o.sel_from = None;
                            o.selecting = false;
                            o.enter_annotating();
                            o.mark_all();
                            return;
                        }
                    }
                }
                o.sel_from = Some((wx, wy));
                o.selecting = true;
                o.sel = Some((wx, wy, 0.0, 0.0));
                o.mark_all();
            }
            Phase::Annotating => {
                // Toolbar first.
                if let Some(item) = o.hit_toolbar(wx, wy) {
                    self.overlay_toolbar_action(item);
                    return;
                }
                let inside_selection = o
                    .sel
                    .map(|(x, y, w, h)| wx > x && wx < x + w && wy > y && wy < y + h)
                    .unwrap_or(false);
                if o.pointer_mode && !eraser_input {
                    // Mouse/select mode: dragging inside the selection starts
                    // a fresh region selection; border/outside handles still
                    // resize the existing selection.
                    if !inside_selection {
                        if let Some(handle) = selection_handle_at(o, wx, wy) {
                            if o.text.is_some() {
                                self.finish_text_edit(true);
                            }
                            if let Some(o) = self.overlays.as_mut() {
                                if let Some(orig) = o.sel {
                                    o.adjust = Some(Adjust { handle, orig });
                                    o.mark_all();
                                }
                            }
                            return;
                        }
                    }
                    if o.text.is_some() {
                        self.finish_text_edit(true);
                    }
                    let Some(o) = self.overlays.as_mut() else {
                        return;
                    };
                    let prev = o.sel;
                    o.reselect_prev = prev;
                    o.phase = Phase::Selecting;
                    o.selecting = true;
                    o.sel_from = Some((wx, wy));
                    o.sel = Some((wx, wy, 0.0, 0.0));
                    o.ui_press = None;
                    o.ui_hover = None;
                    o.adjust = None;
                    o.drawing = None;
                    o.erasing = false;
                    o.mark_all();
                    return;
                }
                // Selection handles resize the selected region only when the
                // press starts on/outside its border. Pressing inside the
                // selection always draws with the active tool, so an arrow
                // starting near the edge no longer turns into a resize.
                if !inside_selection {
                    if let Some(handle) = selection_handle_at(o, wx, wy) {
                        if o.text.is_some() {
                            self.finish_text_edit(true);
                        }
                        if let Some(o) = self.overlays.as_mut() {
                            if let Some(orig) = o.sel {
                                o.adjust = Some(Adjust { handle, orig });
                                o.mark_all();
                            }
                        }
                        return;
                    }
                }
                let (ix, iy) = o.ws_to_img(wx, wy);
                let active_tool = if eraser_input { Tool::Eraser } else { o.tool };
                match active_tool {
                    Tool::Text => {
                        // Finish an existing edit if clicking elsewhere.
                        if o.text.is_some() {
                            self.finish_text_edit(true);
                        }
                        let Some(o) = self.overlays.as_mut() else {
                            return;
                        };
                        let fs = o.text_font_size();
                        let _ = fs;
                        o.text = Some(TextSession {
                            x: ix,
                            y: iy,
                            text: String::new(),
                            preedit: String::new(),
                        });
                        self.enable_text_input_at(ix, iy);
                        if let Some(o) = self.overlays.as_mut() {
                            o.mark_all();
                        }
                    }
                    Tool::Step => {
                        let id = o.doc.new_id();
                        let color = o.current_color();
                        let num = o.doc.next_step + 1;
                        let mut shape = Shape::new(id, Tool::Step, color, o.width, false, ix, iy);
                        shape.font_size = (18.0 + o.width * 1.2).clamp(18.0, 48.0);
                        shape.number = num;
                        o.doc.next_step = num;
                        o.doc.push(shape);
                        o.mark_all();
                    }
                    Tool::Eraser => {
                        let id = o.doc.new_id();
                        let color = o.current_color();
                        if o.fill {
                            // Rectangle fill mode: preview the region and erase
                            // intersecting annotations on release.
                            let shape = Shape::new(id, Tool::Eraser, color, o.width, true, ix, iy);
                            o.drawing = Some(shape);
                        } else {
                            o.erasing = true;
                            let rad = 4.0 * annotate::pressure_factor(pressure).max(0.35);
                            o.doc.erase_at(ix, iy, rad);
                        }
                        o.mark_all();
                    }
                    t => {
                        let id = o.doc.new_id();
                        let color = o.current_color();
                        let fill = o.fill && t.supports_fill();
                        let mut shape = Shape::new(id, t, color, o.width, fill, ix, iy);
                        shape.pressure = pressure;
                        shape.block = o.config.mosaic_block.max(2);
                        shape.font_size = o.text_font_size();
                        if shape.is_brush() {
                            shape.points.push((ix, iy));
                            shape.pressures.push(pressure);
                        }
                        o.drawing = Some(shape);
                        o.mark_surface(idx);
                    }
                }
                let _ = now;
            }
        }
    }

    fn overlay_right_press(&mut self, _idx: usize, wx: f64, wy: f64) {
        let shift = self.modifiers.shift;
        let Some(o) = self.overlays.as_ref() else {
            return;
        };
        // Left+right mouse chord while the left button is held: drag moves the
        // selection instead of closing the overlay or cancelling a drawing.
        if o.mode == OverlayMode::Capture && o.left_down {
            if o.phase == Phase::Selecting && o.selecting {
                if let Some(prev) = o.reselect_prev {
                    if let Some(o) = self.overlays.as_mut() {
                        o.reselect_prev = None;
                        o.selecting = false;
                        o.sel_from = None;
                        o.ui_press = None;
                        o.ui_hover = None;
                        o.phase = Phase::Annotating;
                        o.sel = Some(prev);
                        o.move_sel = Some(SelMove {
                            orig: prev,
                            start: (wx, wy),
                        });
                        o.toolbar_layout();
                        o.mark_all();
                    }
                    return;
                }
            } else if o.phase == Phase::Annotating {
                if let Some((x, y, w, h)) = o.sel {
                    if wx >= x && wx <= x + w && wy >= y && wy <= y + h {
                        if let Some(o) = self.overlays.as_mut() {
                            o.drawing = None;
                            o.erasing = false;
                            o.adjust = None;
                            o.move_sel = Some(SelMove {
                                orig: (x, y, w, h),
                                start: (wx, wy),
                            });
                            o.toolbar_layout();
                            o.mark_all();
                        }
                        return;
                    }
                }
            }
        }
        if o.mode == OverlayMode::PickColor {
            if shift {
                let notifications = o.config.notifications;
                let (ix, iy) = o.ws_to_img(wx, wy);
                let p = o.base.pixel(ix.floor() as i64, iy.floor() as i64);
                let color = ui::color_from_rgba8(p);
                self.copy_color_rgb_only(color, notifications);
            }
            self.close_overlay();
            return;
        }
        if o.picking {
            if shift {
                let notifications = o.config.notifications;
                let (ix, iy) = o.ws_to_img(wx, wy);
                let p = o.base.pixel(ix.floor() as i64, iy.floor() as i64);
                let color = ui::color_from_rgba8(p);
                if let Some(o) = self.overlays.as_mut() {
                    o.picking = false;
                    o.temp_color = color;
                    o.color_idx = ui::TEMP_SLOT;
                    o.hover = None;
                    o.mark_all();
                }
                self.set_temp_color(color);
                log::info!("picked temporary color {}", ui::color_to_hex(color));
                self.copy_color_rgb_only(color, notifications);
            } else if let Some(o) = self.overlays.as_mut() {
                o.picking = false;
                o.mark_all();
            }
            return;
        }
        match o.phase {
            Phase::Selecting => {
                if o.selecting {
                    if let Some(o) = self.overlays.as_mut() {
                        o.selecting = false;
                        o.sel_from = None;
                        o.ui_press = None;
                        if let Some(prev) = o.reselect_prev.take() {
                            // Cancel a pointer-mode re-selection: restore the
                            // previous region and return to annotating.
                            o.sel = Some(prev);
                            o.enter_annotating();
                        } else {
                            o.sel = None;
                        }
                        o.mark_all();
                    }
                } else {
                    self.close_overlay();
                }
            }
            Phase::Annotating => {
                if o.text.is_some() {
                    self.finish_text_edit(true);
                    return;
                }
                if o.drawing.is_some() || o.erasing {
                    if let Some(o) = self.overlays.as_mut() {
                        o.drawing = None;
                        o.erasing = false;
                        o.mark_all();
                    }
                    return;
                }
                self.close_overlay();
            }
        }
    }

    fn overlay_left_release(&mut self, idx: usize, _wx: f64, _wy: f64) {
        let Some(o) = self.overlays.as_mut() else {
            return;
        };
        match o.phase {
            Phase::Selecting => {
                if !o.selecting {
                    return;
                }
                let ui_press = o.ui_press.take();
                let prev_sel = o.reselect_prev.take();
                o.selecting = false;
                o.sel_from = None;
                let Some((x, y, w, h)) = o.sel else {
                    return;
                };
                if w < 4.0 || h < 4.0 {
                    if let Some(rect) = prev_sel {
                        // Pointer-mode press without a drag: keep the old
                        // region and stay in the overlay.
                        o.sel = Some(rect);
                        o.ui_hover = None;
                        o.ui_press = None;
                        o.enter_annotating();
                        o.mark_all();
                        return;
                    }
                    if let Some(rect) = ui_press {
                        // Single click on a detected UI element selects it.
                        o.sel = Some(rect);
                    } else if let Some(s) = o.surfaces.get(idx) {
                        // Otherwise: select the whole output under the cursor.
                        o.sel = Some((s.ox as f64, s.oy as f64, s.width as f64, s.height as f64));
                    } else {
                        o.sel = None;
                        o.mark_all();
                        return;
                    }
                }
                o.ui_hover = None;
                o.ui_press = None;
                o.enter_annotating();
                o.mark_all();
            }
            Phase::Annotating => {
                if o.adjust.take().is_some() {
                    o.mark_all();
                }
                if let Some(shape) = o.drawing.take() {
                    if shape.tool == Tool::Eraser && shape.fill {
                        let (x0, y0, x1, y1) = shape.bbox();
                        o.doc.erase_in_rect((x0, y0, x1 - x0, y1 - y0));
                    } else if !shape.is_empty() {
                        let mut shape = shape;
                        if shape.is_rect_drag() {
                            shape.normalize();
                        }
                        o.doc.push(shape);
                    }
                    o.mark_all();
                }
                if o.erasing {
                    o.erasing = false;
                }
            }
        }
    }

    pub fn overlay_key(&mut self, event: KeyEvent, mods: Modifiers) {
        let Some(o) = self.overlays.as_ref() else {
            return;
        };
        let sym = event.keysym;

        // Text editing swallows most keys.
        if o.text.is_some() && o.mode == OverlayMode::Capture {
            match sym {
                Keysym::Escape => {
                    self.finish_text_edit(true);
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.finish_text_edit(true);
                }
                Keysym::BackSpace => {
                    if let Some(o) = self.overlays.as_mut() {
                        if let Some(t) = o.text.as_mut() {
                            if t.preedit.is_empty() {
                                t.text.pop();
                            }
                        }
                        o.mark_all();
                    }
                    self.update_overlay_text_cursor();
                }
                _ => {
                    // Raw text input (works without an IME; IME composition arrives
                    // via commit_string / preedit_string).
                    if !mods.ctrl && !mods.alt && !mods.logo {
                        if let Some(s) = event.utf8.as_ref() {
                            if !s.is_empty() && !s.chars().any(|c| c.is_control()) {
                                if let Some(o) = self.overlays.as_mut() {
                                    if let Some(t) = o.text.as_mut() {
                                        t.text.push_str(s);
                                    }
                                    o.mark_all();
                                }
                                self.update_overlay_text_cursor();
                            }
                        }
                    }
                }
            }
            return;
        }

        if o.mode == OverlayMode::PickColor {
            if sym == Keysym::Escape {
                self.close_overlay();
            } else if !mods.ctrl
                && !mods.alt
                && !mods.logo
                && matches!(sym, Keysym::c | Keysym::C)
                && self.copy_color_at_cursor()
            {
                self.close_overlay();
            }
            return;
        }

        if self.overlays.as_ref().map(|o| o.picking).unwrap_or(false) {
            if sym == Keysym::Escape {
                if let Some(o) = self.overlays.as_mut() {
                    o.picking = false;
                    o.mark_all();
                }
            } else if !mods.ctrl && !mods.alt && !mods.logo && matches!(sym, Keysym::c | Keysym::C)
            {
                self.copy_color_at_cursor();
            }
            return;
        }

        let ctrl = mods.ctrl;
        let shift = mods.shift;

        // Global shortcuts valid in both phases.
        // Plain `C` copies the color under the cursor as hex + CSS rgba and
        // keeps the capture overlay open (works while selecting and after).
        if !ctrl && !mods.alt && !mods.logo && matches!(sym, Keysym::c | Keysym::C) {
            self.copy_color_at_cursor();
            return;
        }
        if ctrl && matches!(sym, Keysym::c | Keysym::C) {
            self.overlay_confirm(Confirm::Copy);
            return;
        }
        if ctrl && matches!(sym, Keysym::s | Keysym::S) {
            if shift {
                self.overlay_confirm(Confirm::QuickSave);
            } else {
                self.overlay_confirm(Confirm::Save);
            }
            return;
        }
        if ctrl && matches!(sym, Keysym::p | Keysym::P) {
            self.overlay_confirm(Confirm::Pin);
            return;
        }
        if ctrl && matches!(sym, Keysym::u | Keysym::U) {
            self.overlay_confirm(Confirm::Upload);
            return;
        }
        if ctrl && matches!(sym, Keysym::d | Keysym::D) {
            self.overlay_autoredact();
            return;
        }
        if ctrl && matches!(sym, Keysym::z | Keysym::Z) {
            if shift {
                // Snipaste: Ctrl+Shift+Z removes every annotation (undoable).
                if let Some(o) = self.overlays.as_mut() {
                    if o.phase == Phase::Annotating {
                        o.drawing = None;
                        o.erasing = false;
                        if o.doc.clear_all() {
                            o.mark_all();
                        }
                    }
                }
            } else {
                self.overlay_undo();
            }
            return;
        }
        if ctrl && matches!(sym, Keysym::y | Keysym::Y) {
            self.overlay_redo();
            return;
        }
        if ctrl && matches!(sym, Keysym::a | Keysym::A) {
            if let Some(o) = self.overlays.as_mut() {
                o.sel = Some((0.0, 0.0, o.ws_w, o.ws_h));
                o.sel_from = None;
                o.selecting = false;
                o.enter_annotating();
                o.mark_all();
            }
            return;
        }
        if sym == Keysym::Escape {
            self.close_overlay();
            return;
        }

        let phase = o.phase;
        match phase {
            Phase::Selecting => {
                if sym == Keysym::Return || sym == Keysym::KP_Enter {
                    if !o.config.auto_copy {
                        return;
                    }
                    // Copy the whole workspace immediately.
                    if let Some(o) = self.overlays.as_mut() {
                        o.sel = Some((0.0, 0.0, o.ws_w, o.ws_h));
                        o.enter_annotating();
                    }
                    self.overlay_confirm(Confirm::Copy);
                }
            }
            Phase::Annotating => {
                // Record the selected region as an animated GIF.
                if ctrl && matches!(sym, Keysym::g | Keysym::G) {
                    self.overlay_record_gif_selection();
                    return;
                }
                // OCR the selected region (Pro-style text recognition).
                if ctrl && matches!(sym, Keysym::o | Keysym::O) {
                    self.overlay_ocr_selection();
                    return;
                }
                // QR code recognition on the selected region (copies payload).
                if ctrl && matches!(sym, Keysym::q | Keysym::Q) {
                    self.overlay_qr_selection();
                    return;
                }
                if sym == Keysym::Return || sym == Keysym::KP_Enter {
                    if o.config.auto_copy {
                        self.overlay_confirm(Confirm::Copy);
                    }
                    return;
                }
                // Tool hotkeys.
                let tool = match sym {
                    Keysym::r | Keysym::R => Some(Tool::Rect),
                    Keysym::o | Keysym::O => Some(Tool::Ellipse),
                    Keysym::a | Keysym::A => Some(Tool::Arrow),
                    Keysym::l | Keysym::L => Some(Tool::Line),
                    Keysym::p | Keysym::P => Some(Tool::Pen),
                    Keysym::h | Keysym::H => Some(Tool::Marker),
                    Keysym::m | Keysym::M => Some(Tool::Mosaic),
                    Keysym::u | Keysym::U => Some(Tool::Blur),
                    Keysym::t | Keysym::T => Some(Tool::Text),
                    Keysym::n | Keysym::N => Some(Tool::Step),
                    Keysym::x | Keysym::X => Some(Tool::Eraser),
                    _ => None,
                };
                if let Some(t) = tool {
                    if !ctrl && !mods.alt {
                        if self
                            .overlays
                            .as_ref()
                            .map(|o| o.text.is_some())
                            .unwrap_or(false)
                        {
                            self.finish_text_edit(true);
                        }
                        if let Some(o) = self.overlays.as_mut() {
                            o.pointer_mode = false;
                            o.tool = t;
                            o.mark_all();
                        }
                        return;
                    }
                }
                // Color hotkeys 1..8.
                let num = match sym {
                    Keysym::_1 => Some(0),
                    Keysym::_2 => Some(1),
                    Keysym::_3 => Some(2),
                    Keysym::_4 => Some(3),
                    Keysym::_5 => Some(4),
                    Keysym::_6 => Some(5),
                    Keysym::_7 => Some(6),
                    Keysym::_8 => Some(7),
                    _ => None,
                };
                if let Some(i) = num {
                    if ctrl && !mods.alt {
                        if let Some(o) = self.overlays.as_mut() {
                            if i == ui::WHEEL_SLOT {
                                o.picking = true;
                            } else {
                                o.picking = false;
                                o.color_idx = i;
                            }
                            o.mark_all();
                        }
                        return;
                    }
                }
                // Plain 1/2 (Snipaste) and [ ] adjust brush width.
                if !ctrl && !mods.alt && matches!(sym, Keysym::_1 | Keysym::_2) {
                    let step = if sym == Keysym::_1 { -1.0 } else { 1.0 };
                    if let Some(o) = self.overlays.as_mut() {
                        o.width = (o.width + step).clamp(1.0, 40.0);
                        o.mark_all();
                    }
                    return;
                }
                // G toggles filled rect/ellipse annotations.
                if !ctrl && !mods.alt && matches!(sym, Keysym::g | Keysym::G) {
                    if let Some(o) = self.overlays.as_mut() {
                        o.fill = !o.fill;
                        o.mark_all();
                    }
                    return;
                }
                if sym == Keysym::bracketleft {
                    if let Some(o) = self.overlays.as_mut() {
                        o.width = (o.width - 1.0).clamp(1.0, 40.0);
                        o.mark_all();
                    }
                } else if sym == Keysym::bracketright {
                    if let Some(o) = self.overlays.as_mut() {
                        o.width = (o.width + 1.0).clamp(1.0, 40.0);
                        o.mark_all();
                    }
                } else if sym == Keysym::Delete || sym == Keysym::BackSpace {
                    // Remove last annotation.
                    self.overlay_undo();
                }
            }
        }
    }

    pub fn overlay_repeat_key(&mut self, _event: KeyEvent, _mods: Modifiers) {}

    fn overlay_toolbar_action(&mut self, item: ui::Item) {
        match item {
            ui::Item::Pointer => {
                if self
                    .overlays
                    .as_ref()
                    .map(|o| o.text.is_some())
                    .unwrap_or(false)
                {
                    self.finish_text_edit(true);
                }
                if let Some(o) = self.overlays.as_mut() {
                    o.pointer_mode = true;
                    o.hover = Some(item);
                    o.mark_all();
                }
            }
            ui::Item::Tool(t) => {
                if self
                    .overlays
                    .as_ref()
                    .map(|o| o.text.is_some())
                    .unwrap_or(false)
                {
                    self.finish_text_edit(true);
                }
                if let Some(o) = self.overlays.as_mut() {
                    o.pointer_mode = false;
                    o.tool = t;
                    o.hover = Some(item);
                    o.mark_all();
                }
            }
            ui::Item::Undo => self.overlay_undo(),
            ui::Item::Redo => self.overlay_redo(),
            ui::Item::Color(i) => {
                if let Some(o) = self.overlays.as_mut() {
                    if i == ui::WHEEL_SLOT {
                        o.picking = true;
                    } else {
                        o.picking = false;
                        o.color_idx = i;
                    }
                    o.mark_all();
                }
            }
            ui::Item::WidthMinus => {
                if let Some(o) = self.overlays.as_mut() {
                    o.width = (o.width - 1.0).clamp(1.0, 40.0);
                    o.mark_all();
                }
            }
            ui::Item::WidthPlus => {
                if let Some(o) = self.overlays.as_mut() {
                    o.width = (o.width + 1.0).clamp(1.0, 40.0);
                    o.mark_all();
                }
            }
            ui::Item::Fill => {
                if let Some(o) = self.overlays.as_mut() {
                    o.fill = !o.fill;
                    o.hover = Some(item);
                    o.mark_all();
                }
            }
            ui::Item::Pin => self.overlay_confirm(Confirm::Pin),
            ui::Item::Copy => self.overlay_confirm(Confirm::Copy),
            ui::Item::Upload => self.overlay_confirm(Confirm::Upload),
            ui::Item::Redact => self.overlay_autoredact(),
            ui::Item::Ocr => self.overlay_ocr_selection(),
            ui::Item::RecordGif => self.overlay_record_gif_selection(),
            ui::Item::Save => {
                if self.modifiers.shift {
                    self.overlay_confirm(Confirm::QuickSave);
                } else {
                    self.overlay_confirm(Confirm::Save);
                }
            }
            ui::Item::Cancel => self.close_overlay(),
        }
    }

    fn overlay_undo(&mut self) {
        if self
            .overlays
            .as_ref()
            .map(|o| o.text.is_some())
            .unwrap_or(false)
        {
            self.finish_text_edit(true);
        }
        if let Some(o) = self.overlays.as_mut() {
            if o.doc.undo() {
                o.mark_all();
            }
        }
    }

    fn overlay_redo(&mut self) {
        if let Some(o) = self.overlays.as_mut() {
            if o.doc.redo() {
                o.mark_all();
            }
        }
    }

    /// OCR the selected region of the frozen screenshot (raw pixels, before
    /// annotations) and copy the recognized text to the clipboard.
    fn overlay_ocr_selection(&mut self) {
        let crop = {
            let Some(o) = self.overlays.as_ref() else {
                return;
            };
            if o.phase != Phase::Annotating {
                return;
            }
            let Some((rx, ry, rw, rh)) = o.sel_img_rect() else {
                return;
            };
            let x0 = rx
                .round()
                .clamp(0.0, (o.base.width.saturating_sub(1)) as f64);
            let y0 = ry
                .round()
                .clamp(0.0, (o.base.height.saturating_sub(1)) as f64);
            let x1 = (rx + rw).round().clamp(x0 + 1.0, o.base.width as f64);
            let y1 = (ry + rh).round().clamp(y0 + 1.0, o.base.height as f64);
            o.base
                .crop(x0 as i64, y0 as i64, (x1 - x0) as u32, (y1 - y0) as u32)
        };
        self.start_ocr_frame(crop, "选区");
    }

    /// Decode QR codes in the selected region of the frozen screenshot and
    /// copy the payload(s) to the clipboard (Ctrl+Q).
    fn overlay_qr_selection(&mut self) {
        let crop = {
            let Some(o) = self.overlays.as_ref() else {
                return;
            };
            if o.phase != Phase::Annotating {
                return;
            }
            let Some((rx, ry, rw, rh)) = o.sel_img_rect() else {
                return;
            };
            let x0 = rx
                .round()
                .clamp(0.0, (o.base.width.saturating_sub(1)) as f64);
            let y0 = ry
                .round()
                .clamp(0.0, (o.base.height.saturating_sub(1)) as f64);
            let x1 = (rx + rw).round().clamp(x0 + 1.0, o.base.width as f64);
            let y1 = (ry + rh).round().clamp(y0 + 1.0, o.base.height as f64);
            o.base
                .crop(x0 as i64, y0 as i64, (x1 - x0) as u32, (y1 - y0) as u32)
        };
        self.qr_frame(crop, "选区");
    }

    /// Run the local privacy scanner on the current selection and drop
    /// opaque rectangles over every hit (Ctrl+D / toolbar button).
    pub fn overlay_autoredact(&mut self) {
        let Some(o) = self.overlays.as_ref() else { return };
        let Some((rx, ry, rw, rh)) = o.sel_img_rect() else {
            log::warn!("autoredact without selection");
            return;
        };
        let x0 = rx.round().clamp(0.0, (o.base.width.saturating_sub(1)) as f64);
        let y0 = ry.round().clamp(0.0, (o.base.height.saturating_sub(1)) as f64);
        let x1 = (rx + rw).round().clamp(x0 + 1.0, o.base.width as f64);
        let y1 = (ry + rh).round().clamp(y0 + 1.0, o.base.height as f64);
        let crop = o
            .base
            .crop(x0 as i64, y0 as i64, (x1 - x0) as u32, (y1 - y0) as u32);
        self.start_redact_frame(crop, x0, y0);
    }

    /// Record the current selection as an animated GIF (Ctrl+G / toolbar GIF).
    /// The overlay is closed first so it never appears in the captured GIF;
    /// the recorder captures the logical workspace region from the portal
    /// stream, cropped on the fixed FPS timeline.
    pub fn overlay_record_gif_selection(&mut self) {
        let Some(o) = self.overlays.as_ref() else {
            return;
        };
        let Some((x, y, w, h)) = o.selection_ws_rect() else {
            log::warn!("GIF record without selection");
            return;
        };
        if crate::record::is_recording() {
            crate::notify::notify(
                "正在录制 GIF",
                "已有 GIF 录制正在进行；按录制快捷键或托盘「停止录制 GIF」结束当前录制",
            );
            return;
        }
        let region = (
            x.round() as i32,
            y.round() as i32,
            w.round().max(1.0) as i32,
            h.round().max(1.0) as i32,
        );
        log::info!("GIF record selection region={region:?}");
        self.close_overlay();
        self.start_gif_recording(Some(region));
    }

    /// Render the current selection with annotations and deliver it.
    fn overlay_confirm(&mut self, action: Confirm) {
        if self
            .overlays
            .as_ref()
            .map(|o| o.text.is_some())
            .unwrap_or(false)
        {
            self.finish_text_edit(true);
        }
        let Some(o) = self.overlays.as_ref() else {
            return;
        };
        let Some((rx, ry, rw, rh)) = o.sel_img_rect() else {
            log::warn!("confirm without selection");
            return;
        };
        // Clamp the region to the image bounds.
        let x0 = rx.round().clamp(0.0, o.base.width as f64 - 1.0);
        let y0 = ry.round().clamp(0.0, o.base.height as f64 - 1.0);
        let x1 = (rx + rw).round().clamp(x0 + 1.0, o.base.width as f64);
        let y1 = (ry + rh).round().clamp(y0 + 1.0, o.base.height as f64);
        let region = (x0, y0, x1 - x0, y1 - y0);
        let frame = match annotate::render_region(&o.base_surface, &o.doc.shapes, region) {
            Ok(f) => f,
            Err(e) => {
                log::error!("render_region failed: {e:#}");
                notify::notify("WayPin 导出失败", &format!("{e:#}"));
                return;
            }
        };
        let cfg = o.config.clone();
        let sel_center = o.sel.map(|(x, y, w, h)| (x + w / 2.0, y + h / 2.0));

        let mut copied = false;
        let mut saved: Option<std::path::PathBuf> = None;

        match action {
            Confirm::Upload => {
                if cfg.history_limit > 0 {
                    if let Err(e) = history::add(&frame, "capture", cfg.history_limit) {
                        log::warn!("history add failed: {e:#}");
                    }
                }
                self.start_upload_frame(frame, "截图");
                self.close_overlay();
                return;
            }
            Confirm::Copy => {
                match frame
                    .to_png()
                    .map_err(anyhow::Error::from)
                    .and_then(|png| clipboard::copy_png(&png))
                {
                    Ok(()) => {
                        copied = true;
                        if cfg.notifications {
                            notify::notify(
                                "已复制到剪贴板",
                                &format!("{} × {} 像素", frame.width, frame.height),
                            );
                        }
                    }
                    Err(e) => {
                        log::error!("copy failed: {e:#}");
                        notify::notify("WayPin 复制失败", &format!("{e:#}"));
                    }
                }
                if cfg.auto_save {
                    saved = self.save_frame_quiet(&frame, &cfg);
                }
            }
            Confirm::Save => {
                // Save to a user-chosen location via the native dialog.
                if cfg.history_limit > 0 {
                    if let Err(e) = history::add(&frame, "capture", cfg.history_limit) {
                        log::warn!("history add failed: {e:#}");
                    }
                }
                self.close_overlay();
                crate::save::spawn_save_as(frame, cfg, "WayPin 保存截图");
                return;
            }
            Confirm::QuickSave => {
                saved = self.save_frame_quiet(&frame, &cfg);
                if saved.is_some() && cfg.save_also_copies {
                    if let Ok(png) = frame.to_png() {
                        if let Err(e) = clipboard::copy_png(&png) {
                            log::warn!("copy after save failed: {e:#}");
                        } else {
                            copied = true;
                        }
                    }
                }
            }
            Confirm::Pin => {
                self.close_overlay();
                self.pin_frame(frame, sel_center);
                return;
            }
        }
        let _ = (copied, &saved);
        if cfg.history_limit > 0 {
            if let Err(e) = history::add(&frame, "capture", cfg.history_limit) {
                log::warn!("history add failed: {e:#}");
            }
        }
        self.close_overlay();
    }

    fn save_frame_quiet(&self, frame: &Frame, cfg: &Config) -> Option<std::path::PathBuf> {
        let path = cfg.next_save_path(frame.width, frame.height);
        match frame.save(&path, &cfg.format, cfg.quality) {
            Ok(()) => {
                if cfg.notifications {
                    notify::notify("截图已快捷保存", &path.to_string_lossy());
                }
                Some(path)
            }
            Err(e) => {
                log::error!("save failed: {e:#}");
                notify::notify("WayPin 保存失败", &format!("{e:#}"));
                None
            }
        }
    }

    // -- text editing -------------------------------------------------------

    fn overlay_local_point(&self, wx: f64, wy: f64) -> (f64, f64) {
        if let Some(o) = self.overlays.as_ref() {
            if let Some(fs) = self.focused_surface.as_ref() {
                if let Some(s) = o.surfaces.iter().find(|s| s.wl.id() == fs.id()) {
                    return (wx - s.ox as f64, wy - s.oy as f64);
                }
            }
            // Fall back to the surface under the cursor.
            if let Some(s) = o.surfaces.iter().find(|s| {
                wx >= s.ox as f64
                    && wx < (s.ox + s.width as i32) as f64
                    && wy >= s.oy as f64
                    && wy < (s.oy + s.height as i32) as f64
            }) {
                return (wx - s.ox as f64, wy - s.oy as f64);
            }
        }
        (wx, wy)
    }

    fn enable_text_input_at(&mut self, ix: f64, iy: f64) {
        self.ensure_text_input();
        let (wx, wy) = match self.overlays.as_ref() {
            Some(o) => o.img_to_ws(ix, iy),
            None => return,
        };
        let local = self.overlay_local_point(wx, wy);
        let fs = self
            .overlays
            .as_ref()
            .map(|o| o.text_font_size())
            .unwrap_or(24.0);
        if let Some(ti) = self.text_input.as_ref() {
            ti.enable();
            ti.set_cursor_rectangle(
                local.0.round() as i32,
                local.1.round() as i32,
                (fs * 0.6).max(2.0) as i32,
                fs.ceil() as i32,
            );
            ti.set_content_type(
                smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentHint::None,
                smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose::Normal,
            );
            ti.commit();
        }
    }

    /// Re-anchor the IME candidate window at the moving text caret.
    fn update_overlay_text_cursor(&mut self) {
        let Some((wx, wy, fs)) = self.overlays.as_ref().and_then(|o| {
            let t = o.text.as_ref()?;
            let fs = o.text_font_size();
            let mut caret_x = t.x + measure_text(&t.text, fs, false).0;
            if !t.preedit.is_empty() {
                caret_x += measure_text(&t.preedit, fs, false).0;
            }
            let (wx, wy) = o.img_to_ws(caret_x, t.y);
            Some((wx, wy, fs))
        }) else {
            return;
        };
        let local = self.overlay_local_point(wx, wy);
        if let Some(ti) = self.text_input.as_ref() {
            ti.set_cursor_rectangle(
                local.0.round() as i32,
                local.1.round() as i32,
                (fs * 0.6).max(2.0) as i32,
                fs.ceil() as i32,
            );
            ti.commit();
        }
    }

    pub(crate) fn update_pin_text_cursor(&mut self, i: usize) {
        let Some((lx, ly, fs)) = self.pins.get(i).and_then(|pin| {
            let t = pin.text.as_ref()?;
            let inv_zoom = 1.0 / pin.zoom.max(0.01);
            let fs_frame = pin.text_font_size() * inv_zoom;
            let mut caret_x = t.x + measure_text(&t.text, fs_frame, false).0;
            if !t.preedit.is_empty() {
                caret_x += measure_text(&t.preedit, fs_frame, false).0;
            }
            let (lx, ly) = pin.frame_to_local(caret_x, t.y);
            Some((lx, ly, pin.text_font_size()))
        }) else {
            return;
        };
        if let Some(ti) = self.text_input.as_ref() {
            ti.set_cursor_rectangle(
                lx.round() as i32,
                ly.round() as i32,
                (fs * 0.6).max(2.0) as i32,
                fs.ceil() as i32,
            );
            ti.commit();
        }
    }

    pub fn text_commit(&mut self, s: &str) {
        if let Some(o) = self.overlays.as_mut() {
            if let Some(t) = o.text.as_mut() {
                t.text.push_str(s);
                t.preedit.clear();
                o.mark_all();
                self.update_overlay_text_cursor();
                return;
            }
        }
        let mut hit = None;
        for (i, pin) in self.pins.iter_mut().enumerate() {
            if let Some(t) = pin.text.as_mut() {
                t.text.push_str(s);
                t.preedit.clear();
                pin.dirty = true;
                hit = Some(i);
                break;
            }
        }
        if let Some(i) = hit {
            self.update_pin_text_cursor(i);
        }
    }

    pub fn text_preedit(&mut self, s: &str) {
        if let Some(o) = self.overlays.as_mut() {
            if let Some(t) = o.text.as_mut() {
                t.preedit = s.to_string();
                o.mark_all();
                self.update_overlay_text_cursor();
                return;
            }
        }
        let mut hit = None;
        for (i, pin) in self.pins.iter_mut().enumerate() {
            if let Some(t) = pin.text.as_mut() {
                t.preedit = s.to_string();
                pin.dirty = true;
                hit = Some(i);
                break;
            }
        }
        if let Some(i) = hit {
            self.update_pin_text_cursor(i);
        }
    }

    pub fn text_delete_before(&mut self, n: usize) {
        if let Some(o) = self.overlays.as_mut() {
            if let Some(t) = o.text.as_mut() {
                for _ in 0..n {
                    t.text.pop();
                }
                o.mark_all();
                self.update_overlay_text_cursor();
                return;
            }
        }
        let mut hit = None;
        for (i, pin) in self.pins.iter_mut().enumerate() {
            if let Some(t) = pin.text.as_mut() {
                for _ in 0..n {
                    t.text.pop();
                }
                pin.dirty = true;
                hit = Some(i);
                break;
            }
        }
        if let Some(i) = hit {
            self.update_pin_text_cursor(i);
        }
    }

    pub fn finish_text_edit(&mut self, commit: bool) {
        let Some(o) = self.overlays.as_mut() else {
            return;
        };
        let Some(t) = o.text.take() else { return };
        if let Some(ti) = self.text_input.as_ref() {
            ti.disable();
            ti.commit();
        }
        if commit && !t.text.trim().is_empty() {
            let id = o.doc.new_id();
            let color = o.current_color();
            let fs = o.text_font_size();
            let mut shape = Shape::new(id, Tool::Text, color, o.width, o.fill, t.x, t.y);
            shape.text = t.text;
            shape.font_size = fs;
            o.doc.push(shape);
        }
        o.mark_all();
    }
}

impl App {
    /// Color shown in the temporary palette slot (`None` before any pick).
    pub fn palette_temp(&self) -> annotate::Color {
        self.temp_color.unwrap_or(ui::TEMP_DEFAULT)
    }

    /// Save a freshly sampled color into the in-memory temporary slot and
    /// refresh every overlay/pin palette that shows it.
    pub fn set_temp_color(&mut self, color: annotate::Color) {
        self.temp_color = Some(color);
        if let Some(o) = self.overlays.as_mut() {
            o.temp_color = color;
            if o.color_idx == ui::TEMP_SLOT || o.picking {
                o.mark_all();
            }
        }
        for p in self.pins.iter_mut() {
            p.temp_color = color;
            if p.editing || p.color_idx == ui::TEMP_SLOT {
                p.dirty = true;
            }
        }
        if let Some(tb) = self.pin_toolbar.as_mut() {
            tb.dirty = true;
        }
    }

    /// Copy a sampled pixel as `#RRGGBB[AA]\nrgba(r, g, b, a)` to the clipboard.
    fn copy_color_pixel(&mut self, p: [u8; 4], notifications: bool) -> bool {
        let color = ui::color_from_rgba8(p);
        let hex_s = ui::color_to_hex(color);
        let rgba_s = ui::color_to_rgba(color);
        let text = ui::color_copy_text(color);
        let copied = match clipboard::copy_text(&text) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("color copy failed: {e:#}");
                if notifications {
                    notify::notify("颜色复制失败", &format!("{e:#}"));
                }
                false
            }
        };
        self.set_temp_color(color);
        if copied {
            log::info!("copied color: {hex_s} | {rgba_s}");
            if notifications {
                notify::notify("已复制颜色", &format!("{hex_s} · {rgba_s}"));
            }
        }
        copied
    }

    /// Quick copy for Shift+left on a sampled color: hex only (`#RRGGBB[AA]`).
    pub fn copy_color_hex_only(&mut self, color: annotate::Color, notifications: bool) -> bool {
        let text = ui::color_to_hex(color);
        let copied = match clipboard::copy_text(&text) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("color copy failed: {e:#}");
                if notifications {
                    notify::notify("颜色复制失败", &format!("{e:#}"));
                }
                false
            }
        };
        self.set_temp_color(color);
        if copied {
            log::info!("copied color hex: {text}");
            if notifications {
                notify::notify("已复制颜色", &text);
            }
        }
        copied
    }

    /// Quick copy for Shift+right on a sampled color: CSS `rgb(r, g, b)` only.
    pub fn copy_color_rgb_only(&mut self, color: annotate::Color, notifications: bool) -> bool {
        let text = ui::color_to_rgb(color);
        let copied = match clipboard::copy_text(&text) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("color copy failed: {e:#}");
                if notifications {
                    notify::notify("颜色复制失败", &format!("{e:#}"));
                }
                false
            }
        };
        self.set_temp_color(color);
        if copied {
            log::info!("copied color rgb: {text}");
            if notifications {
                notify::notify("已复制颜色", &text);
            }
        }
        copied
    }

    fn overlay_cursor_pixel(&self) -> Option<([u8; 4], bool)> {
        let o = self.overlays.as_ref()?;
        let (cx, cy) = o.cursor?;
        let (ix, iy) = o.ws_to_img(cx, cy);
        let px = ix.floor() as i64;
        let py = iy.floor() as i64;
        if px < 0 || py < 0 || px >= o.base.width as i64 || py >= o.base.height as i64 {
            return None;
        }
        Some((o.base.pixel(px, py), o.config.notifications))
    }

    fn copy_color_at_cursor(&mut self) -> bool {
        let Some((p, notifications)) = self.overlay_cursor_pixel() else {
            log::warn!("copy color: cursor is outside the captured image");
            return false;
        };
        self.copy_color_pixel(p, notifications)
    }

    /// Hidden debug helpers used to drive the capture overlay from scripts
    /// (there is no synthetic input injection on a pure Wayland session).
    pub fn debug_overlay(&mut self, parts: &[&str]) {
        match parts {
            ["ov-start", x, y, w, h] => {
                let (Some(x), Some(y), Some(w), Some(h)) = (
                    x.parse::<f64>().ok(),
                    y.parse::<f64>().ok(),
                    w.parse::<f64>().ok(),
                    h.parse::<f64>().ok(),
                ) else {
                    return;
                };
                if let Some(o) = self.overlays.as_mut() {
                    o.sel = Some((x, y, w, h));
                    o.sel_from = None;
                    o.selecting = false;
                    o.enter_annotating();
                    o.mark_all();
                }
            }
            ["ov-key", spec] => self.debug_overlay_key(spec),
            ["ov-pointer", action, wx, wy] => {
                let (Some(wx), Some(wy)) = (wx.parse::<f64>().ok(), wy.parse::<f64>().ok()) else {
                    return;
                };
                let Some(o) = self.overlays.as_ref() else {
                    return;
                };
                let Some(s) = o.surfaces.first() else { return };
                let wl = s.wl.clone();
                let (ox, oy) = (s.ox as f64, s.oy as f64);
                let kind = match *action {
                    "move" => PointerEventKind::Motion { time: 0 },
                    "press" => PointerEventKind::Press {
                        time: 0,
                        button: BTN_LEFT,
                        serial: 0,
                    },
                    "release" => PointerEventKind::Release {
                        time: 0,
                        button: BTN_LEFT,
                        serial: 0,
                    },
                    "right" => PointerEventKind::Press {
                        time: 0,
                        button: BTN_RIGHT,
                        serial: 0,
                    },
                    _ => return,
                };
                let ev = PointerEvent {
                    surface: wl,
                    position: (wx - ox, wy - oy),
                    kind,
                };
                self.overlay_pointer(0, &ev);
                if let Some(o) = self.overlays.as_mut() {
                    o.mark_all();
                }
            }
            ["ov-pen", action, x, y, p] => {
                let (Some(wx), Some(wy), Some(p)) = (
                    x.parse::<f64>().ok(),
                    y.parse::<f64>().ok(),
                    p.parse::<f64>().ok(),
                ) else {
                    return;
                };
                let Some(o) = self.overlays.as_ref() else {
                    return;
                };
                let Some(s) = o.surfaces.first() else { return };
                let wl = s.wl.clone();
                let (ox, oy) = (s.ox as f64, s.oy as f64);
                let kind = match *action {
                    "move" => PointerEventKind::Motion { time: 0 },
                    "press" => PointerEventKind::Press {
                        time: 0,
                        button: BTN_LEFT,
                        serial: 0,
                    },
                    "release" => PointerEventKind::Release {
                        time: 0,
                        button: BTN_LEFT,
                        serial: 0,
                    },
                    _ => return,
                };
                self.input_pressure = p.clamp(0.05, 1.0);
                self.input_eraser = false;
                let ev = PointerEvent {
                    surface: wl,
                    position: (wx - ox, wy - oy),
                    kind,
                };
                self.overlay_pointer(0, &ev);
                if let Some(o) = self.overlays.as_mut() {
                    o.mark_all();
                }
            }
            ["ov-toolbar", name] => {
                let item = match *name {
                    "pointer" | "mouse" => ui::Item::Pointer,
                    "rect" => ui::Item::Tool(Tool::Rect),
                    "ellipse" => ui::Item::Tool(Tool::Ellipse),
                    "arrow" => ui::Item::Tool(Tool::Arrow),
                    "line" => ui::Item::Tool(Tool::Line),
                    "pen" => ui::Item::Tool(Tool::Pen),
                    "marker" => ui::Item::Tool(Tool::Marker),
                    "mosaic" => ui::Item::Tool(Tool::Mosaic),
                    "blur" => ui::Item::Tool(Tool::Blur),
                    "text" => ui::Item::Tool(Tool::Text),
                    "step" => ui::Item::Tool(Tool::Step),
                    "eraser" => ui::Item::Tool(Tool::Eraser),
                    "undo" => ui::Item::Undo,
                    "redo" => ui::Item::Redo,
                    "fill" => ui::Item::Fill,
                    "copy" => ui::Item::Copy,
                    "upload" => ui::Item::Upload,
                    "redact" => ui::Item::Redact,
                    "ocr" => ui::Item::Ocr,
                    "gif" => ui::Item::RecordGif,
                    "save" => ui::Item::Save,
                    "pin" => ui::Item::Pin,
                    "cancel" => ui::Item::Cancel,
                    other => {
                        if let Some(c) = other
                            .strip_prefix("color")
                            .and_then(|n| n.parse::<usize>().ok())
                        {
                            ui::Item::Color(c)
                        } else {
                            log::warn!("debug ov-toolbar: unknown item {other}");
                            return;
                        }
                    }
                };
                self.overlay_toolbar_action(item);
                if let Some(o) = self.overlays.as_mut() {
                    o.mark_all();
                }
            }
            ["ov-mods", spec] => {
                self.modifiers = Modifiers {
                    shift: *spec == "shift",
                    ctrl: *spec == "ctrl",
                    alt: *spec == "alt",
                    ..Default::default()
                };
            }
            ["ov-type", text] => {
                self.text_commit(text);
                if let Some(o) = self.overlays.as_mut() {
                    o.mark_all();
                }
                for p in self.pins.iter_mut() {
                    p.dirty = true;
                }
            }
            ["ov-autoredact"] => {
                self.overlay_autoredact();
            }
            ["ov-state"] => {
                if let Some(o) = self.overlays.as_ref() {
                    log::info!(
                        "overlay: phase={:?} sel={:?} tool={:?} pointer={} fill={} width={} shapes={} drawing={} toolbar={:?}",
                        o.phase,
                        o.sel,
                        o.tool,
                        o.pointer_mode,
                        o.fill,
                        o.width,
                        o.doc.shapes.len(),
                        o.drawing.is_some(),
                        o.toolbar_rect
                    );
                    for (k, sh) in o.doc.shapes.iter().enumerate() {
                        log::info!(
                            "  shape {k}: tool={:?} fill={} p={:.2} pts={} pressures={} ({:.0},{:.0})-({:.0},{:.0}) w={:.1}",
                            sh.tool,
                            sh.fill,
                            sh.pressure,
                            sh.points.len(),
                            sh.pressures.len(),
                            sh.x0,
                            sh.y0,
                            sh.x1,
                            sh.y1,
                            sh.width
                        );
                    }
                } else {
                    log::info!("overlay: none");
                }
            }
            _ => log::warn!("unknown overlay debug command: {parts:?}"),
        }
    }

    fn debug_overlay_key(&mut self, spec: &str) {
        let mut ctrl = false;
        let mut shift = false;
        let mut name = spec;
        loop {
            if let Some(rest) = name.strip_prefix("ctrl+") {
                ctrl = true;
                name = rest;
            } else if let Some(rest) = name.strip_prefix("shift+") {
                shift = true;
                name = rest;
            } else {
                break;
            }
        }
        let keysym = match name {
            "space" => Keysym::space,
            "esc" => Keysym::Escape,
            "enter" => Keysym::Return,
            "backspace" => Keysym::BackSpace,
            "delete" => Keysym::Delete,
            "1" => Keysym::_1,
            "2" => Keysym::_2,
            "3" => Keysym::_3,
            "4" => Keysym::_4,
            "8" => Keysym::_8,
            "r" => Keysym::r,
            "o" => Keysym::o,
            "q" => Keysym::q,
            "a" => Keysym::a,
            "p" => Keysym::p,
            "h" => Keysym::h,
            "m" => Keysym::m,
            "u" => Keysym::u,
            "t" => Keysym::t,
            "x" => Keysym::x,
            "g" => Keysym::g,
            "c" => Keysym::c,
            "C" => Keysym::C,
            "s" => Keysym::s,
            "S" => Keysym::S,
            "z" => Keysym::z,
            "Z" => Keysym::Z,
            "y" => Keysym::y,
            "p" => Keysym::p,
            "P" => Keysym::P,
            "bracketleft" => Keysym::bracketleft,
            "bracketright" => Keysym::bracketright,
            _ => {
                log::warn!("debug ov-key: unknown key {name}");
                return;
            }
        };
        let mods = Modifiers {
            ctrl,
            shift,
            ..Default::default()
        };
        let ev = KeyEvent {
            time: 0,
            raw_code: 0,
            keysym,
            utf8: None,
        };
        self.overlay_key(ev, mods);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Confirm {
    Copy,
    Upload,
    Save,
    QuickSave,
    Pin,
}

impl Overlay {
    fn enter_annotating(&mut self) {
        self.phase = Phase::Annotating;
        self.toolbar_layout();
    }
}

fn norm_rect(fx: f64, fy: f64, sx: f64, sy: f64, wmax: f64, hmax: f64) -> (f64, f64, f64, f64) {
    let x0 = fx.min(sx).clamp(0.0, wmax);
    let y0 = fy.min(sy).clamp(0.0, hmax);
    let x1 = fx.max(sx).clamp(0.0, wmax);
    let y1 = fy.max(sy).clamp(0.0, hmax);
    (x0, y0, x1 - x0, y1 - y0)
}

fn snap_point(x: f64, y: f64, enabled: bool, o: &Overlay) -> (f64, f64) {
    if !enabled {
        return (x.clamp(0.0, o.ws_w), y.clamp(0.0, o.ws_h));
    }
    let threshold = 8.0;
    let mut nx = x.clamp(0.0, o.ws_w);
    let mut ny = y.clamp(0.0, o.ws_h);
    for s in &o.surfaces {
        let sx0 = s.ox as f64;
        let sy0 = s.oy as f64;
        let sx1 = sx0 + s.width as f64;
        let sy1 = sy0 + s.height as f64;
        if (x - sx0).abs() <= threshold && y >= sy0 && y <= sy1 {
            nx = sx0;
        } else if (x - sx1).abs() <= threshold && y >= sy0 && y <= sy1 {
            nx = sx1;
        }
        if (y - sy0).abs() <= threshold && x >= sx0 && x <= sx1 {
            ny = sy0;
        } else if (y - sy1).abs() <= threshold && x >= sx0 && x <= sx1 {
            ny = sy1;
        }
    }
    (nx, ny)
}

/// Bounding box of a shape in workspace coordinates (for dirty regions).
fn shape_ws_bbox(
    shape: &Shape,
    sx: f64,
    sy: f64,
    origin: (i32, i32),
) -> Option<(f64, f64, f64, f64)> {
    let (x0, y0, x1, y1) = shape.bbox();
    let to_ws = |x: f64, y: f64| (x / sx + origin.0 as f64, y / sy + origin.1 as f64);
    let (wx0, wy0) = to_ws(x0, y0);
    let (wx1, wy1) = to_ws(x1, y1);
    Some((wx0, wy0, wx1 - wx0, wy1 - wy0))
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn draw_overlay_surface(ctx: &CairoContext, o: &Overlay, idx: usize, out_scale: u32) {
    let s = &o.surfaces[idx];
    let (ox, oy) = (s.ox as f64, s.oy as f64);
    let lw = s.width as f64;
    let lh = s.height as f64;
    ctx.save();
    ctx.scale(out_scale as f64, out_scale as f64);
    // Draw in workspace coordinates.
    ctx.translate(-ox, -oy);

    let paint_base = |ctx: &CairoContext| {
        ctx.save();
        ctx.translate(o.origin.0 as f64, o.origin.1 as f64);
        ctx.scale(1.0 / o.sx, 1.0 / o.sy);
        let _ = ctx.set_source_surface(&o.base_surface, 0.0, 0.0);
        ctx.source().set_filter(Filter::Nearest);
        let _ = ctx.paint();
        ctx.restore();
    };

    // Background screenshot.
    paint_base(ctx);

    if o.mode == OverlayMode::Capture {
        match o.phase {
            Phase::Selecting => {
                // Dim everything, then reveal the selection.
                ctx.set_source_rgba(0.0, 0.0, 0.0, 0.45);
                let _ = ctx.paint();
                if let Some((x, y, w, h)) = o.sel {
                    ctx.save();
                    ctx.rectangle(x, y, w, h);
                    ctx.clip();
                    paint_base(ctx);
                    ctx.restore();
                    // Selection border.
                    ctx.set_source_rgba(0.24, 0.56, 1.0, 0.98);
                    ctx.set_line_width(1.5);
                    ctx.rectangle(x + 0.75, y + 0.75, (w - 1.5).max(0.0), (h - 1.5).max(0.0));
                    let _ = ctx.stroke();
                    if w >= 20.0 && h >= 20.0 {
                        let label = format!("{} × {}", w.round() as i64, h.round() as i64);
                        let (tw, th) = measure_text(&label, 13.0, false);
                        let bw = tw + 14.0;
                        let bh = th + 6.0;
                        let bx = x.max(4.0).min(o.ws_w - bw - 4.0);
                        let mut by = y - bh - 6.0;
                        if by < 4.0 {
                            by = y + 6.0;
                        }
                        rounded_rect_path(ctx, bx, by, bw, bh, 5.0);
                        ctx.set_source_rgba(0.06, 0.065, 0.08, 0.88);
                        let _ = ctx.fill();
                        draw_text(
                            ctx,
                            &label,
                            bx + 7.0,
                            by + 3.0,
                            13.0,
                            [0.95, 0.96, 0.98, 1.0],
                            false,
                        );
                    }
                } else if !o.selecting {
                    // Reveal and outline the auto-detected UI element under
                    // the pointer so a single click can capture just it.
                    if let Some((x, y, w, h)) = o.ui_hover {
                        ctx.save();
                        ctx.rectangle(x, y, w, h);
                        ctx.clip();
                        paint_base(ctx);
                        ctx.restore();
                        ctx.set_source_rgba(0.24, 0.56, 1.0, 0.98);
                        ctx.set_line_width(1.8);
                        ctx.rectangle(x + 0.9, y + 0.9, (w - 1.8).max(0.0), (h - 1.8).max(0.0));
                        let _ = ctx.stroke();
                        let label = format!("元素 {} × {}", w.round() as i64, h.round() as i64);
                        let (tw, th) = measure_text(&label, 12.5, false);
                        let bw = tw + 12.0;
                        let bh = th + 5.0;
                        let bx = x.max(4.0).min(o.ws_w - bw - 4.0);
                        let mut by = y - bh - 4.0;
                        if by < 4.0 {
                            by = y + 4.0;
                        }
                        rounded_rect_path(ctx, bx, by, bw, bh, 4.0);
                        ctx.set_source_rgba(0.10, 0.32, 0.78, 0.92);
                        let _ = ctx.fill();
                        draw_text(
                            ctx,
                            &label,
                            bx + 6.0,
                            by + 2.5,
                            12.5,
                            [1.0, 1.0, 1.0, 1.0],
                            false,
                        );
                    }
                }
            }
            Phase::Annotating => {
                if let Some((x, y, w, h)) = o.sel {
                    // Dim the area outside the selection.
                    ctx.save();
                    ctx.set_source_rgba(0.0, 0.0, 0.0, 0.45);
                    let _ = ctx.paint();
                    ctx.restore();
                    // Reveal the selected region.
                    ctx.save();
                    ctx.rectangle(x, y, w, h);
                    ctx.clip();
                    paint_base(ctx);
                    ctx.restore();
                    // Soft drop shadow just outside the selection border.
                    ctx.save();
                    ctx.set_fill_rule(cairo::FillRule::EvenOdd);
                    ctx.rectangle(ox, oy, lw, lh);
                    ctx.rectangle(x, y, w, h);
                    ctx.clip();
                    for (sw, a) in [(24.0, 0.05), (16.0, 0.08), (9.0, 0.12), (4.0, 0.18)] {
                        ctx.set_source_rgba(0.0, 0.0, 0.0, a);
                        ctx.set_line_width(sw);
                        ctx.rectangle(x, y, w, h);
                        let _ = ctx.stroke();
                    }
                    ctx.restore();
                    // Selection border.
                    ctx.set_source_rgba(0.24, 0.56, 1.0, 0.95);
                    ctx.set_line_width(1.5);
                    ctx.rectangle(x + 0.75, y + 0.75, (w - 1.5).max(0.0), (h - 1.5).max(0.0));
                    let _ = ctx.stroke();
                    // Eight resize handles: four corners plus four edge
                    // midpoints (matching `selection_handle_at` hit testing).
                    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
                    let mut handles = vec![(x, y), (x + w, y), (x, y + h), (x + w, y + h)];
                    if w >= 24.0 {
                        handles.push((cx, y));
                        handles.push((cx, y + h));
                    }
                    if h >= 24.0 {
                        handles.push((x, cy));
                        handles.push((x + w, cy));
                    }
                    for (hx, hy) in handles {
                        ctx.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                        ctx.rectangle(hx - 4.0, hy - 4.0, 8.0, 8.0);
                        let _ = ctx.fill_preserve();
                        ctx.set_source_rgba(0.24, 0.56, 1.0, 1.0);
                        ctx.set_line_width(1.4);
                        let _ = ctx.stroke();
                    }
                    // Annotations in image coordinates, clipped to the selection.
                    ctx.save();
                    ctx.rectangle(x, y, w, h);
                    ctx.clip();
                    draw_annotations(ctx, o);
                    ctx.restore();
                } else {
                    draw_annotations(ctx, o);
                }
                // Toolbar.
                if let Some((tx, ty, tw, th)) = o.toolbar_rect {
                    if tx < ox + lw + 2.0
                        && tx + tw > ox - 2.0
                        && ty < oy + lh + 2.0
                        && ty + th > oy - 2.0
                    {
                        ctx.save();
                        ctx.translate(tx, ty);
                        ui::draw_toolbar(
                            ctx,
                            tw,
                            if o.active == Some(idx) { o.hover } else { None },
                            o.tool,
                            o.pointer_mode,
                            o.color_idx,
                            o.temp_color,
                            o.width,
                            o.fill,
                            o.doc.can_undo(),
                            o.doc.can_redo(),
                            true,
                        );
                        ctx.restore();
                    }
                }
            }
        }
    }

    // Crosshair.
    if let Some((cx, cy)) = o.cursor {
        let show_cross = o.mode == OverlayMode::PickColor
            || o.picking
            || (o.mode == OverlayMode::Capture && o.phase == Phase::Selecting);
        if show_cross {
            ctx.save();
            ctx.set_source_rgba(0.24, 0.56, 1.0, 0.75);
            ctx.set_line_width(1.0);
            ctx.move_to(ox, cy.round() + 0.5);
            ctx.line_to(ox + lw, cy.round() + 0.5);
            ctx.move_to(cx.round() + 0.5, oy);
            ctx.line_to(cx.round() + 0.5, oy + lh);
            ctx.stroke().ok();
            ctx.restore();
        }
        // Magnifier on the active surface.
        if o.active == Some(idx) && should_show_magnifier(o) {
            draw_magnifier(ctx, o, cx, cy, ox, oy, lw, lh);
        }
        // Text caret.
        if o.text.is_some() {
            draw_text_session_caret(ctx, o);
        }
    }

    // Hint pill on active surface.
    if o.active == Some(idx) {
        let hint = if o.picking {
            "单击拾色 · Shift+左复制HEX · Shift+右复制RGB · C 复制HEX+RGBA · Esc/右键取消"
        } else {
            match (o.mode, o.phase) {
                (OverlayMode::PickColor, _) => {
                    "单击/C 复制HEX+RGBA · Shift+左 HEX · Shift+右 RGB · Esc/右键取消"
                }
                (OverlayMode::Capture, Phase::Selecting) => {
                    "拖动框选 · C 复制颜色(HEX+RGBA) · Enter 整屏复制 · Esc 取消"
                }
                (OverlayMode::Capture, Phase::Annotating) if o.pointer_mode => {
                    "左键拖动重新框选 · 左右键一起拖动移动选区 · Enter 复制 · Ctrl+S 保存 · Ctrl+O 识别文字 · Esc 取消"
                }
                (OverlayMode::Capture, Phase::Annotating) => {
                    "Enter 复制 · Ctrl+S 保存 · Ctrl+P 贴图 · Ctrl+G 录制 GIF · Ctrl+O 识别文字 · Ctrl+Q 识别二维码 · C 复制颜色 · 1/2 粗细 · Ctrl+Shift+Z 清空 · Esc 取消"
                }
            }
        };
        let (tw, th) = measure_text(hint, 13.0, false);
        let bw = tw + 24.0;
        let bh = th + 12.0;
        let bx = ox + (lw - bw) / 2.0;
        let by = oy + 14.0;
        rounded_rect_path(ctx, bx, by, bw, bh, bh / 2.0);
        ctx.set_source_rgba(0.06, 0.065, 0.08, 0.82);
        let _ = ctx.fill();
        draw_text(
            ctx,
            hint,
            bx + 12.0,
            by + 6.0,
            13.0,
            [0.93, 0.94, 0.96, 1.0],
            false,
        );
    }

    ctx.restore();
}

fn should_show_magnifier(o: &Overlay) -> bool {
    if o.picking {
        return true;
    }
    match o.mode {
        OverlayMode::PickColor => true,
        OverlayMode::Capture => o.phase == Phase::Selecting && o.config.magnifier,
    }
}

fn draw_annotations(ctx: &CairoContext, o: &Overlay) {
    ctx.save();
    ctx.translate(o.origin.0 as f64, o.origin.1 as f64);
    ctx.scale(1.0 / o.sx, 1.0 / o.sy);
    let mut cache = RenderCache::default();
    for shape in &o.doc.shapes {
        annotate::draw_shape(ctx, shape, &o.base_surface, &mut cache);
    }
    if let Some(shape) = &o.drawing {
        annotate::draw_shape(ctx, shape, &o.base_surface, &mut cache);
    }
    // Live text session.
    if let Some(t) = &o.text {
        let fs = o.text_font_size();
        let color = o.current_color();
        let fg = annotate::text_fg(color, o.fill);
        if !t.text.is_empty() {
            annotate::draw_text_shape(ctx, &t.text, t.x, t.y, fs, color, o.fill);
        }
        let (tw, th) = measure_text(&t.text, fs, false);
        let px = t.x + tw;
        let mut caret_x = px;
        if !t.preedit.is_empty() {
            let (pw, _) = draw_text(ctx, &t.preedit, px, t.y, fs, fg, false);
            // Underline preedit.
            ctx.set_source_rgba(fg[0] as f64, fg[1] as f64, fg[2] as f64, 0.9);
            ctx.set_line_width(1.5);
            ctx.move_to(px, t.y + th + 2.0);
            ctx.line_to(px + pw, t.y + th + 2.0);
            ctx.stroke().ok();
            caret_x = px + pw;
        }
        // Caret.
        ctx.set_source_rgba(fg[0] as f64, fg[1] as f64, fg[2] as f64, 0.95);
        ctx.set_line_width(1.6);
        ctx.move_to(caret_x + 1.0, t.y + 2.0);
        ctx.line_to(caret_x + 1.0, t.y + th + 2.0);
        ctx.stroke().ok();
    }
    ctx.restore();
}

fn draw_text_session_caret(_ctx: &CairoContext, _o: &Overlay) {}

fn draw_magnifier(
    ctx: &CairoContext,
    o: &Overlay,
    cx: f64,
    cy: f64,
    ox: f64,
    oy: f64,
    lw: f64,
    lh: f64,
) {
    let cells = 15i32;
    let cell = 10.0f64;
    let grid = cells as f64 * cell;
    let info_h = 30.0f64;
    let box_w = grid;
    let box_h = grid + info_h;
    let (ix, iy) = o.ws_to_img(cx, cy);
    let px = ix.floor() as i64;
    let py = iy.floor() as i64;
    let half = (cells as i64) / 2;

    // Placement: right-bottom of cursor, flipping near the output edges.
    let mut bx = cx + 26.0;
    let mut by = cy + 26.0;
    if bx + box_w + 8.0 > ox + lw {
        bx = cx - 26.0 - box_w;
    }
    if by + box_h + 8.0 > oy + lh {
        by = cy - 26.0 - box_h;
    }
    bx = bx.max(ox + 4.0).min(ox + lw - box_w - 4.0);
    by = by.max(oy + 4.0).min(oy + lh - box_h - 4.0);

    // Panel background.
    rounded_rect_path(ctx, bx - 3.0, by - 3.0, box_w + 6.0, box_h + 6.0, 8.0);
    ctx.set_source_rgba(0.07, 0.075, 0.09, 0.97);
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.14);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();

    // Pixel grid.
    ctx.save();
    ctx.rectangle(bx, by, grid, grid);
    ctx.clip();
    for gy in 0..cells {
        for gx in 0..cells {
            let sx = px - half + gx as i64;
            let sy = py - half + gy as i64;
            let p = o.base.pixel(sx, sy);
            ctx.set_source_rgba(
                p[0] as f64 / 255.0,
                p[1] as f64 / 255.0,
                p[2] as f64 / 255.0,
                1.0,
            );
            ctx.rectangle(bx + gx as f64 * cell, by + gy as f64 * cell, cell, cell);
            let _ = ctx.fill();
        }
    }
    // Grid lines.
    ctx.set_source_rgba(0.0, 0.0, 0.0, 0.18);
    ctx.set_line_width(0.5);
    for i in 0..=cells {
        let p = bx + i as f64 * cell;
        ctx.move_to(p, by);
        ctx.line_to(p, by + grid);
        let q = by + i as f64 * cell;
        ctx.move_to(bx, q);
        ctx.line_to(bx + grid, q);
    }
    let _ = ctx.stroke();
    ctx.restore();
    // Center pixel highlight.
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.95);
    ctx.set_line_width(1.6);
    ctx.rectangle(bx + half as f64 * cell, by + half as f64 * cell, cell, cell);
    let _ = ctx.stroke();

    // Info bar.
    let center = o.base.pixel(px, py);
    let hexs = hex(center);
    ctx.set_source_rgba(
        center[0] as f64 / 255.0,
        center[1] as f64 / 255.0,
        center[2] as f64 / 255.0,
        1.0,
    );
    rounded_rect_path(ctx, bx + 5.0, by + grid + 6.0, 18.0, 18.0, 4.0);
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.35);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();
    draw_text(
        ctx,
        &hexs,
        bx + 29.0,
        by + grid + 7.0,
        13.0,
        [0.95, 0.96, 0.98, 1.0],
        true,
    );
    let coord = format!("{}, {}", px, py);
    draw_text(
        ctx,
        &coord,
        bx + 92.0,
        by + grid + 8.0,
        12.0,
        [0.62, 0.65, 0.72, 1.0],
        false,
    );
}
