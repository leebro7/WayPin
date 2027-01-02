//! Pinned images ("贴图"): small always-on-top layer-shell windows that show a
//! screenshot, can be dragged, zoomed, rotated, flipped, made translucent or
//! click-through, and carry a right-click context menu.

use crate::annotate::{self, Doc, RenderCache, Shape, Tool};
use crate::app::{App, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, paint_buffer};
use crate::clipboard;
use crate::frame::Frame;
use crate::notify;
use crate::overlay::TextSession;
use crate::save;
use crate::text::{draw_text, measure_text, rounded_rect_path};
use crate::ui;
use cairo::{Context as CairoContext, Filter, Format, ImageSurface, Operator};
use smithay_client_toolkit::compositor::{CompositorState, Region};
use smithay_client_toolkit::reexports::client::Proxy;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_shm, wl_surface};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::shm::slot::{Buffer, Slot, SlotPool};
use smithay_client_toolkit::seat::pointer::{CursorIcon, PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerSurface,
};

pub const PIN_SHADOW_PAD: i32 = 12;
/// High bit tagging `wl_callback.done` tokens used as pin frame callbacks
/// (ordinary `wl_display.sync` tokens never have it).
pub(crate) const PIN_FRAME_FLAG: u64 = 1 << 63;

/// One full-output layer-shell canvas that a pin is drawn into.
///
/// Pin movement never changes the layer surface geometry/margin (KWin does
/// not repaint the old region of a moved layer surface, which left long
/// trails while dragging with a mouse). Instead each pin owns a stable
/// output-sized transparent canvas and moving it only redraws the pin at a
/// new offset inside the canvas buffer. Extra canvases are created lazily when
/// a pin is dragged onto another output.
pub struct PinCanvas {
    pub layer: LayerSurface,
    pub wl: wl_surface::WlSurface,
    pub output: wl_output::WlOutput,
    pub ox: i32,
    pub oy: i32,
    pub out_w: i32,
    pub out_h: i32,
    pub scale: i32,
    pub configured: bool,
    /// Pin rect (clipped, canvas-local logical coordinates) of the desired
    /// canvas state; `None` when the pin is outside this canvas.
    pub rect: Option<(i32, i32, i32, i32)>,
    /// Persistent double buffers for this canvas (allocated on first draw).
    pub bufs: Vec<CanvasBuf>,
}

/// One persistent SHM buffer owned by a [`PinCanvas`].
///
/// Buffers are reused across frames: creating a fresh output-sized SHM slot
/// per pointer event (as the first version did) forced a new 8 MB allocation
/// and full remap on every motion, which made dragging stutter badly.
pub struct CanvasBuf {
    pub slot: Slot,
    pub buffer: Buffer,
    /// Canvas-local regions whose pixels in this buffer no longer match the
    /// current pin state and must be regenerated before the buffer is reused.
    pub stale: Vec<(i32, i32, i32, i32)>,
}

/// Merge overlapping or touching rectangles; caps the list by collapsing it
/// to the bounding box when it grows too long.
fn merge_rects(mut list: Vec<(i32, i32, i32, i32)>) -> Vec<(i32, i32, i32, i32)> {
    list.retain(|r| r.2 > 0 && r.3 > 0);
    loop {
        let mut changed = false;
        'outer: for a in 0..list.len() {
            for b in (a + 1)..list.len() {
                let (p, q) = (list[a], list[b]);
                if p.0 <= q.0 + q.2 && q.0 <= p.0 + p.2 && p.1 <= q.1 + q.3 && q.1 <= p.1 + p.3 {
                    let x0 = p.0.min(q.0);
                    let y0 = p.1.min(q.1);
                    let x1 = (p.0 + p.2).max(q.0 + q.2);
                    let y1 = (p.1 + p.3).max(q.1 + q.3);
                    list[a] = (x0, y0, x1 - x0, y1 - y0);
                    list.remove(b);
                    changed = true;
                    break 'outer;
                }
            }
        }
        if !changed {
            break;
        }
        if list.len() > 8 {
            let mut u = list[0];
            for r in &list[1..] {
                let x0 = u.0.min(r.0);
                let y0 = u.1.min(r.1);
                let x1 = (u.0 + u.2).max(r.0 + r.2);
                let y1 = (u.1 + u.3).max(r.1 + r.3);
                u = (x0, y0, x1 - x0, y1 - y0);
            }
            return vec![u];
        }
    }
    list
}

pub(crate) fn rect_add(list: &mut Vec<(i32, i32, i32, i32)>, r: (i32, i32, i32, i32)) {
    if r.2 <= 0 || r.3 <= 0 {
        return;
    }
    list.push(r);
    *list = merge_rects(std::mem::take(list));
}

pub struct Pin {
    // Primary canvas (the output the pin was created on). Its geometry is
    // fixed to the full output; `x`/`y` are the pin's workspace position.
    pub layer: LayerSurface,
    pub wl: wl_surface::WlSurface,
    /// Canvases for additional outputs the pin has been dragged onto.
    pub extra: Vec<PinCanvas>,
    pub frame: Frame,
    pub surface: ImageSurface,
    pub output: wl_output::WlOutput,
    pub ox: i32,
    pub oy: i32,
    pub out_w: i32,
    pub out_h: i32,
    /// Top-left of the layer surface (including padding) in workspace coordinates.
    pub x: i32,
    pub y: i32,
    /// Surface logical size (content + 2 * padding).
    pub w: u32,
    pub h: u32,
    pub zoom: f64,
    pub opacity: f64,
    pub rotation: i32,
    pub flip_h: bool,
    pub flip_v: bool,
    pub border: bool,
    pub shadow: bool,
    pub passthrough: bool,
    pub scale: i32,
    pub configured: bool,
    /// Token of the `wl_display.sync` fence sent after the latest `set_size`.
    /// While pending, configure events may still belong to the old size and
    /// must not permit a buffer attach yet.
    pub sync_fence: Option<u64>,
    /// A configure event arrived while `sync_fence` was pending.
    pub resized_configured: bool,
    pub dirty: bool,
    /// Pin rect (clipped, canvas-local logical coords) of the primary canvas.
    pub rect: Option<(i32, i32, i32, i32)>,
    /// Persistent double buffers for the primary canvas.
    pub bufs: Vec<CanvasBuf>,
    /// Pending frame-callback token used only as a retry wakeup when a redraw
    /// had to be skipped because both buffers were still in use.
    pub frame_token: Option<u64>,
    /// Pointer offset inside the surface while dragging.
    pub drag: Option<(f64, f64)>,
    pub last_click: Option<(std::time::Instant, f64, f64)>,
    /// Post-pin annotations ("贴后小补"), in frame image coordinates so they
    /// zoom, rotate and flip together with the pinned image.
    pub doc: Doc,
    /// Annotation editing mode: pointer draws instead of moving the pin.
    pub editing: bool,
    pub tool: Tool,
    pub color_idx: usize,
    /// Color currently shown in the temporary palette slot.
    pub temp_color: annotate::Color,
    /// While true, the next left click samples a color from the pin image.
    pub picking: bool,
    pub width: f64,
    pub fill: bool,
    pub drawing: Option<Shape>,
    pub erasing: bool,
    pub text: Option<TextSession>,
    /// Group id shared by pins that move together (`Ctrl+G`).
    pub group: Option<u32>,
    /// Original encoded bytes when this pin came from a GIF file / clipboard
    /// GIF; used to copy / save / upload the animation verbatim while the pin
    /// is unmodified (no annotations, zoom, rotation or flips).
    pub gif_source: Option<Vec<u8>>,
    /// Frames + per-frame delay (ms) for animated GIF pins; `frame` always
    /// holds the currently displayed frame, also when not animated.
    pub gif_frames: Vec<Frame>,
    pub gif_delays: Vec<u32>,
    pub gif_index: usize,
    pub gif_playing: bool,
    pub gif_accum_ms: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PinAction {
    Copy,
    SaveAs,
    QuickSave,
    Edit,
    Ocr,
    Upload,
    ZoomReset,
    ZoomIn,
    ZoomOut,
    Rotate,
    Flip,
    FlipV,
    ToggleBorder,
    ToggleShadow,
    TogglePassthrough,
    PrevFrame,
    NextFrame,
    TogglePlay,
    ToggleGroup,
    Close,
}

const MENU_ITEMS: [PinAction; 20] = [
    PinAction::Copy,
    PinAction::SaveAs,
    PinAction::QuickSave,
    PinAction::Edit,
    PinAction::Ocr,
    PinAction::Upload,
    PinAction::ZoomIn,
    PinAction::ZoomOut,
    PinAction::ZoomReset,
    PinAction::Rotate,
    PinAction::Flip,
    PinAction::FlipV,
    PinAction::ToggleBorder,
    PinAction::ToggleShadow,
    PinAction::TogglePassthrough,
    PinAction::PrevFrame,
    PinAction::NextFrame,
    PinAction::TogglePlay,
    PinAction::ToggleGroup,
    PinAction::Close,
];

/// Padding around the floating pin annotation toolbar: room for its shadow
/// (sides/bottom) and hover tooltips (top).
const PIN_TB_PAD_X: f64 = 12.0;
const PIN_TB_PAD_TOP: f64 = 30.0;
const PIN_TB_PAD_BOTTOM: f64 = 12.0;

/// Floating annotation toolbar shown while a pin is being patched.
pub struct PinToolbar {
    pub layer: LayerSurface,
    pub wl: wl_surface::WlSurface,
    pub pin_index: usize,
    pub ox: i32,
    pub oy: i32,
    pub ow: i32,
    pub oh: i32,
    /// Surface top-left in workspace coordinates.
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub configured: bool,
    pub dirty: bool,
    pub hover: Option<ui::Item>,
}

const MENU_W: f64 = 214.0;
const MENU_ITEM_H: f64 = 30.0;
const MENU_PAD: f64 = 6.0;

pub struct PinMenu {
    pub layer: LayerSurface,
    pub wl: wl_surface::WlSurface,
    pub pin_index: usize,
    pub ox: i32,
    pub oy: i32,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub configured: bool,
    pub dirty: bool,
    pub hover: Option<usize>,
}

impl Pin {
    /// After an unmap/remap cycle the compositor has discarded our buffers,
    /// so every canvas must be regenerated completely before it is shown.
    pub(crate) fn mark_buffers_stale(&mut self) {
        if self.out_w > 0 && self.out_h > 0 {
            for b in self.bufs.iter_mut() {
                b.stale.push((0, 0, self.out_w, self.out_h));
            }
        }
        for c in self.extra.iter_mut() {
            if c.out_w > 0 && c.out_h > 0 {
                for b in c.bufs.iter_mut() {
                    b.stale.push((0, 0, c.out_w, c.out_h));
                }
            }
        }
    }

    pub fn content_dims(&self) -> (i32, i32) {
        let rw = (self.frame.width as f64 * self.zoom).round().max(1.0) as i32;
        let rh = (self.frame.height as f64 * self.zoom).round().max(1.0) as i32;
        if self.rotation.rem_euclid(180) == 90 {
            (rh, rw)
        } else {
            (rw, rh)
        }
    }

    pub fn pad(&self) -> i32 {
        if self.shadow {
            PIN_SHADOW_PAD
        } else if self.border {
            1
        } else {
            0
        }
    }

    pub fn desired_size(&self) -> (i32, i32) {
        let (cw, ch) = self.content_dims();
        let p = self.pad();
        (cw + 2 * p, ch + 2 * p)
    }

    pub fn current_color(&self) -> annotate::Color {
        ui::slot_color(self.color_idx, self.temp_color)
    }

    pub fn text_font_size(&self) -> f64 {
        (16.0 + self.width * 2.0).clamp(16.0, 64.0)
    }

    /// Map a surface-local point to frame image coordinates (undoing zoom,
    /// rotation and flips applied when drawing the pin).
    pub fn local_to_frame(&self, lx: f64, ly: f64) -> (f64, f64) {
        let pad = self.pad() as f64;
        let (cw, ch) = self.content_dims();
        let cx = lx - pad - cw as f64 / 2.0;
        let cy = ly - pad - ch as f64 / 2.0;
        let (rx, ry) = if self.rotation != 0 {
            let a = -(self.rotation as f64) * std::f64::consts::PI / 180.0;
            (cx * a.cos() - cy * a.sin(), cx * a.sin() + cy * a.cos())
        } else {
            (cx, cy)
        };
        let fx = if self.flip_h { -rx } else { rx };
        let fy = if self.flip_v { -ry } else { ry };
        let base_w = self.frame.width as f64 * self.zoom;
        let base_h = self.frame.height as f64 * self.zoom;
        (
            fx / base_w * self.frame.width as f64 + self.frame.width as f64 / 2.0,
            fy / base_h * self.frame.height as f64 + self.frame.height as f64 / 2.0,
        )
    }

    /// Inverse of `local_to_frame`: frame image coordinates to surface-local.
    pub fn frame_to_local(&self, ix: f64, iy: f64) -> (f64, f64) {
        let pad = self.pad() as f64;
        let (cw, ch) = self.content_dims();
        let base_w = self.frame.width as f64 * self.zoom;
        let base_h = self.frame.height as f64 * self.zoom;
        let fx = (ix - self.frame.width as f64 / 2.0) / self.frame.width as f64 * base_w;
        let fy = (iy - self.frame.height as f64 / 2.0) / self.frame.height as f64 * base_h;
        let rx = if self.flip_h { -fx } else { fx };
        let ry = if self.flip_v { -fy } else { fy };
        let (cx, cy) = if self.rotation != 0 {
            let a = self.rotation as f64 * std::f64::consts::PI / 180.0;
            (rx * a.cos() - ry * a.sin(), rx * a.sin() + ry * a.cos())
        } else {
            (rx, ry)
        };
        (pad + cw as f64 / 2.0 + cx, pad + ch as f64 / 2.0 + cy)
    }
}

fn menu_action_label(a: PinAction) -> &'static str {
    match a {
        PinAction::Copy => "复制图片",
        PinAction::SaveAs => "保存到指定位置…",
        PinAction::QuickSave => "快捷保存",
        PinAction::Edit => "修补标注…",
        PinAction::Ocr => "识别文字 (OCR)",
        PinAction::Upload => "上传到图床 (PicGo)",
        PinAction::ZoomReset => "缩放 100%",
        PinAction::ZoomIn => "放大",
        PinAction::ZoomOut => "缩小",
        PinAction::Rotate => "顺时针旋转 90°",
        PinAction::Flip => "水平翻转",
        PinAction::FlipV => "垂直翻转",
        PinAction::ToggleBorder => "边框",
        PinAction::ToggleShadow => "阴影",
        PinAction::TogglePassthrough => "鼠标穿透",
        PinAction::PrevFrame => "上一帧",
        PinAction::NextFrame => "下一帧",
        PinAction::TogglePlay => "播放/暂停动画",
        PinAction::ToggleGroup => "贴图分组",
        PinAction::Close => "关闭",
    }
}

fn menu_action_hint(a: PinAction) -> &'static str {
    match a {
        PinAction::Copy => "Ctrl+C",
        PinAction::SaveAs => "Ctrl+S",
        PinAction::QuickSave => "Ctrl+Shift+S",
        PinAction::Edit => "空格",
        PinAction::Ocr => "Ctrl+O",
        PinAction::Upload => "Ctrl+U",
        PinAction::ZoomReset => "Ctrl+0",
        PinAction::ZoomIn => "Ctrl+=",
        PinAction::ZoomOut => "Ctrl+-",
        PinAction::Rotate => "1 / Ctrl+R",
        PinAction::Flip => "3 / F",
        PinAction::FlipV => "4",
        PinAction::ToggleBorder => "",
        PinAction::ToggleShadow => "",
        PinAction::TogglePassthrough => "Ctrl+T",
        PinAction::PrevFrame => ",",
        PinAction::NextFrame => ".",
        PinAction::TogglePlay => "Ctrl+Space",
        PinAction::ToggleGroup => "Ctrl+G",
        PinAction::Close => "Esc",
    }
}

/// Palette index matching the configured default annotation color.
fn config_color_idx(cfg: &crate::config::Config) -> usize {
    ui::color_index(&cfg.default_color).unwrap_or(0)
}

fn menu_action_toggle(pin: &Pin, a: PinAction) -> Option<bool> {
    match a {
        PinAction::ToggleBorder => Some(pin.border),
        PinAction::ToggleShadow => Some(pin.shadow),
        PinAction::TogglePassthrough => Some(pin.passthrough),
        PinAction::ToggleGroup => Some(pin.group.is_some()),
        PinAction::TogglePlay => {
            if pin.gif_frames.len() > 1 {
                Some(pin.gif_playing)
            } else {
                None
            }
        }
        _ => None,
    }
}

impl App {
    // -- creation ---------------------------------------------------------

    pub fn pin_from_clipboard(&mut self) {
        let types = clipboard::mime_types();
        let has_image = types.iter().any(|t| t.starts_with("image/"));
        if has_image {
            match clipboard::paste_image_raw() {
                Ok((bytes, mime)) => {
                    // Animated GIF pins keep every frame for playback/frame step.
                    if crate::frame::is_gif(&bytes) {
                        match Frame::gif_frames(&bytes) {
                            Ok(frames) if !frames.is_empty() => {
                                self.pin_gif(frames, Some(bytes), None);
                                return;
                            }
                            Ok(_) => {}
                            Err(e) => log::warn!("clipboard GIF decode failed ({mime}): {e:#}"),
                        }
                    }
                    match Frame::from_encoded(&bytes) {
                        Ok(frame) => {
                            self.pin_frame(frame, None);
                            return;
                        }
                        Err(e) => log::warn!("clipboard image decode failed ({mime}): {e:#}"),
                    }
                }
                Err(e) => log::warn!("clipboard image failed: {e:#}"),
            }
        }
        self.pin_content_from_clipboard(&types);
    }

    /// Clipboard fallback chain (Snipaste): color value → HTML rich text →
    /// plain text. Color cards show a swatch plus hex/CSS values, HTML pins
    /// keep basic formatting, plain text becomes a sticky-note card.
    fn pin_content_from_clipboard(&mut self, types: &[String]) {
        let text = clipboard::paste_text().ok();
        if let Some(t) = text.as_deref() {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                if let Some(color) = crate::text::parse_color_text(trimmed) {
                    let frame = crate::text::color_card(color, trimmed, true);
                    self.pin_frame(frame, None);
                    return;
                }
            }
        }
        let has_html = types.iter().any(|t| t == "text/html");
        if has_html {
            if let Ok(html) = clipboard::paste_html() {
                if !crate::text::html_to_text(&html).plain.trim().is_empty() {
                    let frame = crate::text::html_card(&html, 20.0, true);
                    self.pin_frame(frame, None);
                    return;
                }
            }
        }
        match text {
            Some(t) if !t.trim().is_empty() => {
                let frame = crate::text::text_card(&t, 20.0, true);
                self.pin_frame(frame, None);
            }
            _ => {
                notify::notify("WayPin", "剪贴板里没有图片或文字");
            }
        }
    }

    /// Pin an image file; GIFs keep every frame (animation) and the original
    /// encoded bytes for verbatim copy / save / upload.
    pub fn pin_from_file(&mut self, path: &std::path::Path, at: Option<(f64, f64)>) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("pin-file read failed ({}): {e:#}", path.display());
                return;
            }
        };
        if crate::frame::is_gif(&bytes) {
            match Frame::gif_frames(&bytes) {
                Ok(frames) if !frames.is_empty() => {
                    self.pin_gif(frames, Some(bytes), at);
                    return;
                }
                Ok(_) => {}
                Err(e) => log::warn!("GIF decode failed ({}): {e:#}", path.display()),
            }
        }
        match Frame::from_encoded(&bytes) {
            Ok(f) => self.pin_frame(f, at),
            Err(e) => log::warn!("pin-file decode failed ({}): {e:#}", path.display()),
        }
    }

    /// Pin an animated GIF: `frames` holds every `(frame, delay_ms)` pair.
    fn pin_gif(
        &mut self,
        frames: Vec<(Frame, u32)>,
        source: Option<Vec<u8>>,
        at: Option<(f64, f64)>,
    ) {
        let mut it = frames.into_iter();
        let Some((first, first_delay)) = it.next() else {
            return;
        };
        let all_frames: Vec<Frame> = std::iter::once(first.clone())
            .chain(it.clone().map(|(f, _)| f))
            .collect();
        let delays: Vec<u32> = std::iter::once(first_delay)
            .chain(it.map(|(_, d)| d))
            .collect();
        self.pin_frame_with(first, all_frames, delays, source, at);
    }

    /// Pin a rendered frame. `at` is the desired center in workspace logical
    /// coordinates; `None` places it near the pointer or at the output center.
    pub fn pin_frame(&mut self, frame: Frame, at: Option<(f64, f64)>) {
        let all = vec![frame.clone()];
        self.pin_frame_with(frame, all, vec![100], None, at);
    }

    fn pin_frame_with(
        &mut self,
        frame: Frame,
        gif_frames: Vec<Frame>,
        gif_delays: Vec<u32>,
        gif_source: Option<Vec<u8>>,
        at: Option<(f64, f64)>,
    ) {
        let surface = match frame.to_cairo() {
            Ok(s) => s,
            Err(e) => {
                log::error!("pin to_cairo failed: {e:#}");
                return;
            }
        };
        let outs = self.outputs();
        if outs.is_empty() {
            log::error!("no outputs available for pin");
            return;
        }
        let (cx, cy) = at.unwrap_or_else(|| {
            self.cursor_pos.unwrap_or_else(|| {
                let o = &outs[0];
                (o.1 as f64 + o.3 as f64 / 2.0, o.2 as f64 + o.4 as f64 / 2.0)
            })
        });
        // Cascade repeated pins at the same spot so they don't hide each other.
        let cascade = (self.pin_cascade % 8) * 26;
        self.pin_cascade = self.pin_cascade.wrapping_add(1);
        let cx = cx + cascade as f64;
        let cy = cy + cascade as f64;

        let target = outs
            .iter()
            .find(|o| {
                cx >= o.1 as f64
                    && cx < (o.1 + o.3) as f64
                    && cy >= o.2 as f64
                    && cy < (o.2 + o.4) as f64
            })
            .or_else(|| {
                // Fall back to the output containing the pointer, else the first.
                self.cursor_pos.and_then(|(px, py)| {
                    outs.iter().find(|o| {
                        px >= o.1 as f64
                            && px < (o.1 + o.3) as f64
                            && py >= o.2 as f64
                            && py < (o.2 + o.4) as f64
                    })
                })
            })
            .unwrap_or(&outs[0])
            .clone();
        let (out_wl, ox, oy, ow, oh, scale, _name) = target;

        let shadow = self.config.pin_shadow;
        let border = self.config.pin_border;
        let opacity = self.config.pin_opacity.clamp(0.1, 1.0);
        let color_idx = config_color_idx(&self.config);
        let default_width = self.config.default_width.clamp(1.0, 40.0);
        let pad = if shadow {
            PIN_SHADOW_PAD
        } else if border {
            1
        } else {
            0
        };
        let cw = frame.width as i32;
        let ch = frame.height as i32;
        let w = cw + 2 * pad;
        let h = ch + 2 * pad;
        let mut px = (cx - w as f64 / 2.0).round() as i32;
        let mut py = (cy - h as f64 / 2.0).round() as i32;
        // Clamp into the target output so the whole pin is visible.
        if w <= ow {
            px = px.clamp(ox, ox + ow - w);
        } else {
            px = ox;
        }
        if h <= oh {
            py = py.clamp(oy, oy + oh - h);
        } else {
            py = oy;
        }

        let wl = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            wl.clone(),
            Layer::Top,
            Some("waypin-pin"),
            Some(&out_wl),
        );
        // Stable full-output transparent canvas: pins move by redrawing inside
        // this buffer, never by changing layer-shell margins (KWin leaves
        // trails when the surface geometry moves).
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_size(ow.max(1) as u32, oh.max(1) as u32);
        layer.set_margin(0, 0, 0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        layer.commit();

        let pin = Pin {
            layer,
            wl,
            extra: Vec::new(),
            frame,
            surface,
            output: out_wl.clone(),
            ox,
            oy,
            out_w: ow,
            out_h: oh,
            x: px,
            y: py,
            w: w as u32,
            h: h as u32,
            zoom: 1.0,
            opacity,
            rotation: 0,
            flip_h: false,
            flip_v: false,
            border,
            shadow,
            passthrough: false,
            scale,
            configured: false,
            sync_fence: None,
            resized_configured: false,
            dirty: true,
            rect: None,
            bufs: Vec::new(),
            frame_token: None,
            drag: None,
            last_click: None,
            doc: Doc::default(),
            editing: false,
            tool: Tool::Rect,
            color_idx,
            temp_color: self.temp_color.unwrap_or(ui::TEMP_DEFAULT),
            picking: false,
            width: default_width,
            fill: false,
            drawing: None,
            erasing: false,
            text: None,
            group: None,
            gif_playing: gif_frames.len() > 1,
            gif_source,
            gif_frames,
            gif_delays,
            gif_index: 0,
            gif_accum_ms: 0,
        };

        self.pins.push(pin);
        log::info!(
            "pinned {}x{} at ({}, {}) on output {}x{} @ ({}, {})",
            w,
            h,
            px,
            py,
            ow,
            oh,
            ox,
            oy
        );
    }

    pub fn reindex_pins(&mut self) {
        // Used after a pin was removed at the end; kept for external callers.
    }

    pub(crate) fn pin_removed(&mut self, removed: usize) {
        let mut close_menu = false;
        if let Some(m) = self.pin_menu.as_mut() {
            if m.pin_index == removed {
                close_menu = true;
            } else if m.pin_index > removed {
                m.pin_index -= 1;
            }
        }
        if close_menu {
            self.pin_menu = None;
        }
        let mut close_toolbar = false;
        if let Some(tb) = self.pin_toolbar.as_mut() {
            if tb.pin_index == removed {
                close_toolbar = true;
            } else if tb.pin_index > removed {
                tb.pin_index -= 1;
            }
        }
        if close_toolbar {
            self.pin_toolbar = None;
        }
        self.focus = match self.focus {
            crate::app::Focus::Pin(k) if k == removed => crate::app::Focus::None,
            crate::app::Focus::Pin(k) if k > removed => crate::app::Focus::Pin(k - 1),
            f => f,
        };
    }

    pub fn pin_close(&mut self, i: usize) {
        if i >= self.pins.len() {
            return;
        }
        if self.pins[i].text.is_some() {
            self.finish_pin_text_edit(i, false);
        }
        if self.pins[i].editing {
            self.pin_exit_edit(i);
        }
        self.pins.remove(i);
        self.pin_removed(i);
    }

    pub fn pins_close_all(&mut self) {
        self.pin_menu = None;
        self.pin_toolbar = None;
        if self.pins.iter().any(|p| p.text.is_some()) {
            if let Some(ti) = self.text_input.as_ref() {
                ti.disable();
                ti.commit();
            }
        }
        self.pins.clear();
        if matches!(
            self.focus,
            crate::app::Focus::Pin(_) | crate::app::Focus::PinMenu
        ) {
            self.focus = crate::app::Focus::None;
        }
    }

    pub fn pins_unpass(&mut self) {
        for i in 0..self.pins.len() {
            if self.pins[i].passthrough {
                self.pins[i].passthrough = false;
                self.pin_apply_input_region(i);
                self.pins[i].dirty = true;
            }
        }
    }

    /// Recompute size and position for pin `i` after any geometry change.
    ///
    /// Canvas surfaces are full-output and never move; pin coordinates `x`/`y`
    /// are workspace logical coordinates and redraws just paint the pin at a
    /// new offset inside the stable canvas buffer. No layer-shell margin or
    /// size is changed while dragging (KWin leaves ghost trails otherwise).
    pub fn pin_apply_geometry(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let (nw, nh) = pin.desired_size();
        let (nw, nh) = (nw.max(1), nh.max(1));
        let (wx0, wy0, wsw, wsh) = self.workspace_bounds();
        let pin = &mut self.pins[i];
        pin.w = nw as u32;
        pin.h = nh as u32;
        if nw <= wsw {
            pin.x = pin.x.clamp(wx0, wx0 + wsw - nw);
        } else {
            pin.x = wx0;
        }
        if nh <= wsh {
            pin.y = pin.y.clamp(wy0, wy0 + wsh - nh);
        } else {
            pin.y = wy0;
        }
        pin.dirty = true;
        self.pin_ensure_canvases(i);
        if self.pins.get(i).map(|p| p.editing).unwrap_or(false) {
            self.pin_reposition_toolbar(i);
        }
    }

    fn pin_canvas_create(
        &mut self,
        out_wl: &wl_output::WlOutput,
        ox: i32,
        oy: i32,
        ow: i32,
        oh: i32,
        scale: i32,
    ) -> PinCanvas {
        let wl = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            wl.clone(),
            Layer::Top,
            Some("waypin-pin"),
            Some(out_wl),
        );
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_size(ow.max(1) as u32, oh.max(1) as u32);
        layer.set_margin(0, 0, 0, 0);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        layer.commit();
        PinCanvas {
            layer,
            wl,
            output: out_wl.clone(),
            ox,
            oy,
            out_w: ow,
            out_h: oh,
            scale,
            configured: false,
            rect: None,
            bufs: Vec::new(),
        }
    }

    /// Ensure every output overlapping pin `i` has a canvas (extra canvases
    /// are created lazily when a pin is dragged onto another monitor).
    fn pin_ensure_canvases(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let (px, py, pw, ph) = (pin.x, pin.y, pin.w as i32, pin.h as i32);
        let primary_id = pin.output.id();
        let mut known: Vec<_> = pin.extra.iter().map(|c| c.output.id()).collect();
        let outs = self.outputs();
        for (out_wl, ox, oy, ow, oh, scale, _name) in outs {
            let id = out_wl.id();
            if id == primary_id || known.contains(&id) {
                continue;
            }
            if px < ox + ow && px + pw > ox && py < oy + oh && py + ph > oy {
                let canvas = self.pin_canvas_create(&out_wl, ox, oy, ow, oh, scale);
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.extra.push(canvas);
                }
                known.push(id);
            }
        }
    }

    /// Move pin `i` (and every pin in the same group) by `(dx, dy)`.
    fn pin_move_group(&mut self, i: usize, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        let group = self.pins.get(i).and_then(|p| p.group);
        let members: Vec<usize> = match group {
            Some(g) => self
                .pins
                .iter()
                .enumerate()
                .filter(|(_, p)| p.group == Some(g))
                .map(|(k, _)| k)
                .collect(),
            None => vec![i],
        };
        for &k in &members {
            if let Some(p) = self.pins.get_mut(k) {
                p.x += dx;
                p.y += dy;
                p.dirty = true;
            }
        }
        for k in members {
            self.pin_apply_geometry(k);
        }
    }

    fn pin_toggle_group(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        if pin.group.is_some() {
            if let Some(pin) = self.pins.get_mut(i) {
                pin.group = None;
                pin.dirty = true;
            }
            return;
        }
        let r = (pin.x, pin.y, pin.w as i32, pin.h as i32);
        let join = self.pins.iter().enumerate().find_map(|(k, p)| {
            if k == i {
                return None;
            }
            let g = p.group?;
            let overlap_x = r.0 < p.x + p.w as i32 && p.x < r.0 + r.2;
            let overlap_y = r.1 < p.y + p.h as i32 && p.y < r.1 + r.3;
            if overlap_x && overlap_y {
                Some(g)
            } else {
                None
            }
        });
        let gid = match join {
            Some(g) => g,
            None => {
                self.pin_group_seq = self.pin_group_seq.wrapping_add(1);
                self.pin_group_seq
            }
        };
        if let Some(pin) = self.pins.get_mut(i) {
            pin.group = Some(gid);
            pin.dirty = true;
        }
    }

    /// Switch an animated pin to frame `idx` and redraw.
    fn pin_gif_set_frame(&mut self, i: usize, idx: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let n = pin.gif_frames.len();
        if n < 2 {
            return;
        }
        let idx = idx % n;
        let frame = pin.gif_frames[idx].clone();
        let Ok(surface) = frame.to_cairo() else {
            return;
        };
        if let Some(pin) = self.pins.get_mut(i) {
            pin.frame = frame;
            pin.surface = surface;
            pin.gif_index = idx;
            pin.dirty = true;
        }
        if self
            .pin_toolbar
            .as_ref()
            .map(|t| t.pin_index == i)
            .unwrap_or(false)
        {
            self.pin_toolbar_dirty();
        }
    }

    fn pin_gif_step(&mut self, i: usize, delta: i32) {
        let Some(pin) = self.pins.get(i) else { return };
        let n = pin.gif_frames.len();
        if n < 2 {
            return;
        }
        let idx = (pin.gif_index as i32 + delta).rem_euclid(n as i32) as usize;
        if let Some(pin) = self.pins.get_mut(i) {
            pin.gif_playing = false;
            pin.gif_accum_ms = 0;
        }
        self.pin_gif_set_frame(i, idx);
    }

    fn pin_gif_toggle(&mut self, i: usize) {
        let Some(pin) = self.pins.get_mut(i) else {
            return;
        };
        if pin.gif_frames.len() > 1 {
            pin.gif_playing = !pin.gif_playing;
            pin.gif_accum_ms = 0;
        }
    }

    /// Advance all playing GIF pins. Called from the daemon animation timer.
    pub fn gif_tick(&mut self, elapsed_ms: u32) -> bool {
        let mut any = false;
        for i in 0..self.pins.len() {
            let (playing, n) = {
                let p = &self.pins[i];
                (p.gif_playing, p.gif_frames.len())
            };
            if !playing || n < 2 {
                continue;
            }
            let (mut accum, idx, delay) = {
                let p = &self.pins[i];
                (
                    p.gif_accum_ms,
                    p.gif_index,
                    p.gif_delays
                        .get(p.gif_index)
                        .copied()
                        .unwrap_or(100)
                        .max(20),
                )
            };
            accum = accum.saturating_add(elapsed_ms);
            if accum >= delay {
                // Skip frames if the event loop stalled, keep sub-frame rem.
                let steps = (accum / delay) as usize;
                let next = (idx + steps) % n;
                let kept = accum % delay;
                if let Some(p) = self.pins.get_mut(i) {
                    p.gif_accum_ms = kept;
                }
                self.pin_gif_set_frame(i, next);
                any = true;
            } else if let Some(p) = self.pins.get_mut(i) {
                p.gif_accum_ms = accum;
            }
        }
        any
    }

    fn pin_apply_input_region(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let rect = (pin.x, pin.y, pin.w as i32, pin.h as i32);
        let pass = pin.passthrough;
        let mut canvases: Vec<(wl_surface::WlSurface, i32, i32, i32, i32)> =
            vec![(pin.wl.clone(), pin.ox, pin.oy, pin.out_w, pin.out_h)];
        for c in &pin.extra {
            canvases.push((c.wl.clone(), c.ox, c.oy, c.out_w, c.out_h));
        }
        let compositor = &self.compositor;
        for (wl, ox, oy, ow, oh) in canvases {
            set_canvas_input_region(compositor, &wl, ox, oy, ow, oh, rect, pass);
            wl.commit();
        }
    }

    // -- protocol callbacks -----------------------------------------------

    /// Layer-surface configure for a pin canvas (primary or extra output).
    /// Canvas geometry stays output-sized for ever; pin size changes never
    /// trigger a layer-shell resize/configure round-trip any more.
    pub fn pin_configure_canvas(&mut self, layer: &LayerSurface, w: u32, h: u32) -> bool {
        for i in 0..self.pins.len() {
            let (is_primary, extra_idx) = if &self.pins[i].layer == layer {
                (true, None)
            } else if let Some(k) = self.pins[i].extra.iter().position(|c| &c.layer == layer) {
                (false, Some(k))
            } else {
                continue;
            };
            let pin = &mut self.pins[i];
            if is_primary {
                let nw = if w > 0 { w as i32 } else { pin.out_w };
                let nh = if h > 0 { h as i32 } else { pin.out_h };
                if nw != pin.out_w || nh != pin.out_h {
                    pin.bufs.clear();
                    pin.rect = None;
                    pin.out_w = nw;
                    pin.out_h = nh;
                }
                pin.configured = true;
                log::debug!("pin {i} primary canvas configured {nw}x{nh}");
            } else if let Some(k) = extra_idx {
                let c = &mut pin.extra[k];
                let nw = if w > 0 { w as i32 } else { c.out_w };
                let nh = if h > 0 { h as i32 } else { c.out_h };
                if nw != c.out_w || nh != c.out_h {
                    c.bufs.clear();
                    c.rect = None;
                    c.out_w = nw;
                    c.out_h = nh;
                }
                c.configured = true;
                log::debug!("pin {i} extra canvas configured {nw}x{nh}");
            }
            pin.dirty = true;
            return true;
        }
        false
    }

    /// A `wl_display.sync` fence completed (kept for callbacks; pin resizing
    /// no longer uses layer-shell size changes).
    pub fn pin_sync_done(&mut self, token: u64) {
        log::debug!("pin sync fence {token} done (unused)");
    }

    /// A `wl_callback.done` arrived: route pin frame-callback tokens and
    /// legacy `wl_display.sync` tokens to their handlers.
    pub fn pin_callback_done(&mut self, token: u64) {
        if token & PIN_FRAME_FLAG != 0 {
            self.pin_frame_done(token);
        } else {
            self.pin_sync_done(token);
        }
    }

    fn pin_frame_done(&mut self, token: u64) {
        for i in 0..self.pins.len() {
            if self.pins[i].frame_token == Some(token) {
                self.pins[i].frame_token = None;
                self.pins[i].dirty = true;
                log::debug!("pin {i} frame callback {token:#x} done, retrying redraw");
                return;
            }
        }
    }

    pub fn pin_redraw(&mut self, i: usize) {
        if i >= self.pins.len() {
            return;
        }
        if self.pins[i].w == 0 || self.pins[i].h == 0 {
            return;
        }
        // Move the pin out temporarily so drawing can borrow `&pin` while the
        // SHM pool and compositor state are borrowed mutably from `self`.
        let mut pin = self.pins.remove(i);

        let (pin_x, pin_y, pin_w, pin_h) = (pin.x, pin.y, pin.w as i32, pin.h as i32);
        let canvas_rect = move |ox: i32, oy: i32, ow: i32, oh: i32| -> Option<(i32, i32, i32, i32)> {
            let x0 = (pin_x - ox).max(0);
            let y0 = (pin_y - oy).max(0);
            let x1 = (pin_x - ox + pin_w).min(ow);
            let y1 = (pin_y - oy + pin_h).min(oh);
            if x1 > x0 && y1 > y0 {
                Some((x0, y0, x1 - x0, y1 - y0))
            } else {
                None
            }
        };

        struct Target {
            extra: Option<usize>,
            wl: wl_surface::WlSurface,
            ox: i32,
            oy: i32,
            out_w: i32,
            out_h: i32,
            scale: i32,
            old_rect: Option<(i32, i32, i32, i32)>,
            new_rect: Option<(i32, i32, i32, i32)>,
            bufs: Vec<CanvasBuf>,
        }
        let mut targets: Vec<Target> = Vec::new();
        if pin.configured && pin.out_w > 0 && pin.out_h > 0 {
            let (ox, oy, ow, oh) = (pin.ox, pin.oy, pin.out_w, pin.out_h);
            targets.push(Target {
                extra: None,
                wl: pin.wl.clone(),
                ox,
                oy,
                out_w: ow,
                out_h: oh,
                scale: pin.scale,
                old_rect: pin.rect,
                new_rect: canvas_rect(ox, oy, ow, oh),
                bufs: std::mem::take(&mut pin.bufs),
            });
        }
        for (k, c) in pin.extra.iter_mut().enumerate() {
            if c.configured && c.out_w > 0 && c.out_h > 0 {
                targets.push(Target {
                    extra: Some(k),
                    wl: c.wl.clone(),
                    ox: c.ox,
                    oy: c.oy,
                    out_w: c.out_w,
                    out_h: c.out_h,
                    scale: c.scale,
                    old_rect: c.rect,
                    new_rect: canvas_rect(c.ox, c.oy, c.out_w, c.out_h),
                    bufs: std::mem::take(&mut c.bufs),
                });
            }
        }
        if targets.is_empty() {
            self.pins.insert(i, pin);
            return;
        }

        let compositor = &self.compositor;
        let pool = &mut self.pool;
        let mut all_done = true;

        for t in &mut targets {
            let (cw, ch) = (t.out_w, t.out_h);
            let scale = t.scale.max(1) as u32;
            let bw = cw as u32 * scale;
            let bh = ch as u32 * scale;

            // Changed regions: clear the old pin spot when it moved, and
            // redraw the current pin rect (also covers in-place content
            // changes such as zoom, rotation, GIF frames and annotations).
            let mut delta: Vec<(i32, i32, i32, i32)> = Vec::new();
            if let Some(r) = t.old_rect {
                if Some(r) != t.new_rect {
                    delta.push(r);
                }
            }
            if let Some(r) = t.new_rect {
                rect_add(&mut delta, r);
            }

            // Allocate the two persistent buffers lazily on first draw.
            if t.bufs.is_empty() {
                let len = bw as usize * bh as usize * 4;
                let stride = (bw * 4) as i32;
                for _ in 0..2 {
                    let Ok(slot) = pool.new_slot(len) else { break };
                    let Ok(buffer) = pool.create_buffer_in(
                        &slot,
                        bw as i32,
                        bh as i32,
                        stride,
                        wl_shm::Format::Argb8888,
                    ) else {
                        break;
                    };
                    t.bufs.push(CanvasBuf {
                        slot,
                        buffer,
                        stale: vec![(0, 0, cw, ch)],
                    });
                }
            }
            if t.bufs.is_empty() {
                all_done = false;
                continue;
            }
            for b in t.bufs.iter_mut() {
                for r in &delta {
                    rect_add(&mut b.stale, *r);
                }
            }
            // Only draw into a buffer the compositor has already released.
            let Some(idx) = t.bufs.iter().position(|b| !b.slot.has_active_buffers()) else {
                all_done = false;
                continue;
            };
            let buf = &mut t.bufs[idx];
            buf.stale = merge_rects(std::mem::take(&mut buf.stale));
            if buf.stale.is_empty() {
                continue;
            }
            if !sync_canvas_buf(
                buf,
                pool,
                compositor,
                &pin,
                &t.wl,
                t.ox,
                t.oy,
                cw,
                ch,
                scale,
                t.new_rect,
            ) {
                all_done = false;
            }
        }

        // Restore per-canvas buffer sets and desired rects.
        for t in &mut targets {
            match t.extra {
                None => {
                    pin.bufs = std::mem::take(&mut t.bufs);
                    pin.rect = t.new_rect;
                }
                Some(k) => {
                    if let Some(c) = pin.extra.get_mut(k) {
                        c.bufs = std::mem::take(&mut t.bufs);
                        c.rect = t.new_rect;
                    }
                }
            }
        }

        let primary_wl = pin.wl.clone();
        if all_done {
            pin.dirty = false;
            pin.frame_token = None;
        } else {
            pin.dirty = true;
            if pin.frame_token.is_none() && pin.configured && !self.own_hidden {
                self.pin_sync_seq = self.pin_sync_seq.wrapping_add(1) & !PIN_FRAME_FLAG;
                let token = PIN_FRAME_FLAG | self.pin_sync_seq;
                pin.frame_token = Some(token);
                primary_wl.frame(&self.qh, token);
            }
        }
        self.pins.insert(i, pin);
        let _ = self.conn.flush();
    }

    pub fn pin_pointer(&mut self, i: usize, event: &PointerEvent) {
        let Some(pin) = self.pins.get(i) else { return };
        let editing = pin.editing;
        let drag = pin.drag;
        let (px, py) = (pin.x as f64, pin.y as f64);
        // Pointer coordinates are relative to the full-output canvas surface,
        // i.e. relative to this output's origin, and never shift while a pin
        // moves (the surface itself is stationary).
        let (ox, oy) = pin_canvas_origin(pin, &event.surface).unwrap_or((pin.ox, pin.oy));
        let (lx, ly) = (event.position.0, event.position.1);
        let wx = ox as f64 + lx;
        let wy = oy as f64 + ly;
        let (fx, fy) = if editing {
            pin.local_to_frame(wx - px, wy - py)
        } else {
            (0.0, 0.0)
        };

        match event.kind {
            PointerEventKind::Enter { .. } => {
                if let Some(p) = self.themed_pointer.as_ref() {
                    let icon = if editing {
                        CursorIcon::Crosshair
                    } else if drag.is_some() {
                        CursorIcon::Grabbing
                    } else {
                        CursorIcon::Default
                    };
                    let _ = p.set_cursor(&self.conn, icon);
                }
            }
            PointerEventKind::Leave { .. } => {}
            PointerEventKind::Motion { .. } => {
                if editing {
                    self.pin_edit_motion(i, fx, fy);
                } else if let Some((dx, dy)) = drag {
                    let nx = (wx - dx).round() as i32;
                    let ny = (wy - dy).round() as i32;
                    let ddx = nx - pin.x;
                    let ddy = ny - pin.y;
                    if ddx != 0 || ddy != 0 {
                        self.pin_move_group(i, ddx, ddy);
                    }
                }
            }
            PointerEventKind::Press { button, .. } => {
                if self.pin_menu.is_some() {
                    self.pin_menu = None;
                    return;
                }
                if editing {
                    if button == BTN_LEFT {
                        self.pin_edit_press(i, fx, fy);
                    } else if button == BTN_RIGHT {
                        self.pin_edit_right(i, fx, fy);
                    }
                    return;
                }
                if button == BTN_LEFT {
                    let now = std::time::Instant::now();
                    let dbl =
                        self.pins
                            .get(i)
                            .and_then(|p| p.last_click)
                            .map_or(false, |(t, cx, cy)| {
                                now.duration_since(t).as_millis() < 380
                                    && (cx - wx).abs() < 6.0
                                    && (cy - wy).abs() < 6.0
                            });
                    if dbl {
                        self.pin_close(i);
                        return;
                    }
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.drag = Some((wx - px, wy - py));
                        pin.last_click = Some((now, wx, wy));
                    }
                    if let Some(p) = self.themed_pointer.as_ref() {
                        let _ = p.set_cursor(&self.conn, CursorIcon::Grabbing);
                    }
                } else if button == BTN_RIGHT {
                    self.open_pin_menu(i, wx, wy);
                } else if button == BTN_MIDDLE {
                    // Snipaste: middle click resets zoom to 100% and opacity to 100%.
                    self.pin_reset(i);
                }
            }
            PointerEventKind::Release { button, .. } => {
                if button == BTN_LEFT {
                    if editing {
                        self.pin_edit_release(i);
                    } else {
                        if let Some(pin) = self.pins.get_mut(i) {
                            pin.drag = None;
                        }
                        if let Some(p) = self.themed_pointer.as_ref() {
                            let _ = p.set_cursor(&self.conn, CursorIcon::Default);
                        }
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                let delta = crate::app::axis_steps(&vertical);
                if delta.abs() < 0.01 {
                    return;
                }
                if editing {
                    // Editing mode: wheel adjusts brush width.
                    let step = if delta > 0.0 { 1.0 } else { -1.0 };
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.width = (pin.width - step).clamp(1.0, 40.0);
                        pin.dirty = true;
                    }
                    self.pin_toolbar_dirty();
                } else if self.modifiers.ctrl {
                    // Ctrl + wheel adjusts opacity.
                    let step = if delta > 0.0 { -0.05 } else { 0.05 };
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.opacity = (pin.opacity + step).clamp(0.1, 1.0);
                        pin.dirty = true;
                    }
                } else {
                    let step = if delta > 0.0 { 1.1 } else { 1.0 / 1.1 };
                    self.pin_zoom_at(i, wx, wy, step);
                }
            }
        }
    }

    pub fn pin_zoom_at(&mut self, i: usize, wx: f64, wy: f64, factor: f64) {
        let Some(pin) = self.pins.get(i) else { return };
        let old_zoom = pin.zoom;
        let new_zoom = (old_zoom * factor).clamp(0.1, 8.0);
        if (new_zoom - old_zoom).abs() < 1e-4 {
            return;
        }
        let pad = pin.pad() as f64;
        let (cw, ch) = pin.content_dims();
        let fx = (wx - (pin.x as f64 + pad)) / cw.max(1) as f64;
        let fy = (wy - (pin.y as f64 + pad)) / ch.max(1) as f64;
        let rot = pin.rotation.rem_euclid(180) == 90;
        let base_w = pin.frame.width as f64;
        let base_h = pin.frame.height as f64;
        let nw = if rot { base_h } else { base_w } * new_zoom;
        let nh = if rot { base_w } else { base_h } * new_zoom;
        let new_pad = pin.pad() as f64;
        let nx = wx - fx * nw - new_pad;
        let ny = wy - fy * nh - new_pad;
        if let Some(pin) = self.pins.get_mut(i) {
            pin.zoom = new_zoom;
            pin.x = nx.round() as i32;
            pin.y = ny.round() as i32;
        }
        self.pin_apply_geometry(i);
    }

    /// Reset zoom and opacity to 100% keeping the pin centered (middle click).
    fn pin_reset(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let (cw, ch) = pin.content_dims();
        let rot = pin.rotation.rem_euclid(180) == 90;
        let base_w = pin.frame.width as f64;
        let base_h = pin.frame.height as f64;
        let ncw = (if rot { base_h } else { base_w }).round() as i32;
        let nch = (if rot { base_w } else { base_h }).round() as i32;
        if let Some(pin) = self.pins.get_mut(i) {
            pin.zoom = 1.0;
            pin.opacity = 1.0;
            pin.x += (cw - ncw) / 2;
            pin.y += (ch - nch) / 2;
            pin.dirty = true;
        }
        self.pin_apply_geometry(i);
    }

    fn pin_rotate(&mut self, i: usize, delta: i32) {
        if let Some(pin) = self.pins.get_mut(i) {
            pin.rotation = (pin.rotation + delta).rem_euclid(360);
        }
        self.pin_apply_geometry(i);
    }

    // -- post-pin annotation ("贴后小补") -----------------------------------

    fn pin_edit_motion(&mut self, i: usize, fx: f64, fy: f64) {
        let shift = self.modifiers.shift;
        let pressure = self.input_pressure.clamp(0.05, 1.0);
        let Some(pin) = self.pins.get_mut(i) else {
            return;
        };
        if pin.picking {
            return;
        }
        let (fw, fh) = (pin.frame.width as f64, pin.frame.height as f64);
        let fx = fx.clamp(0.0, fw);
        let fy = fy.clamp(0.0, fh);
        let mut changed = false;
        if let Some(shape) = pin.drawing.as_mut() {
            if shape.is_brush() {
                let append = match shape.points.last() {
                    Some(&(lx, ly)) => (lx - fx).hypot(ly - fy) >= 1.0,
                    None => true,
                };
                if append {
                    shape.points.push((fx, fy));
                    shape.pressures.push(pressure);
                    changed = true;
                }
            } else {
                shape.x1 = fx;
                shape.y1 = fy;
                shape.pressure = shape.pressure.max(pressure);
                annotate::constrain_drag(shape, shift);
                changed = true;
            }
        } else if pin.erasing {
            let rad = 4.0 * annotate::pressure_factor(pressure).max(0.35);
            if pin.doc.erase_at(fx, fy, rad) {
                changed = true;
            }
        }
        if changed {
            pin.dirty = true;
        }
    }

    fn pin_pick_color_at(&self, i: usize, fx: f64, fy: f64) -> Option<annotate::Color> {
        let pin = self.pins.get(i)?;
        let fw = (pin.frame.width as f64 - 1.0).max(0.0);
        let fh = (pin.frame.height as f64 - 1.0).max(0.0);
        let p = pin.frame.pixel(
            fx.clamp(0.0, fw).floor() as i64,
            fy.clamp(0.0, fh).floor() as i64,
        );
        Some(ui::color_from_rgba8(p))
    }

    fn pin_apply_picked_color(&mut self, i: usize, color: annotate::Color) {
        if let Some(pin) = self.pins.get_mut(i) {
            pin.picking = false;
            pin.color_idx = ui::TEMP_SLOT;
            pin.temp_color = color;
            pin.dirty = true;
        }
        self.set_temp_color(color);
        self.pin_toolbar_dirty();
    }

    fn pin_edit_press(&mut self, i: usize, fx: f64, fy: f64) {
        let pressure = self.input_pressure.clamp(0.05, 1.0);
        let eraser_input = self.input_eraser;
        if self.pins.get(i).map(|p| p.picking).unwrap_or(false) {
            let Some(color) = self.pin_pick_color_at(i, fx, fy) else {
                return;
            };
            let shift = self.modifiers.shift;
            let notifications = self.config.notifications;
            self.pin_apply_picked_color(i, color);
            log::info!("picked temporary color {}", ui::color_to_hex(color));
            if shift {
                self.copy_color_hex_only(color, notifications);
            }
            return;
        }
        if self.pins.get(i).map(|p| p.text.is_some()).unwrap_or(false) {
            self.finish_pin_text_edit(i, true);
        }
        let Some(pin) = self.pins.get(i) else { return };
        let tool = if eraser_input { Tool::Eraser } else { pin.tool };
        let color = pin.current_color();
        let width = pin.width;
        // Brush size / font size are UI (screen) pixels. Annotations live in
        // frame pixels and are drawn scaled by `zoom`, so convert them to the
        // frame coordinate system; otherwise a zoomed-in small pin gets very
        // thick strokes.
        let inv_zoom = 1.0 / pin.zoom.max(0.01);
        let stroke = width * inv_zoom;
        let block = self.config.mosaic_block.max(2);
        let font_size = pin.text_font_size() * inv_zoom;
        match tool {
            Tool::Text => {
                let Some(pin) = self.pins.get_mut(i) else {
                    return;
                };
                pin.text = Some(TextSession {
                    x: fx,
                    y: fy,
                    text: String::new(),
                    preedit: String::new(),
                });
                pin.dirty = true;
                self.enable_pin_text_input(i, fx, fy);
            }
            Tool::Step => {
                let Some(pin) = self.pins.get_mut(i) else {
                    return;
                };
                let id = pin.doc.new_id();
                let num = pin.doc.next_step + 1;
                let mut shape = Shape::new(id, Tool::Step, color, stroke, false, fx, fy);
                shape.font_size = (18.0 + width * 1.2).clamp(18.0, 48.0) * inv_zoom;
                shape.number = num;
                pin.doc.next_step = num;
                pin.doc.push(shape);
                pin.dirty = true;
            }
            Tool::Eraser => {
                let Some(pin) = self.pins.get_mut(i) else {
                    return;
                };
                if pin.fill {
                    let id = pin.doc.new_id();
                    let shape = Shape::new(id, Tool::Eraser, color, stroke, true, fx, fy);
                    pin.drawing = Some(shape);
                    pin.dirty = true;
                } else {
                    pin.erasing = true;
                    let rad = 4.0 * annotate::pressure_factor(pressure).max(0.35);
                    if pin.doc.erase_at(fx, fy, rad) {
                        pin.dirty = true;
                    }
                }
            }
            t => {
                let Some(pin) = self.pins.get_mut(i) else {
                    return;
                };
                let id = pin.doc.new_id();
                let fill = pin.fill && t.supports_fill();
                let mut shape = Shape::new(id, t, color, stroke, fill, fx, fy);
                shape.pressure = pressure;
                shape.block = block;
                shape.font_size = font_size;
                if shape.is_brush() {
                    shape.points.push((fx, fy));
                    shape.pressures.push(pressure);
                }
                pin.drawing = Some(shape);
                pin.dirty = true;
            }
        }
    }

    fn pin_edit_release(&mut self, i: usize) {
        let Some(pin) = self.pins.get_mut(i) else {
            return;
        };
        if let Some(mut shape) = pin.drawing.take() {
            if shape.tool == Tool::Eraser && shape.fill {
                let (x0, y0, x1, y1) = shape.bbox();
                pin.doc.erase_in_rect((x0, y0, x1 - x0, y1 - y0));
            } else if !shape.is_empty() {
                if shape.is_rect_drag() {
                    shape.normalize();
                }
                pin.doc.push(shape);
            }
            pin.dirty = true;
        }
        if pin.erasing {
            pin.erasing = false;
            pin.dirty = true;
        }
        self.pin_toolbar_dirty();
    }

    fn pin_edit_right(&mut self, i: usize, fx: f64, fy: f64) {
        let Some(pin) = self.pins.get(i) else { return };
        if pin.picking {
            if self.modifiers.shift {
                let Some(color) = self.pin_pick_color_at(i, fx, fy) else {
                    return;
                };
                let notifications = self.config.notifications;
                self.pin_apply_picked_color(i, color);
                log::info!("picked temporary color {}", ui::color_to_hex(color));
                self.copy_color_rgb_only(color, notifications);
            } else if let Some(pin) = self.pins.get_mut(i) {
                pin.picking = false;
                pin.dirty = true;
            }
            return;
        }
        if pin.text.is_some() {
            self.finish_pin_text_edit(i, true);
            return;
        }
        if pin.drawing.is_some() || pin.erasing {
            if let Some(pin) = self.pins.get_mut(i) {
                pin.drawing = None;
                pin.erasing = false;
                pin.dirty = true;
            }
            return;
        }
        self.pin_exit_edit(i);
    }

    pub fn pin_enter_edit(&mut self, i: usize) {
        if i >= self.pins.len() {
            return;
        }
        let others: Vec<usize> = self
            .pins
            .iter()
            .enumerate()
            .filter(|(k, p)| *k != i && p.editing)
            .map(|(k, _)| k)
            .collect();
        for k in others {
            self.pin_exit_edit(k);
        }
        self.pin_menu = None;
        self.pin_toolbar = None;
        let color_idx = config_color_idx(&self.config);
        let default_width = self.config.default_width.clamp(1.0, 40.0);
        let was_passthrough = self.pins[i].passthrough;
        {
            let pin = &mut self.pins[i];
            pin.editing = true;
            pin.tool = Tool::Rect;
            pin.color_idx = color_idx;
            pin.temp_color = self.temp_color.unwrap_or(ui::TEMP_DEFAULT);
            pin.picking = false;
            pin.width = default_width;
            pin.fill = false;
            pin.drawing = None;
            pin.erasing = false;
            pin.drag = None;
            pin.dirty = true;
        }
        if was_passthrough {
            if let Some(pin) = self.pins.get_mut(i) {
                pin.passthrough = false;
            }
            self.pin_apply_input_region(i);
        }
        self.pin_open_toolbar(i);
        if let Some(p) = self.themed_pointer.as_ref() {
            let _ = p.set_cursor(&self.conn, CursorIcon::Crosshair);
        }
        log::info!("pin {i} edit mode on");
    }

    pub fn pin_exit_edit(&mut self, i: usize) {
        if self.pins.get(i).map(|p| p.text.is_some()).unwrap_or(false) {
            self.finish_pin_text_edit(i, true);
        }
        let Some(pin) = self.pins.get_mut(i) else {
            return;
        };
        if !pin.editing {
            return;
        }
        pin.editing = false;
        pin.picking = false;
        pin.drawing = None;
        pin.erasing = false;
        pin.dirty = true;
        if self
            .pin_toolbar
            .as_ref()
            .map(|t| t.pin_index == i)
            .unwrap_or(false)
        {
            self.pin_toolbar = None;
        }
        if let Some(p) = self.themed_pointer.as_ref() {
            let _ = p.set_cursor(&self.conn, CursorIcon::Default);
        }
        log::info!("pin {i} edit mode off");
    }

    fn pin_undo(&mut self, i: usize) {
        if let Some(pin) = self.pins.get_mut(i) {
            if pin.doc.undo() {
                pin.dirty = true;
            }
        }
        self.pin_toolbar_dirty();
    }

    fn pin_redo(&mut self, i: usize) {
        if let Some(pin) = self.pins.get_mut(i) {
            if pin.doc.redo() {
                pin.dirty = true;
            }
        }
        self.pin_toolbar_dirty();
    }

    fn pin_toolbar_dirty(&mut self) {
        if let Some(tb) = self.pin_toolbar.as_mut() {
            tb.dirty = true;
        }
    }

    /// Floating toolbar geometry for pin `i`: returns (vx, vy, tb_w, tb_h).
    fn pin_toolbar_visual(
        &self,
        i: usize,
        ox: i32,
        oy: i32,
        ow: i32,
        oh: i32,
    ) -> Option<(i32, i32, i32, i32)> {
        let pin = self.pins.get(i)?;
        let tb_w = ui::toolbar_width(false).ceil() as i32;
        let tb_h = ui::TOOLBAR_H.ceil() as i32;
        let pad_x = PIN_TB_PAD_X as i32;
        let pad_top = PIN_TB_PAD_TOP as i32;
        let pad_bottom = PIN_TB_PAD_BOTTOM as i32;
        let min_vx = ox + pad_x;
        let max_vx = (ox + ow - tb_w - pad_x).max(min_vx);
        let vx = (pin.x + (pin.w as i32 - tb_w) / 2).clamp(min_vx, max_vx);
        let min_vy = oy + pad_top;
        let max_vy = (oy + oh - tb_h - pad_bottom).max(min_vy);
        let mut vy = pin.y - tb_h - 10;
        if vy < min_vy {
            vy = pin.y + pin.h as i32 + 10;
        }
        let vy = vy.clamp(min_vy, max_vy);
        Some((vx, vy, tb_w, tb_h))
    }

    fn pin_open_toolbar(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let cx = pin.x as f64 + pin.w as f64 / 2.0;
        let cy = pin.y as f64 + pin.h as f64 / 2.0;
        let outs = self.outputs();
        let target = outs
            .iter()
            .find(|o| {
                cx >= o.1 as f64
                    && cx < (o.1 + o.3) as f64
                    && cy >= o.2 as f64
                    && cy < (o.2 + o.4) as f64
            })
            .or_else(|| outs.iter().find(|o| o.0 == pin.output))
            .or_else(|| outs.first())
            .cloned();
        let Some((out_wl, ox, oy, ow, oh, _scale, _)) = target else {
            return;
        };
        let Some((vx, vy, tb_w, tb_h)) = self.pin_toolbar_visual(i, ox, oy, ow, oh) else {
            return;
        };
        let sw = tb_w + 2 * PIN_TB_PAD_X as i32;
        let sh = tb_h + PIN_TB_PAD_TOP as i32 + PIN_TB_PAD_BOTTOM as i32;
        let sx = vx - PIN_TB_PAD_X as i32;
        let sy = vy - PIN_TB_PAD_TOP as i32;
        let wl = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            wl.clone(),
            Layer::Top,
            Some("waypin-pin-toolbar"),
            Some(&out_wl),
        );
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_size(sw as u32, sh as u32);
        layer.set_margin(sy - oy, 0, 0, sx - ox);
        layer.set_exclusive_zone(-1);
        // Never steal keyboard focus from the pin surface.
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        self.pin_toolbar = Some(PinToolbar {
            layer,
            wl,
            pin_index: i,
            ox,
            oy,
            ow,
            oh,
            x: sx,
            y: sy,
            w: sw as u32,
            h: sh as u32,
            configured: false,
            dirty: true,
            hover: None,
        });
    }

    fn pin_reposition_toolbar(&mut self, i: usize) {
        let Some(tb) = self.pin_toolbar.as_ref() else {
            return;
        };
        if tb.pin_index != i {
            return;
        }
        let (ox, oy, ow, oh) = (tb.ox, tb.oy, tb.ow, tb.oh);
        let Some((vx, vy, _tb_w, _tb_h)) = self.pin_toolbar_visual(i, ox, oy, ow, oh) else {
            return;
        };
        let sx = vx - PIN_TB_PAD_X as i32;
        let sy = vy - PIN_TB_PAD_TOP as i32;
        if let Some(tb) = self.pin_toolbar.as_mut() {
            if tb.x == sx && tb.y == sy {
                return;
            }
            tb.x = sx;
            tb.y = sy;
            tb.layer.set_margin(sy - oy, 0, 0, sx - ox);
            tb.dirty = true;
        }
    }

    pub fn pin_toolbar_configure(&mut self, w: u32, h: u32) {
        let Some(tb) = self.pin_toolbar.as_mut() else {
            return;
        };
        if w > 0 {
            tb.w = w;
        }
        if h > 0 {
            tb.h = h;
        }
        tb.configured = true;
        tb.dirty = true;
    }

    pub fn pin_toolbar_redraw(&mut self) {
        let Some(tb) = self.pin_toolbar.as_mut() else {
            return;
        };
        if !tb.configured || tb.w == 0 || tb.h == 0 {
            return;
        }
        tb.dirty = false;
        let tb = self.pin_toolbar.as_ref().unwrap();
        let pin = self.pins.get(tb.pin_index);
        let wl = tb.wl.clone();
        paint_buffer(&mut self.pool, &wl, tb.w, tb.h, |ctx| {
            draw_pin_toolbar(ctx, tb, pin);
        });
        wl.commit();
    }

    fn pin_toolbar_item_at(&self, lx: f64, ly: f64) -> Option<ui::Item> {
        let tb = self.pin_toolbar.as_ref()?;
        let tw = tb.w as f64 - 2.0 * PIN_TB_PAD_X;
        let hits = ui::toolbar_hits(tw, false);
        ui::toolbar_hit_at(&hits, lx - PIN_TB_PAD_X, ly - PIN_TB_PAD_TOP).map(|h| h.item)
    }

    pub fn pin_toolbar_pointer(&mut self, event: &PointerEvent) {
        match event.kind {
            PointerEventKind::Motion { .. } => {
                let item = self.pin_toolbar_item_at(event.position.0, event.position.1);
                if let Some(tb) = self.pin_toolbar.as_mut() {
                    if tb.hover != item {
                        tb.hover = item;
                        tb.dirty = true;
                    }
                }
            }
            PointerEventKind::Leave { .. } => {
                if let Some(tb) = self.pin_toolbar.as_mut() {
                    if tb.hover.is_some() {
                        tb.hover = None;
                        tb.dirty = true;
                    }
                }
            }
            PointerEventKind::Press { button, .. } => {
                if button != BTN_LEFT {
                    return;
                }
                let Some(item) = self.pin_toolbar_item_at(event.position.0, event.position.1)
                else {
                    return;
                };
                let Some(i) = self.pin_toolbar.as_ref().map(|tb| tb.pin_index) else {
                    return;
                };
                self.pin_toolbar_action(i, item);
            }
            _ => {}
        }
    }

    fn pin_toolbar_action(&mut self, i: usize, item: ui::Item) {
        if i >= self.pins.len() {
            return;
        }
        match item {
            ui::Item::Pointer => {}
            ui::Item::Ocr => self.pin_ocr(i),
            ui::Item::Tool(t) => {
                if self.pins[i].text.is_some() {
                    self.finish_pin_text_edit(i, true);
                }
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.tool = t;
                    pin.drawing = None;
                    pin.erasing = false;
                    pin.picking = false;
                    pin.dirty = true;
                }
                if let Some(tb) = self.pin_toolbar.as_mut() {
                    tb.hover = Some(item);
                    tb.dirty = true;
                }
            }
            ui::Item::Undo => self.pin_undo(i),
            ui::Item::Redo => self.pin_redo(i),
            ui::Item::Color(c) => {
                if let Some(pin) = self.pins.get_mut(i) {
                    if c == ui::WHEEL_SLOT {
                        pin.picking = true;
                    } else {
                        pin.picking = false;
                        pin.color_idx = c;
                    }
                    pin.dirty = true;
                }
                self.pin_toolbar_dirty();
            }
            ui::Item::WidthMinus => {
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.width = (pin.width - 1.0).clamp(1.0, 40.0);
                    pin.dirty = true;
                }
                self.pin_toolbar_dirty();
            }
            ui::Item::WidthPlus => {
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.width = (pin.width + 1.0).clamp(1.0, 40.0);
                    pin.dirty = true;
                }
                self.pin_toolbar_dirty();
            }
            ui::Item::Fill => {
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.fill = !pin.fill;
                    pin.dirty = true;
                }
                if let Some(tb) = self.pin_toolbar.as_mut() {
                    tb.hover = Some(item);
                    tb.dirty = true;
                }
            }
            ui::Item::Copy => {
                self.pin_copy(i);
                self.pin_exit_edit(i);
            }
            ui::Item::Upload => {
                self.pin_exit_edit(i);
                self.pin_upload(i);
            }
            ui::Item::Redact => {
                // Pin toolbar has no selection rect; auto-redact applies to
                // screenshot overlays only.
                notify::notify("WayPin 自动打码", "请先框选截图区域再使用自动打码");
            }
            ui::Item::Save => {
                if self.modifiers.shift {
                    self.pin_quick_save(i);
                } else {
                    self.pin_save_as(i);
                }
                self.pin_exit_edit(i);
            }
            ui::Item::Pin => self.pin_duplicate(i),
            ui::Item::RecordGif => {}
            ui::Item::Cancel => self.pin_exit_edit(i),
        }
    }

    /// OCR the pin's current frame and copy the recognized text.
    fn pin_ocr(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let frame = pin.frame.clone();
        self.start_ocr_frame(frame, "贴图");
    }

    /// Decode QR codes in the pin's current frame and copy the payload(s).
    fn pin_qr(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let frame = pin.frame.clone();
        self.qr_frame(frame, "贴图");
    }

    fn pin_duplicate(&mut self, i: usize) {
        let Some(pin) = self.pins.get(i) else { return };
        let center = (
            pin.x as f64 + pin.w as f64 / 2.0,
            pin.y as f64 + pin.h as f64 / 2.0,
        );
        if pin.text.is_some() {
            self.finish_pin_text_edit(i, true);
        }
        let copy = self.pins.get(i).map(|p| {
            (
                render_pin_frame(p),
                p.gif_frames.clone(),
                p.gif_delays.clone(),
                p.gif_source.clone(),
            )
        });
        self.pin_exit_edit(i);
        if let Some((frame, frames, delays, source)) = copy {
            self.pin_frame_with(frame, frames, delays, source, Some(center));
        }
    }

    fn enable_pin_text_input(&mut self, i: usize, ix: f64, iy: f64) {
        self.ensure_text_input();
        let Some(pin) = self.pins.get(i) else { return };
        let (lx, ly) = pin.frame_to_local(ix, iy);
        // IME cursor_rectangle is relative to the keyboard-focused surface,
        // which is now the full-output canvas rather than the old pin-sized
        // surface. Pick the canvas containing the text cursor.
        let (ox, oy) = pin_canvas_at(pin, pin.x as f64 + lx, pin.y as f64 + ly);
        let cx = lx + (pin.x - ox) as f64;
        let cy = ly + (pin.y - oy) as f64;
        let fs = pin.text_font_size();
        if let Some(ti) = self.text_input.as_ref() {
            use smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
                ContentHint, ContentPurpose,
            };
            ti.enable();
            ti.set_cursor_rectangle(
                cx.round() as i32,
                cy.round() as i32,
                (fs * 0.6).max(2.0) as i32,
                fs.ceil() as i32,
            );
            ti.set_content_type(ContentHint::None, ContentPurpose::Normal);
            ti.commit();
        }
    }

    pub fn finish_pin_text_edit(&mut self, i: usize, commit: bool) {
        let Some(t) = self.pins.get_mut(i).and_then(|p| p.text.take()) else {
            return;
        };
        if let Some(ti) = self.text_input.as_ref() {
            ti.disable();
            ti.commit();
        }
        if commit && !t.text.trim().is_empty() {
            if let Some(pin) = self.pins.get_mut(i) {
                let id = pin.doc.new_id();
                let color = pin.current_color();
                let inv_zoom = 1.0 / pin.zoom.max(0.01);
                let fs = pin.text_font_size() * inv_zoom;
                let width = pin.width * inv_zoom;
                let mut shape = Shape::new(id, Tool::Text, color, width, pin.fill, t.x, t.y);
                shape.text = t.text;
                shape.font_size = fs;
                pin.doc.push(shape);
            }
        }
        if let Some(pin) = self.pins.get_mut(i) {
            pin.dirty = true;
        }
        self.pin_toolbar_dirty();
    }

    pub fn pin_key(&mut self, i: usize, event: KeyEvent, mods: Modifiers) {
        if i >= self.pins.len() {
            return;
        }
        let sym = event.keysym;
        let ctrl = mods.ctrl;
        let shift = mods.shift;

        // Text editing swallows most keys.
        if self.pins[i].text.is_some() {
            match sym {
                Keysym::Escape | Keysym::Return | Keysym::KP_Enter => {
                    self.finish_pin_text_edit(i, true);
                }
                Keysym::BackSpace => {
                    if let Some(pin) = self.pins.get_mut(i) {
                        if let Some(t) = pin.text.as_mut() {
                            if t.preedit.is_empty() {
                                t.text.pop();
                            }
                        }
                        pin.dirty = true;
                    }
                    self.update_pin_text_cursor(i);
                }
                _ => {
                    if !ctrl && !mods.alt && !mods.logo {
                        if let Some(s) = event.utf8.as_ref() {
                            if !s.is_empty() && !s.chars().any(|c| c.is_control()) {
                                if let Some(pin) = self.pins.get_mut(i) {
                                    if let Some(t) = pin.text.as_mut() {
                                        t.text.push_str(s);
                                    }
                                    pin.dirty = true;
                                }
                                self.update_pin_text_cursor(i);
                            }
                        }
                    }
                }
            }
            return;
        }

        if self.pins[i].editing {
            if self.pins[i].picking {
                if sym == Keysym::Escape {
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.picking = false;
                        pin.dirty = true;
                    }
                }
                return;
            }
            if ctrl && matches!(sym, Keysym::o | Keysym::O) {
                self.pin_ocr(i);
                return;
            }
            if ctrl && matches!(sym, Keysym::q | Keysym::Q) {
                self.pin_qr(i);
                return;
            }
            if sym == Keysym::Escape {
                if self.pins[i].drawing.is_some() || self.pins[i].erasing {
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.drawing = None;
                        pin.erasing = false;
                        pin.dirty = true;
                    }
                } else {
                    self.pin_exit_edit(i);
                }
                return;
            }
            if sym == Keysym::space || sym == Keysym::Return || sym == Keysym::KP_Enter {
                self.pin_exit_edit(i);
                return;
            }
            if ctrl && matches!(sym, Keysym::c | Keysym::C) {
                self.pin_copy(i);
                return;
            }
            if ctrl && matches!(sym, Keysym::s | Keysym::S) {
                if shift {
                    self.pin_quick_save(i);
                } else {
                    self.pin_save_as(i);
                }
                return;
            }
            if ctrl && matches!(sym, Keysym::p | Keysym::P) {
                self.pin_duplicate(i);
                return;
            }
            if ctrl && matches!(sym, Keysym::z | Keysym::Z) {
                if shift {
                    // Snipaste: Ctrl+Shift+Z removes all annotations.
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.drawing = None;
                        pin.erasing = false;
                        if pin.doc.clear_all() {
                            pin.dirty = true;
                        }
                    }
                    self.pin_toolbar_dirty();
                } else {
                    self.pin_undo(i);
                }
                return;
            }
            if ctrl && matches!(sym, Keysym::y | Keysym::Y) {
                self.pin_redo(i);
                return;
            }
            // Ctrl+1..8 pick a palette color.
            if ctrl && !mods.alt {
                let color = match sym {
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
                if let Some(c) = color {
                    if let Some(pin) = self.pins.get_mut(i) {
                        if c == ui::WHEEL_SLOT {
                            pin.picking = true;
                        } else {
                            pin.picking = false;
                            pin.color_idx = c;
                        }
                        pin.dirty = true;
                    }
                    self.pin_toolbar_dirty();
                    return;
                }
            }
            // Plain 1/2 adjust brush width (Snipaste), like [ ] and the wheel.
            if !ctrl && !mods.alt && matches!(sym, Keysym::_1 | Keysym::_2) {
                let step = if sym == Keysym::_1 { -1.0 } else { 1.0 };
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.width = (pin.width + step).clamp(1.0, 40.0);
                    pin.dirty = true;
                }
                self.pin_toolbar_dirty();
                return;
            }
            if !ctrl && !mods.alt {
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
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.tool = t;
                        pin.drawing = None;
                        pin.erasing = false;
                    }
                    self.pin_toolbar_dirty();
                    return;
                }
                if matches!(sym, Keysym::g | Keysym::G) {
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.fill = !pin.fill;
                        pin.dirty = true;
                    }
                    self.pin_toolbar_dirty();
                    return;
                }
                if sym == Keysym::bracketleft {
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.width = (pin.width - 1.0).clamp(1.0, 40.0);
                        pin.dirty = true;
                    }
                    self.pin_toolbar_dirty();
                    return;
                }
                if sym == Keysym::bracketright {
                    if let Some(pin) = self.pins.get_mut(i) {
                        pin.width = (pin.width + 1.0).clamp(1.0, 40.0);
                        pin.dirty = true;
                    }
                    self.pin_toolbar_dirty();
                    return;
                }
                if sym == Keysym::Delete || sym == Keysym::BackSpace {
                    self.pin_undo(i);
                    return;
                }
            }
            return;
        }

        // Normal (non-editing) pin shortcuts.
        if ctrl && matches!(sym, Keysym::o | Keysym::O) {
            self.pin_ocr(i);
            return;
        }
        if ctrl && matches!(sym, Keysym::q | Keysym::Q) {
            self.pin_qr(i);
            return;
        }
        if ctrl && matches!(sym, Keysym::u | Keysym::U) {
            self.pin_upload(i);
            return;
        }
        if ctrl && sym == Keysym::space {
            self.pin_gif_toggle(i);
            return;
        }
        if ctrl && matches!(sym, Keysym::g | Keysym::G) {
            self.pin_toggle_group(i);
            return;
        }
        if !ctrl && !mods.alt && sym == Keysym::comma {
            self.pin_gif_step(i, -1);
            return;
        }
        if !ctrl && !mods.alt && sym == Keysym::period {
            self.pin_gif_step(i, 1);
            return;
        }
        if sym == Keysym::space {
            self.pin_enter_edit(i);
            return;
        }
        if sym == Keysym::Escape
            || sym == Keysym::Delete
            || (ctrl && matches!(sym, Keysym::w | Keysym::W))
        {
            self.pin_close(i);
            return;
        }
        if ctrl && matches!(sym, Keysym::c | Keysym::C) {
            self.pin_copy(i);
            return;
        }
        if ctrl && matches!(sym, Keysym::s | Keysym::S) {
            if shift {
                self.pin_quick_save(i);
            } else {
                self.pin_save_as(i);
            }
            return;
        }
        if ctrl && matches!(sym, Keysym::t | Keysym::T) {
            self.pin_action(i, PinAction::TogglePassthrough);
            return;
        }
        if ctrl && matches!(sym, Keysym::r | Keysym::R) {
            self.pin_action(i, PinAction::Rotate);
            return;
        }
        if ctrl && (sym == Keysym::_0 || sym == Keysym::KP_0) {
            self.pin_action(i, PinAction::ZoomReset);
            return;
        }
        if ctrl && (sym == Keysym::equal || sym == Keysym::plus || sym == Keysym::KP_Add) {
            self.pin_action(i, PinAction::ZoomIn);
            return;
        }
        if ctrl && (sym == Keysym::minus || sym == Keysym::KP_Subtract) {
            self.pin_action(i, PinAction::ZoomOut);
            return;
        }
        if !ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.pin_action(i, PinAction::Flip);
            return;
        }
        if !ctrl && !mods.alt {
            match sym {
                Keysym::_1 => {
                    self.pin_rotate(i, 90);
                    return;
                }
                Keysym::_2 => {
                    self.pin_rotate(i, -90);
                    return;
                }
                Keysym::_3 => {
                    self.pin_action(i, PinAction::Flip);
                    return;
                }
                Keysym::_4 => {
                    self.pin_action(i, PinAction::FlipV);
                    return;
                }
                _ => {}
            }
        }
        // Arrow keys move the pin by 1px (10px with Shift); grouped pins
        // move together.
        let step = if shift { 10 } else { 1 };
        let (dx, dy) = match sym {
            Keysym::Left => (-step, 0),
            Keysym::Right => (step, 0),
            Keysym::Up => (0, -step),
            Keysym::Down => (0, step),
            _ => (0, 0),
        };
        if dx != 0 || dy != 0 {
            self.pin_move_group(i, dx, dy);
        }
    }

    pub fn pin_action(&mut self, i: usize, action: PinAction) {
        if i >= self.pins.len() {
            return;
        }
        match action {
            PinAction::Copy => self.pin_copy(i),
            PinAction::SaveAs => self.pin_save_as(i),
            PinAction::QuickSave => self.pin_quick_save(i),
            PinAction::Edit => self.pin_enter_edit(i),
            PinAction::Ocr => self.pin_ocr(i),
            PinAction::Upload => self.pin_upload(i),
            PinAction::ZoomReset => {
                let pin = &self.pins[i];
                let (cw, ch) = pin.content_dims();
                let rot = pin.rotation.rem_euclid(180) == 90;
                let base_w = pin.frame.width as f64;
                let base_h = pin.frame.height as f64;
                let ncw = (if rot { base_h } else { base_w }).round() as i32;
                let nch = (if rot { base_w } else { base_h }).round() as i32;
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.zoom = 1.0;
                    // Keep the center fixed while resetting zoom.
                    pin.x += (cw - ncw) / 2;
                    pin.y += (ch - nch) / 2;
                }
                self.pin_apply_geometry(i);
            }
            PinAction::ZoomIn => {
                let pin = &self.pins[i];
                let cx = pin.x as f64 + pin.w as f64 / 2.0;
                let cy = pin.y as f64 + pin.h as f64 / 2.0;
                self.pin_zoom_at(i, cx, cy, 1.25);
            }
            PinAction::ZoomOut => {
                let pin = &self.pins[i];
                let cx = pin.x as f64 + pin.w as f64 / 2.0;
                let cy = pin.y as f64 + pin.h as f64 / 2.0;
                self.pin_zoom_at(i, cx, cy, 1.0 / 1.25);
            }
            PinAction::Rotate => self.pin_rotate(i, 90),
            PinAction::Flip => {
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.flip_h = !pin.flip_h;
                    pin.dirty = true;
                }
            }
            PinAction::FlipV => {
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.flip_v = !pin.flip_v;
                    pin.dirty = true;
                }
            }
            PinAction::ToggleBorder => {
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.border = !pin.border;
                }
                self.pin_apply_geometry(i);
            }
            PinAction::ToggleShadow => {
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.shadow = !pin.shadow;
                }
                self.pin_apply_geometry(i);
            }
            PinAction::TogglePassthrough => {
                if let Some(pin) = self.pins.get_mut(i) {
                    pin.passthrough = !pin.passthrough;
                }
                self.pin_apply_input_region(i);
            }
            PinAction::PrevFrame => self.pin_gif_step(i, -1),
            PinAction::NextFrame => self.pin_gif_step(i, 1),
            PinAction::TogglePlay => self.pin_gif_toggle(i),
            PinAction::ToggleGroup => self.pin_toggle_group(i),
            PinAction::Close => self.pin_close(i),
        }
    }

    /// Upload the rendered pin (zoom / rotation / flip / patched annotations)
    /// to the configured PicGo backend.
    pub fn pin_upload(&mut self, i: usize) {
        if self.pins.get(i).map(|p| p.text.is_some()).unwrap_or(false) {
            self.finish_pin_text_edit(i, true);
        }
        let Some(pin) = self.pins.get(i) else { return };
        if let Some(gif) = pristine_gif(pin) {
            self.start_upload_bytes(gif.to_vec(), "gif", "贴图");
            return;
        }
        let frame = render_pin_frame(pin);
        self.start_upload_frame(frame, "贴图");
    }

    pub fn pin_copy(&mut self, i: usize) {
        if self.pins.get(i).map(|p| p.text.is_some()).unwrap_or(false) {
            self.finish_pin_text_edit(i, true);
        }
        let Some(pin) = self.pins.get(i) else { return };
        if let Some(gif) = pristine_gif(pin) {
            match clipboard::copy_image(gif, "image/gif") {
                Ok(()) => {
                    log::info!(
                        "pin copy: GIF {} bytes ({} frames)",
                        gif.len(),
                        pin.gif_frames.len()
                    );
                    if self.config.notifications {
                        notify::notify(
                            "已复制贴图（GIF 动图）",
                            &format!(
                                "{} × {} · {} 帧",
                                pin.frame.width,
                                pin.frame.height,
                                pin.gif_frames.len()
                            ),
                        );
                    }
                }
                Err(e) => {
                    log::error!("pin GIF copy failed: {e:#}");
                    notify::notify("WayPin 复制失败", &format!("{e:#}"));
                }
            }
            return;
        }
        let frame = render_pin_frame(pin);
        match frame
            .to_png()
            .map_err(anyhow::Error::from)
            .and_then(|png| clipboard::copy_png(&png))
        {
            Ok(()) => {
                if self.config.notifications {
                    notify::notify(
                        "已复制贴图",
                        &format!("{} × {} 像素", frame.width, frame.height),
                    );
                }
            }
            Err(e) => {
                log::error!("pin copy failed: {e:#}");
                notify::notify("WayPin 复制失败", &format!("{e:#}"));
            }
        }
    }

    /// Quick-save directly into the configured save directory.
    pub fn pin_quick_save(&mut self, i: usize) {
        if self.pins.get(i).map(|p| p.text.is_some()).unwrap_or(false) {
            self.finish_pin_text_edit(i, true);
        }
        let Some(pin) = self.pins.get(i) else { return };
        let frame = render_pin_frame(pin);
        let cfg = self.config.clone();
        let mut path = cfg.next_save_path(frame.width, frame.height);
        if let Some(gif) = pristine_gif(pin) {
            path.set_extension("gif");
            match std::fs::write(&path, gif) {
                Ok(()) => {
                    log::info!("pin GIF quick-saved to {}", path.display());
                    if cfg.notifications {
                        notify::notify("贴图已快捷保存（GIF 动图）", &path.to_string_lossy());
                    }
                }
                Err(e) => {
                    log::error!("pin GIF save failed: {e:#}");
                    notify::notify("WayPin 保存失败", &format!("{e:#}"));
                }
            }
            return;
        }
        match frame.save(&path, &cfg.format, cfg.quality) {
            Ok(()) => {
                log::info!("pin quick-saved to {}", path.display());
                if cfg.notifications {
                    notify::notify("贴图已快捷保存", &path.to_string_lossy());
                }
            }
            Err(e) => {
                log::error!("pin save failed: {e:#}");
                notify::notify("WayPin 保存失败", &format!("{e:#}"));
            }
        }
    }

    /// Save the pin (patches included) to a user-chosen location through the
    /// native dialog (kdialog, with a zenity fallback). The dialog runs on a
    /// worker thread so the daemon keeps processing Wayland events.
    pub fn pin_save_as(&mut self, i: usize) {
        if self.pins.get(i).map(|p| p.text.is_some()).unwrap_or(false) {
            self.finish_pin_text_edit(i, true);
        }
        let Some(pin) = self.pins.get(i) else { return };
        let frame = render_pin_frame(pin);
        let cfg = self.config.clone();
        if let Some(gif) = pristine_gif(pin) {
            save::spawn_save_as_gif(gif.to_vec(), frame, cfg, "WayPin 保存贴图");
            return;
        }
        save::spawn_save_as(frame, cfg, "WayPin 保存贴图");
    }

    // -- context menu ------------------------------------------------------

    pub fn open_pin_menu(&mut self, i: usize, wx: f64, wy: f64) {
        let Some(pin) = self.pins.get(i) else { return };
        let outs = self.outputs();
        let target = outs
            .iter()
            .find(|o| {
                wx >= o.1 as f64
                    && wx < (o.1 + o.3) as f64
                    && wy >= o.2 as f64
                    && wy < (o.2 + o.4) as f64
            })
            .or_else(|| outs.iter().find(|o| o.0 == pin.output))
            .cloned();
        let Some((out_wl, ox, oy, ow, oh, _scale, _)) = target else {
            return;
        };
        let mh = (MENU_ITEMS.len() as f64 * MENU_ITEM_H + MENU_PAD * 2.0).ceil() as i32;
        let mw = MENU_W as i32;
        let mut mx = wx.round() as i32;
        let mut my = wy.round() as i32;
        if mx + mw > ox + ow {
            mx = (ox + ow - mw).max(ox);
        }
        if my + mh > oy + oh {
            my = (oy + oh - mh).max(oy);
        }
        mx = mx.max(ox);
        my = my.max(oy);

        // Drop any existing menu before creating the new surface.
        self.pin_menu = None;
        let wl = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            wl.clone(),
            Layer::Top,
            Some("waypin-pin-menu"),
            Some(&out_wl),
        );
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_size(mw as u32, mh as u32);
        layer.set_margin(my - oy, 0, 0, mx - ox);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        layer.commit();
        self.pin_menu = Some(PinMenu {
            layer,
            wl,
            pin_index: i,
            ox,
            oy,
            x: mx,
            y: my,
            w: mw as u32,
            h: mh as u32,
            configured: false,
            dirty: true,
            hover: None,
        });
        self.focus = crate::app::Focus::PinMenu;
    }

    pub fn pin_menu_configure(&mut self, w: u32, h: u32) {
        let Some(m) = self.pin_menu.as_mut() else {
            return;
        };
        if w > 0 {
            m.w = w;
        }
        if h > 0 {
            m.h = h;
        }
        m.configured = true;
        m.dirty = true;
    }

    pub fn pin_menu_redraw(&mut self) {
        let Some(m) = self.pin_menu.as_mut() else {
            return;
        };
        if !m.configured || m.w == 0 || m.h == 0 {
            return;
        }
        m.dirty = false;
        let m = self.pin_menu.as_ref().unwrap();
        let pin = self.pins.get(m.pin_index);
        let wl = m.wl.clone();
        paint_buffer(&mut self.pool, &wl, m.w, m.h, |ctx| {
            draw_pin_menu(ctx, m, pin);
        });
        wl.commit();
    }

    fn pin_menu_item_at(&self, lx: f64, ly: f64) -> Option<usize> {
        let m = self.pin_menu.as_ref()?;
        let _ = m;
        if lx < MENU_PAD || ly < MENU_PAD {
            return None;
        }
        let idx = ((ly - MENU_PAD) / MENU_ITEM_H).floor() as usize;
        if idx < MENU_ITEMS.len() && lx <= MENU_W - MENU_PAD {
            Some(idx)
        } else {
            None
        }
    }

    pub fn pin_menu_pointer(&mut self, event: &PointerEvent) {
        match event.kind {
            PointerEventKind::Motion { .. } => {
                let idx = self.pin_menu_item_at(event.position.0, event.position.1);
                if let Some(m) = self.pin_menu.as_mut() {
                    if m.hover != idx {
                        m.hover = idx;
                        m.dirty = true;
                    }
                }
            }
            PointerEventKind::Leave { .. } => {
                // Only close when the pointer leaves without a press.
                self.pin_menu = None;
                if self.focus == crate::app::Focus::PinMenu {
                    self.focus = crate::app::Focus::None;
                }
            }
            PointerEventKind::Press { button, .. } => {
                if button != BTN_LEFT {
                    self.pin_menu = None;
                    return;
                }
                let idx = self.pin_menu_item_at(event.position.0, event.position.1);
                let Some(m) = self.pin_menu.as_ref() else {
                    return;
                };
                let pin_index = m.pin_index;
                self.pin_menu = None;
                if self.focus == crate::app::Focus::PinMenu {
                    self.focus = crate::app::Focus::None;
                }
                if let Some(idx) = idx {
                    if let Some(action) = MENU_ITEMS.get(idx).copied() {
                        self.pin_action(pin_index, action);
                    }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Canvas origin for a workspace point (primary canvas if none contains it).
fn pin_canvas_at(pin: &Pin, wx: f64, wy: f64) -> (i32, i32) {
    if pin.ox as f64 <= wx
        && wx < (pin.ox + pin.out_w) as f64
        && pin.oy as f64 <= wy
        && wy < (pin.oy + pin.out_h) as f64
    {
        return (pin.ox, pin.oy);
    }
    for c in &pin.extra {
        if c.ox as f64 <= wx
            && wx < (c.ox + c.out_w) as f64
            && c.oy as f64 <= wy
            && wy < (c.oy + c.out_h) as f64
        {
            return (c.ox, c.oy);
        }
    }
    (pin.ox, pin.oy)
}

fn pin_canvas_origin(pin: &Pin, surface: &wl_surface::WlSurface) -> Option<(i32, i32)> {
    if pin.wl.id() == surface.id() {
        return Some((pin.ox, pin.oy));
    }
    pin.extra
        .iter()
        .find(|c| c.wl.id() == surface.id())
        .map(|c| (c.ox, c.oy))
}

fn set_canvas_input_region(
    compositor: &smithay_client_toolkit::compositor::CompositorState,
    wl: &wl_surface::WlSurface,
    ox: i32,
    oy: i32,
    ow: i32,
    oh: i32,
    rect: (i32, i32, i32, i32),
    passthrough: bool,
) {
    let Ok(region) = Region::new(compositor) else {
        return;
    };
    if !passthrough {
        let (px, py, pw, ph) = rect;
        let x0 = px.max(ox);
        let y0 = py.max(oy);
        let x1 = (px + pw).min(ox + ow);
        let y1 = (py + ph).min(oy + oh);
        if x1 > x0 && y1 > y0 {
            region.add(x0 - ox, y0 - oy, x1 - x0, y1 - y0);
        }
    }
    wl.set_input_region(Some(region.wl_region()));
}

/// Regenerate a persistent canvas buffer's stale regions from the current
/// pin state and attach/commit it. Returns `false` when the buffer could not
/// be synced yet (e.g. it became active) so the caller retries.
#[allow(clippy::too_many_arguments)]
fn sync_canvas_buf(
    buf: &mut CanvasBuf,
    pool: &mut SlotPool,
    compositor: &CompositorState,
    pin: &Pin,
    wl: &wl_surface::WlSurface,
    ox: i32,
    oy: i32,
    out_w: i32,
    out_h: i32,
    scale: u32,
    new_rect: Option<(i32, i32, i32, i32)>,
) -> bool {
    let bw = out_w as u32 * scale;
    let bh = out_h as u32 * scale;
    let stride = (bw * 4) as usize;
    let rects = std::mem::take(&mut buf.stale);
    let synced = {
        let Some(mem) = pool.canvas(&buf.buffer) else {
            buf.stale = rects;
            return false;
        };
        let need = stride * bh as usize;
        if mem.len() < need {
            buf.stale = rects;
            return false;
        }
        let mem = &mut mem[..need];
        let px = pin.x - ox;
        let py = pin.y - oy;
        for r in &rects {
            let rw = r.2 as u32 * scale;
            let rh = r.3 as u32 * scale;
            let Ok(mut surf) = ImageSurface::create(Format::ARgb32, rw as i32, rh as i32) else {
                continue;
            };
            {
                let Ok(ctx) = CairoContext::new(&surf) else {
                    continue;
                };
                let _ = ctx.set_operator(Operator::Clear);
                let _ = ctx.paint();
                let _ = ctx.set_operator(Operator::Over);
                if new_rect.is_some() {
                    ctx.translate(
                        (px - r.0) as f64 * scale as f64,
                        (py - r.1) as f64 * scale as f64,
                    );
                    draw_pin(&ctx, pin, scale);
                }
            }
            surf.flush();
            let src_stride = surf.stride() as usize;
            if let Ok(data) = surf.data() {
                let row_bytes = rw as usize * 4;
                let x_off = r.0 as usize * scale as usize * 4;
                let y_off = r.1 as usize * scale as usize;
                for row in 0..rh as usize {
                    let s = row * src_stride;
                    let d = (y_off + row) * stride + x_off;
                    mem[d..d + row_bytes].copy_from_slice(&data[s..s + row_bytes]);
                }
            }
        }
        true
    };
    if !synced {
        buf.stale = rects;
        return false;
    }
    for r in &rects {
        let s = scale as i32;
        wl.damage_buffer(r.0 * s, r.1 * s, r.2 * s, r.3 * s);
    }
    if let Ok(region) = Region::new(compositor) {
        if !pin.passthrough {
            if let Some(r) = new_rect {
                region.add(r.0, r.1, r.2, r.3);
            }
        }
        wl.set_input_region(Some(region.wl_region()));
    }
    wl.set_buffer_scale(scale as i32);
    if buf.buffer.attach_to(wl).is_err() {
        buf.stale = rects;
        return false;
    }
    wl.commit();
    true
}

fn draw_pin(ctx: &CairoContext, pin: &Pin, out_scale: u32) {
    ctx.save();
    ctx.scale(out_scale as f64, out_scale as f64);
    let (cw, ch) = pin.content_dims();
    let pad = pin.pad() as f64;
    let cwf = cw as f64;
    let chf = ch as f64;

    // Shadow: layered rounded rectangles behind the content.
    if pin.shadow {
        let layers = 8;
        for i in (0..layers).rev() {
            let t = i as f64 / layers as f64;
            let spread = 1.0 + t * (pad - 1.0);
            let alpha = 0.10 * (1.0 - t).powf(1.6) + 0.015;
            rounded_rect_path(
                ctx,
                pad - spread,
                pad - spread + 2.0,
                cwf + spread * 2.0,
                chf + spread * 2.0,
                6.0 + spread,
            );
            ctx.set_source_rgba(0.0, 0.0, 0.0, alpha);
            let _ = ctx.fill();
        }
    }

    // Content, rotated/flipped/scaled, clipped to its rectangle.
    ctx.save();
    ctx.rectangle(pad, pad, cwf, chf);
    ctx.clip();
    if pin.opacity < 0.999 {
        ctx.push_group();
    }
    ctx.translate(pad + cwf / 2.0, pad + chf / 2.0);
    if pin.rotation != 0 {
        ctx.rotate(pin.rotation as f64 * std::f64::consts::PI / 180.0);
    }
    if pin.flip_h || pin.flip_v {
        ctx.scale(
            if pin.flip_h { -1.0 } else { 1.0 },
            if pin.flip_v { -1.0 } else { 1.0 },
        );
    }
    let base_w = pin.frame.width as f64 * pin.zoom;
    let base_h = pin.frame.height as f64 * pin.zoom;
    let sx = base_w / pin.frame.width as f64;
    let sy = base_h / pin.frame.height as f64;
    ctx.scale(sx, sy);
    let _ = ctx.set_source_surface(
        &pin.surface,
        -(pin.frame.width as f64) / 2.0,
        -(pin.frame.height as f64) / 2.0,
    );
    ctx.source().set_filter(if pin.zoom >= 1.0 {
        Filter::Nearest
    } else {
        Filter::Good
    });
    let _ = ctx.paint();
    // Post-pin annotations are drawn in frame coordinates so they zoom, rotate
    // and flip together with the image.
    if !pin.doc.shapes.is_empty() || pin.drawing.is_some() || pin.text.is_some() {
        ctx.save();
        ctx.translate(
            -(pin.frame.width as f64) / 2.0,
            -(pin.frame.height as f64) / 2.0,
        );
        draw_pin_annotations(ctx, pin);
        ctx.restore();
    }
    if pin.opacity < 0.999 {
        ctx.pop_group_to_source().ok();
        let _ = ctx.paint_with_alpha(pin.opacity.clamp(0.0, 1.0));
    }
    ctx.restore();

    // Border.
    if pin.border {
        let inset = if pin.shadow { 0.5 } else { 0.5 };
        rounded_rect_path(
            ctx,
            pad - inset,
            pad - inset,
            cwf + inset * 2.0,
            chf + inset * 2.0,
            if pin.shadow { 3.0 } else { 0.0 },
        );
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.42);
        ctx.set_line_width(1.0);
        let _ = ctx.stroke();
        rounded_rect_path(
            ctx,
            pad + inset,
            pad + inset,
            cwf - inset * 2.0,
            chf - inset * 2.0,
            if pin.shadow { 2.0 } else { 0.0 },
        );
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.30);
        let _ = ctx.stroke();
    }
    ctx.restore();
}

fn draw_pin_toolbar(ctx: &CairoContext, tb: &PinToolbar, pin: Option<&Pin>) {
    ctx.save();
    ctx.translate(PIN_TB_PAD_X, PIN_TB_PAD_TOP);
    let tw = tb.w as f64 - 2.0 * PIN_TB_PAD_X;
    let (tool, color_idx, temp_color, width, fill, can_undo, can_redo) = match pin {
        Some(p) => (
            p.tool,
            p.color_idx,
            p.temp_color,
            p.width,
            p.fill,
            p.doc.can_undo(),
            p.doc.can_redo(),
        ),
        None => (Tool::Rect, 0, ui::TEMP_DEFAULT, 4.0, false, false, false),
    };
    ui::draw_toolbar(
        ctx, tw, tb.hover, tool, false, color_idx, temp_color, width, fill, can_undo, can_redo,
        false,
    );
    ctx.restore();
}

/// Draw the pin's post-pin annotations. `ctx` must be in frame image
/// coordinates (origin at the frame's top-left).
fn draw_pin_annotations(ctx: &CairoContext, pin: &Pin) {
    let mut cache = RenderCache::default();
    for shape in &pin.doc.shapes {
        annotate::draw_shape(ctx, shape, &pin.surface, &mut cache);
    }
    if let Some(shape) = &pin.drawing {
        annotate::draw_shape(ctx, shape, &pin.surface, &mut cache);
    }
    if let Some(t) = &pin.text {
        let inv_zoom = 1.0 / pin.zoom.max(0.01);
        let fs = pin.text_font_size() * inv_zoom;
        let color = pin.current_color();
        let fg = annotate::text_fg(color, pin.fill);
        if !t.text.is_empty() {
            annotate::draw_text_shape(ctx, &t.text, t.x, t.y, fs, color, pin.fill);
        }
        let (tw, th) = measure_text(&t.text, fs, false);
        let px = t.x + tw;
        let mut caret_x = px;
        if !t.preedit.is_empty() {
            let (pw, _) = draw_text(ctx, &t.preedit, px, t.y, fs, fg, false);
            ctx.set_source_rgba(fg[0] as f64, fg[1] as f64, fg[2] as f64, 0.9);
            ctx.set_line_width(1.5 * inv_zoom);
            ctx.move_to(px, t.y + th + 2.0 * inv_zoom);
            ctx.line_to(px + pw, t.y + th + 2.0 * inv_zoom);
            ctx.stroke().ok();
            caret_x = px + pw;
        }
        ctx.set_source_rgba(fg[0] as f64, fg[1] as f64, fg[2] as f64, 0.95);
        ctx.set_line_width(1.6 * inv_zoom);
        ctx.move_to(caret_x + 1.0 * inv_zoom, t.y + 2.0 * inv_zoom);
        ctx.line_to(caret_x + 1.0 * inv_zoom, t.y + th + 2.0 * inv_zoom);
        ctx.stroke().ok();
    }
}

fn draw_pin_menu(ctx: &CairoContext, m: &PinMenu, pin: Option<&Pin>) {
    let w = m.w as f64;
    let h = m.h as f64;
    ui::draw_panel(ctx, 0.0, 0.0, w, h, 10.0, true);
    for (idx, action) in MENU_ITEMS.iter().enumerate() {
        let y = MENU_PAD + idx as f64 * MENU_ITEM_H;
        let rect = (MENU_PAD, y, w - MENU_PAD * 2.0, MENU_ITEM_H);
        let hover = m.hover == Some(idx);
        let is_close = *action == PinAction::Close;
        if hover {
            rounded_rect_path(ctx, rect.0, rect.1, rect.2, rect.3, 6.0);
            if is_close {
                ctx.set_source_rgba(0.85, 0.25, 0.22, 0.92);
            } else {
                ctx.set_source_rgba(0.24, 0.52, 1.0, 0.92);
            }
            let _ = ctx.fill();
        }
        let fg = if is_close {
            [1.0, 0.52, 0.50, 1.0]
        } else {
            [0.93, 0.94, 0.97, 1.0]
        };
        let fg = if hover { [1.0, 1.0, 1.0, 1.0] } else { fg };
        draw_text(
            ctx,
            menu_action_label(*action),
            rect.0 + 10.0,
            rect.1 + 7.0,
            13.5,
            fg,
            false,
        );
        let hint = menu_action_hint(*action);
        if !hint.is_empty() {
            let (tw, _) = measure_text(hint, 12.0, false);
            draw_text(
                ctx,
                hint,
                rect.0 + rect.2 - tw - 10.0,
                rect.1 + 8.0,
                12.0,
                [0.62, 0.65, 0.72, 1.0],
                false,
            );
        }
        if let Some(pin) = pin {
            if let Some(checked) = menu_action_toggle(pin, *action) {
                let cx = rect.0 + rect.2 - 18.0;
                let cy = rect.1 + rect.3 / 2.0;
                rounded_rect_path(ctx, cx - 8.0, cy - 8.0, 16.0, 16.0, 4.0);
                if checked {
                    ctx.set_source_rgba(0.16, 0.46, 1.0, 1.0);
                    let _ = ctx.fill();
                    ctx.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                    ctx.set_line_width(2.0);
                    ctx.move_to(cx - 4.0, cy);
                    ctx.line_to(cx - 1.0, cy + 3.0);
                    ctx.line_to(cx + 4.5, cy - 3.5);
                    let _ = ctx.stroke();
                } else {
                    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.22);
                    ctx.set_line_width(1.2);
                    let _ = ctx.stroke();
                }
            }
        }
    }
    let _ = (m.x, m.y, m.ox, m.oy);
}

/// Original GIF bytes when the pin is an unmodified animated GIF: no
/// annotations, no zoom, no rotation, no flips. In that case copy / save /
/// upload can use the source bytes verbatim so the animation survives.
fn pristine_gif(pin: &Pin) -> Option<&[u8]> {
    let bytes = pin.gif_source.as_deref()?;
    if pin.gif_frames.len() <= 1 {
        return None;
    }
    if pin.zoom != 1.0
        || pin.rotation != 0
        || pin.flip_h
        || pin.flip_v
        || !pin.doc.shapes.is_empty()
    {
        return None;
    }
    Some(bytes)
}

/// Render the pin's visible content (zoom + rotation + flip, no border/shadow).
fn render_pin_frame(pin: &Pin) -> Frame {
    let (cw, ch) = pin.content_dims();
    let w = cw.max(1) as u32;
    let h = ch.max(1) as u32;
    let Ok(mut surface) = ImageSurface::create(cairo::Format::ARgb32, w as i32, h as i32) else {
        return Frame {
            width: w,
            height: h,
            rgba: vec![0; (w * h * 4) as usize],
        };
    };
    {
        let ctx = CairoContext::new(&surface).expect("cairo context");
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        let _ = ctx.paint();
        ctx.translate(w as f64 / 2.0, h as f64 / 2.0);
        if pin.rotation != 0 {
            ctx.rotate(pin.rotation as f64 * std::f64::consts::PI / 180.0);
        }
        if pin.flip_h || pin.flip_v {
            ctx.scale(
                if pin.flip_h { -1.0 } else { 1.0 },
                if pin.flip_v { -1.0 } else { 1.0 },
            );
        }
        let base_w = pin.frame.width as f64 * pin.zoom;
        let base_h = pin.frame.height as f64 * pin.zoom;
        ctx.scale(
            base_w / pin.frame.width as f64,
            base_h / pin.frame.height as f64,
        );
        let _ = ctx.set_source_surface(
            &pin.surface,
            -(pin.frame.width as f64) / 2.0,
            -(pin.frame.height as f64) / 2.0,
        );
        let _ = ctx.paint();
        // Patched annotations are part of the copied/saved image.
        if !pin.doc.shapes.is_empty() {
            ctx.translate(
                -(pin.frame.width as f64) / 2.0,
                -(pin.frame.height as f64) / 2.0,
            );
            let mut cache = RenderCache::default();
            for shape in &pin.doc.shapes {
                annotate::draw_shape(&ctx, shape, &pin.surface, &mut cache);
            }
        }
    }
    Frame::from_cairo(&mut surface).unwrap_or(Frame {
        width: w,
        height: h,
        rgba: vec![0; (w * h * 4) as usize],
    })
}

// ---------------------------------------------------------------------------
// Debug helpers (hidden CLI: `waypin debug ...`) — exercise pin patching
// without a physical pointer; used for end-to-end verification.
// ---------------------------------------------------------------------------

impl App {
    pub fn debug_pin(&mut self, parts: &[&str]) {
        let pi = |v: &str| v.parse::<usize>().ok();
        let pf = |v: &str| v.parse::<f64>().ok();
        match parts {
            ["pin-edit", i] => {
                if let Some(i) = pi(i) {
                    self.pin_enter_edit(i);
                }
            }
            ["pin-exit", i] => {
                if let Some(i) = pi(i) {
                    self.pin_exit_edit(i);
                }
            }
            ["pin-key", i, spec] => {
                if let Some(i) = pi(i) {
                    self.debug_pin_key(i, spec);
                }
            }
            ["pin-pointer", i, action, wx, wy] => {
                if let (Some(i), Some(wx), Some(wy)) = (pi(i), pf(wx), pf(wy)) {
                    self.debug_pin_pointer(i, action, wx, wy);
                }
            }
            ["pin-toolbar", name] => self.debug_toolbar_item(name),
            ["pin-mods", spec] => {
                self.modifiers = Modifiers {
                    shift: *spec == "shift",
                    ctrl: *spec == "ctrl",
                    alt: *spec == "alt",
                    ..Default::default()
                };
            }
            ["pin-rotate", i, deg] => {
                if let (Some(i), Some(deg)) = (pi(i), deg.parse::<i32>().ok()) {
                    self.pin_rotate(i, deg);
                }
            }
            ["pin-zoom", i, f] => {
                if let (Some(i), Some(f)) = (pi(i), pf(f)) {
                    let pin = &self.pins[i];
                    let cx = pin.x as f64 + pin.w as f64 / 2.0;
                    let cy = pin.y as f64 + pin.h as f64 / 2.0;
                    self.pin_zoom_at(i, cx, cy, f);
                }
            }
            ["pin-reset", i] => {
                if let Some(i) = pi(i) {
                    self.pin_reset(i);
                }
            }
            ["pin-save", i] => {
                if let Some(i) = pi(i) {
                    self.pin_quick_save(i);
                }
            }
            ["pin-save-as", i] => {
                if let Some(i) = pi(i) {
                    self.pin_save_as(i);
                }
            }
            ["pins"] => {
                for (k, p) in self.pins.iter().enumerate() {
                    log::info!(
                        "pin {k}: x={} y={} w={} h={} zoom={:.3} rot={} flip_h={} flip_v={} editing={} shapes={} frame={}x{}",
                        p.x,
                        p.y,
                        p.w,
                        p.h,
                        p.zoom,
                        p.rotation,
                        p.flip_h,
                        p.flip_v,
                        p.editing,
                        p.doc.shapes.len(),
                        p.frame.width,
                        p.frame.height
                    );
                    log::info!(
                        "pin {k}: tool={:?} width={} fill={} color_idx={}",
                        p.tool,
                        p.width,
                        p.fill,
                        p.color_idx
                    );
                    log::info!(
                        "pin {k}: gif_frames={} gif_index={} gif_playing={} gif_source_len={}",
                        p.gif_frames.len(),
                        p.gif_index,
                        p.gif_playing,
                        p.gif_source.as_ref().map(|b| b.len()).unwrap_or(0)
                    );
                    for (n, sh) in p.doc.shapes.iter().enumerate() {
                        let (bx0, by0, bx1, by1) = sh.bbox();
                        log::info!(
                            "pin {k} shape {n}: tool={:?} width={:.2} fill={} ({:.1},{:.1})-({:.1},{:.1})",
                            sh.tool,
                            sh.width,
                            sh.fill,
                            bx0,
                            by0,
                            bx1,
                            by1
                        );
                    }
                }
                log::info!(
                    "input modifiers: shift={} ctrl={} alt={}",
                    self.modifiers.shift,
                    self.modifiers.ctrl,
                    self.modifiers.alt
                );
                if self.pins.is_empty() {
                    log::info!("no pins");
                }
            }
            ["pin-copy", i] => {
                if let Some(i) = pi(i) {
                    self.pin_copy(i);
                }
            }
            ["pin-upload", i] => {
                if let Some(i) = pi(i) {
                    self.pin_upload(i);
                }
            }
            _ => log::warn!("unknown debug command: {parts:?}"),
        }
    }

    fn debug_pin_pointer(&mut self, i: usize, action: &str, wx: f64, wy: f64) {
        let Some(pin) = self.pins.get(i) else { return };
        // Canvas surfaces are full-output and stationary: workspace -> canvas-local.
        let mut origin = (pin.ox, pin.oy);
        let mut wl = pin.wl.clone();
        for c in &pin.extra {
            if wx >= c.ox as f64 && wx < (c.ox + c.out_w) as f64
                && wy >= c.oy as f64 && wy < (c.oy + c.out_h) as f64
            {
                origin = (c.ox, c.oy);
                wl = c.wl.clone();
                break;
            }
        }
        let pos = (wx - origin.0 as f64, wy - origin.1 as f64);
        let kind = match action {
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
            "middle" => PointerEventKind::Press {
                time: 0,
                button: BTN_MIDDLE,
                serial: 0,
            },
            _ => return,
        };
        let ev = PointerEvent {
            surface: wl,
            position: pos,
            kind,
        };
        self.pin_pointer(i, &ev);
    }

    fn debug_pin_key(&mut self, i: usize, spec: &str) {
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
            "5" => Keysym::_5,
            "6" => Keysym::_6,
            "7" => Keysym::_7,
            "8" => Keysym::_8,
            "r" => Keysym::r,
            "o" => Keysym::o,
            "q" => Keysym::q,
            "comma" => Keysym::comma,
            "period" => Keysym::period,
            "a" => Keysym::a,
            "l" => Keysym::l,
            "p" => Keysym::p,
            "h" => Keysym::h,
            "m" => Keysym::m,
            "u" => Keysym::u,
            "t" => Keysym::t,
            "n" => Keysym::n,
            "x" => Keysym::x,
            "g" => Keysym::g,
            "c" => Keysym::c,
            "C" => Keysym::C,
            "s" => Keysym::s,
            "S" => Keysym::S,
            "z" => Keysym::z,
            "Z" => Keysym::Z,
            "y" => Keysym::y,
            "Y" => Keysym::Y,
            "w" => Keysym::w,
            "f" => Keysym::f,
            "f5" => Keysym::F5,
            "left" => Keysym::Left,
            "right" => Keysym::Right,
            "up" => Keysym::Up,
            "down" => Keysym::Down,
            "bracketleft" => Keysym::bracketleft,
            "bracketright" => Keysym::bracketright,
            _ => {
                log::warn!("debug pin-key: unknown key {name}");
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
        self.pin_key(i, ev, mods);
    }

    fn debug_toolbar_item(&mut self, name: &str) {
        let Some(tb) = self.pin_toolbar.as_ref() else {
            log::warn!("debug toolbar: no pin toolbar open");
            return;
        };
        let item = match name {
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
            "width-" => ui::Item::WidthMinus,
            "width+" => ui::Item::WidthPlus,
            "fill" => ui::Item::Fill,
            "pin" => ui::Item::Pin,
            "copy" => ui::Item::Copy,
            "upload" => ui::Item::Upload,
            "save" => ui::Item::Save,
            "cancel" => ui::Item::Cancel,
            other => {
                if let Some(n) = other.strip_prefix("color") {
                    match n.parse::<usize>() {
                        Ok(c) if c < ui::PALETTE_SLOTS => ui::Item::Color(c),
                        _ => {
                            log::warn!("debug toolbar: bad color {other}");
                            return;
                        }
                    }
                } else {
                    log::warn!("debug toolbar: unknown item {other}");
                    return;
                }
            }
        };
        let tw = tb.w as f64 - 2.0 * PIN_TB_PAD_X;
        let hits = ui::toolbar_hits(tw, false);
        let Some(hit) = hits.iter().find(|h| h.item == item) else {
            return;
        };
        let pos = (
            PIN_TB_PAD_X + hit.x + hit.w / 2.0,
            PIN_TB_PAD_TOP + hit.y + hit.h / 2.0,
        );
        let wl = tb.wl.clone();
        let ev = PointerEvent {
            surface: wl,
            position: pos,
            kind: PointerEventKind::Press {
                time: 0,
                button: BTN_LEFT,
                serial: 0,
            },
        };
        self.pin_toolbar_pointer(&ev);
    }
}
