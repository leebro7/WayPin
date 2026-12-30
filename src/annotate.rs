//! Annotation model and Cairo rendering shared by the capture overlay, pins,
//! history thumbnails and exported images.

use crate::frame::Frame;
use crate::text::{measure_text, rounded_rect_path};
use cairo::{Context, Filter, ImageSurface, Operator};
use std::collections::HashMap;

pub type Color = [f32; 4];

/// Map normalized pen pressure (0..1, 1.0 = full/mouse) to a stroke-width
/// multiplier. Mouse / pressure-less input always uses 1.0 so existing
/// behaviour is unchanged; a light tablet touch gets a thin stroke.
pub fn pressure_factor(p: f64) -> f64 {
    0.2 + 0.8 * p.clamp(0.0, 1.0)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Tool {
    Rect,
    Ellipse,
    Arrow,
    Line,
    Pen,
    Marker,
    Mosaic,
    Blur,
    Text,
    Step,
    Eraser,
}

impl Tool {
    pub fn label(self) -> &'static str {
        match self {
            Tool::Rect => "矩形",
            Tool::Ellipse => "椭圆",
            Tool::Arrow => "箭头",
            Tool::Line => "直线",
            Tool::Pen => "画笔",
            Tool::Marker => "记号笔",
            Tool::Mosaic => "马赛克",
            Tool::Blur => "模糊",
            Tool::Text => "文字",
            Tool::Step => "序号",
            Tool::Eraser => "橡皮擦",
        }
    }

    /// Tools that are created by dragging a rubber band (two points).
    pub fn is_box_tool(self) -> bool {
        matches!(
            self,
            Tool::Rect | Tool::Ellipse | Tool::Arrow | Tool::Line | Tool::Mosaic | Tool::Blur
        )
    }

    /// Tools that are created by a free-hand stroke by default.
    pub fn is_stroke_tool(self) -> bool {
        matches!(self, Tool::Pen | Tool::Marker)
    }

    /// Tools that support the Fill toggle (`G` / toolbar).
    pub fn supports_fill(self) -> bool {
        matches!(
            self,
            Tool::Rect | Tool::Ellipse | Tool::Mosaic | Tool::Blur | Tool::Text | Tool::Eraser
        )
    }

    /// Tools that use the current color.
    pub fn uses_color(self) -> bool {
        !matches!(self, Tool::Mosaic | Tool::Blur | Tool::Eraser)
    }

    /// Tools that use the current stroke width.
    pub fn uses_width(self) -> bool {
        matches!(
            self,
            Tool::Rect | Tool::Ellipse | Tool::Arrow | Tool::Line | Tool::Pen | Tool::Marker
        )
    }
}

#[derive(Clone, Debug)]
pub struct Shape {
    pub id: u64,
    pub tool: Tool,
    pub color: Color,
    pub width: f64,
    pub fill: bool,
    /// Normalized pressure (0..1); 1.0 for mouse / pressure-less input.
    pub pressure: f64,
    /// Per-point normalized pressure for free-hand strokes (parallel to
    /// `points`); empty for non-stroke shapes.
    pub pressures: Vec<f64>,
    /// Bounding box / endpoints (image pixel coordinates).
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub points: Vec<(f64, f64)>,
    pub text: String,
    pub font_size: f64,
    pub block: u32,
    pub number: u32,
}

impl Shape {
    pub fn new(id: u64, tool: Tool, color: Color, width: f64, fill: bool, x: f64, y: f64) -> Self {
        Shape {
            id,
            tool,
            color,
            width,
            fill,
            pressure: 1.0,
            pressures: Vec::new(),
            x0: x,
            y0: y,
            x1: x,
            y1: y,
            points: Vec::new(),
            text: String::new(),
            font_size: 18.0,
            block: 12,
            number: 0,
        }
    }

    /// Effective stroke width after applying pen pressure (box/line tools).
    /// Free-hand brushes use per-point pressure while rendering instead.
    pub fn stroke_width(&self) -> f64 {
        if self.is_brush() {
            self.width
        } else {
            self.width * pressure_factor(self.pressure)
        }
    }

    /// Pressure of brush point `i` (falls back to the shape pressure).
    pub fn pressure_at(&self, i: usize) -> f64 {
        self.pressures.get(i).copied().unwrap_or(self.pressure)
    }

    /// True when the shape is a free-hand brush stroke: Pen/Marker, or
    /// Mosaic/Blur with the Fill toggle off.
    pub fn is_brush(&self) -> bool {
        self.tool.is_stroke_tool() || (!self.fill && matches!(self.tool, Tool::Mosaic | Tool::Blur))
    }

    /// True when the shape is dragged as a rectangle (Rect/Ellipse, or
    /// Mosaic/Blur/Eraser in rectangle fill mode).
    pub fn is_rect_drag(&self) -> bool {
        matches!(self.tool, Tool::Rect | Tool::Ellipse)
            || (self.fill && matches!(self.tool, Tool::Mosaic | Tool::Blur | Tool::Eraser))
    }

    /// Normalize endpoint order for axis-aligned box tools. Arrow and Line
    /// keep their original direction: swapping one axis independently would
    /// flip the arrow head or turn the segment into the other diagonal.
    pub fn normalize(&mut self) {
        if self.is_rect_drag() {
            if self.x0 > self.x1 {
                std::mem::swap(&mut self.x0, &mut self.x1);
            }
            if self.y0 > self.y1 {
                std::mem::swap(&mut self.y0, &mut self.y1);
            }
        }
    }

    /// Axis-aligned bounding box in image pixels.
    pub fn bbox(&self) -> (f64, f64, f64, f64) {
        match self.tool {
            Tool::Pen | Tool::Marker => {
                if self.points.is_empty() {
                    return (self.x0, self.y0, self.x0, self.y0);
                }
                let (mut minx, mut miny, mut maxx, mut maxy) =
                    (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                for &(x, y) in &self.points {
                    minx = minx.min(x);
                    miny = miny.min(y);
                    maxx = maxx.max(x);
                    maxy = maxy.max(y);
                }
                (minx, miny, maxx, maxy)
            }
            Tool::Mosaic | Tool::Blur if !self.fill => {
                if self.points.is_empty() {
                    return (self.x0, self.y0, self.x0, self.y0);
                }
                let (mut minx, mut miny, mut maxx, mut maxy) =
                    (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                for &(x, y) in &self.points {
                    minx = minx.min(x);
                    miny = miny.min(y);
                    maxx = maxx.max(x);
                    maxy = maxy.max(y);
                }
                let half = self.width / 2.0;
                (minx - half, miny - half, maxx + half, maxy + half)
            }
            Tool::Text => {
                let (w, h) = measure_text(&self.text, self.font_size, false);
                if self.fill {
                    let pad = self.font_size * 0.28;
                    (
                        self.x0 - pad,
                        self.y0 - pad,
                        self.x0 + w + pad,
                        self.y0 + h + pad,
                    )
                } else {
                    (self.x0, self.y0, self.x0 + w, self.y0 + h)
                }
            }
            Tool::Step => {
                let r = self.step_radius();
                (self.x0 - r, self.y0 - r, self.x0 + r, self.y0 + r)
            }
            _ => (
                self.x0.min(self.x1),
                self.y0.min(self.y1),
                self.x0.max(self.x1),
                self.y0.max(self.y1),
            ),
        }
    }

    pub fn step_radius(&self) -> f64 {
        self.font_size * 0.95
    }

    pub fn is_empty(&self) -> bool {
        match self.tool {
            Tool::Pen | Tool::Marker => self.points.len() < 2,
            Tool::Mosaic | Tool::Blur if !self.fill => self.points.len() < 2,
            Tool::Text => self.text.trim().is_empty(),
            Tool::Step => false,
            _ => (self.x1 - self.x0).abs() < 2.0 && (self.y1 - self.y0).abs() < 2.0,
        }
    }

    /// Hit test for the eraser tool, with tolerance in image pixels.
    pub fn hit(&self, x: f64, y: f64, tol: f64) -> bool {
        let (bx0, by0, bx1, by1) = self.bbox();
        if x < bx0 - tol - self.width || x > bx1 + tol + self.width {
            return false;
        }
        if y < by0 - tol - self.width || y > by1 + tol + self.width {
            return false;
        }
        match self.tool {
            Tool::Pen | Tool::Marker => {
                let r = self.width / 2.0 + tol;
                self.points
                    .windows(2)
                    .any(|w| dist_to_segment(x, y, w[0], w[1]) <= r)
                    || self
                        .points
                        .first()
                        .map(|p| (p.0 - x).hypot(p.1 - y) <= r)
                        .unwrap_or(false)
            }
            Tool::Mosaic | Tool::Blur if !self.fill => {
                let r = self.width / 2.0 + tol;
                self.points
                    .windows(2)
                    .any(|w| dist_to_segment(x, y, w[0], w[1]) <= r)
                    || self
                        .points
                        .first()
                        .map(|p| (p.0 - x).hypot(p.1 - y) <= r)
                        .unwrap_or(false)
            }
            Tool::Arrow | Tool::Line => {
                dist_to_segment(x, y, (self.x0, self.y0), (self.x1, self.y1))
                    <= self.width / 2.0 + tol + 4.0
            }
            Tool::Step => (x - self.x0).hypot(y - self.y0) <= self.step_radius() + tol,
            _ => x >= bx0 - tol && x <= bx1 + tol && y >= by0 - tol && y <= by1 + tol,
        }
    }

    /// Whether this shape's bounding box intersects an axis-aligned rectangle
    /// given as `(x, y, w, h)`.
    pub fn intersects_rect(&self, rect: (f64, f64, f64, f64)) -> bool {
        let (bx0, by0, bx1, by1) = self.bbox();
        let (rx0, ry0) = (rect.0.min(rect.0 + rect.2), rect.1.min(rect.1 + rect.3));
        let (rx1, ry1) = (rect.0.max(rect.0 + rect.2), rect.1.max(rect.1 + rect.3));
        bx1 >= rx0 && bx0 <= rx1 && by1 >= ry0 && by0 <= ry1
    }
}

fn dist_to_segment(px: f64, py: f64, a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len2 = dx * dx + dy * dy;
    if len2 <= f64::EPSILON {
        return (px - a.0).hypot(py - a.1);
    }
    let t = (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0);
    let cx = a.0 + t * dx;
    let cy = a.1 + t * dy;
    (px - cx).hypot(py - cy)
}

#[derive(Clone, Debug)]
pub enum Op {
    /// A shape was inserted at `index`.
    Add { index: usize, shape: Shape },
    /// A shape was removed from `index`.
    Remove { index: usize, shape: Shape },
    /// Several shapes were inserted at once (undo of a batch removal).
    AddMany { items: Vec<(usize, Shape)> },
    /// Several shapes were removed at once (clear all / rectangle erase).
    RemoveMany { items: Vec<(usize, Shape)> },
}

impl Op {
    fn inverse(&self) -> Op {
        match self {
            Op::Add { index, shape } => Op::Remove {
                index: *index,
                shape: shape.clone(),
            },
            Op::Remove { index, shape } => Op::Add {
                index: *index,
                shape: shape.clone(),
            },
            Op::AddMany { items } => Op::RemoveMany {
                items: items.clone(),
            },
            Op::RemoveMany { items } => Op::AddMany {
                items: items.clone(),
            },
        }
    }
}

#[derive(Clone, Default)]
pub struct Doc {
    pub shapes: Vec<Shape>,
    pub undo: Vec<Op>,
    pub redo: Vec<Op>,
    next_id: u64,
    pub next_step: u32,
}

impl Doc {
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn push(&mut self, shape: Shape) {
        let index = self.shapes.len();
        self.shapes.push(shape.clone());
        self.undo.push(Op::Add { index, shape });
        self.redo.clear();
    }

    pub fn erase_at(&mut self, x: f64, y: f64, tol: f64) -> bool {
        for i in (0..self.shapes.len()).rev() {
            if self.shapes[i].hit(x, y, tol) {
                let shape = self.shapes.remove(i);
                self.undo.push(Op::Remove { index: i, shape });
                self.redo.clear();
                return true;
            }
        }
        false
    }

    /// Rectangle-fill eraser: remove every annotation whose bounding box
    /// intersects `rect = (x, y, w, h)`, recorded as one undoable step.
    pub fn erase_in_rect(&mut self, rect: (f64, f64, f64, f64)) -> bool {
        let mut items = Vec::new();
        let mut kept = Vec::with_capacity(self.shapes.len());
        for (i, shape) in self.shapes.drain(..).enumerate() {
            if shape.intersects_rect(rect) {
                items.push((i, shape));
            } else {
                kept.push(shape);
            }
        }
        self.shapes = kept;
        if items.is_empty() {
            return false;
        }
        self.undo.push(Op::RemoveMany { items });
        self.redo.clear();
        true
    }

    /// Remove all annotations as a single undoable operation.
    pub fn clear_all(&mut self) -> bool {
        if self.shapes.is_empty() {
            return false;
        }
        let items: Vec<(usize, Shape)> = self.shapes.drain(..).enumerate().collect();
        self.undo.push(Op::RemoveMany { items });
        self.redo.clear();
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Apply an operation in the forward direction.
    fn apply(&mut self, op: &Op) -> bool {
        match op {
            Op::Add { index, shape } => {
                if self.shapes.iter().any(|s| s.id == shape.id) {
                    return true;
                }
                let at = (*index).min(self.shapes.len());
                self.shapes.insert(at, shape.clone());
                true
            }
            Op::Remove { index, shape } => {
                if self.shapes.is_empty() {
                    return false;
                }
                let i = self
                    .shapes
                    .iter()
                    .position(|s| s.id == shape.id)
                    .unwrap_or((*index).min(self.shapes.len() - 1));
                self.shapes.remove(i);
                true
            }
            Op::AddMany { items } => {
                for (index, shape) in items {
                    if self.shapes.iter().any(|s| s.id == shape.id) {
                        continue;
                    }
                    let at = (*index).min(self.shapes.len());
                    self.shapes.insert(at, shape.clone());
                }
                true
            }
            Op::RemoveMany { items } => {
                for (_, shape) in items {
                    if let Some(i) = self.shapes.iter().position(|s| s.id == shape.id) {
                        self.shapes.remove(i);
                    }
                }
                true
            }
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(op) = self.undo.pop() else {
            return false;
        };
        let inv = op.inverse();
        if self.apply(&inv) {
            self.redo.push(op);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        let Some(op) = self.redo.pop() else {
            return false;
        };
        if self.apply(&op) {
            self.undo.push(op);
            true
        } else {
            false
        }
    }
}

/// Cache of generated mosaic/blur tiles keyed by shape id + geometry.
#[derive(Default)]
pub struct RenderCache {
    tiles: HashMap<u64, (TileKey, ImageSurface)>,
}

#[derive(PartialEq)]
struct TileKey {
    kind: u8,
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
    step_x100: i64,
    block: u32,
}

impl RenderCache {
    pub fn clear(&mut self) {
        self.tiles.clear();
    }

    /// Build (or reuse) a downsampled copy of `base` covering `rect`
    /// (`x0,y0,x1,y1` in image pixels). The returned surface is tiny: mosaic
    /// uses nearest-neighbour scaling, blur uses bilinear scaling.
    fn tile(
        &mut self,
        id: u64,
        rect: (f64, f64, f64, f64),
        base: &ImageSurface,
        kind: u8,
        step: f64,
        block: u32,
    ) -> Option<&ImageSurface> {
        let key = TileKey {
            kind,
            x0: rect.0.round() as i64,
            y0: rect.1.round() as i64,
            x1: rect.2.round() as i64,
            y1: rect.3.round() as i64,
            step_x100: (step * 100.0).round() as i64,
            block,
        };
        let need = match self.tiles.get(&id) {
            Some((k, _)) => *k != key,
            None => true,
        };
        if need {
            let w = (key.x1 - key.x0).max(1) as f64;
            let h = (key.y1 - key.y0).max(1) as f64;
            let step = step.max(2.0);
            let cols = ((w / step).ceil() as i32).max(1);
            let rows = ((h / step).ceil() as i32).max(1);
            let small = ImageSurface::create(cairo::Format::ARgb32, cols, rows).ok()?;
            let c = Context::new(&small).ok()?;
            c.scale(cols as f64 / w, rows as f64 / h);
            c.translate(-key.x0 as f64, -key.y0 as f64);
            c.set_source_surface(base, 0.0, 0.0).ok()?;
            c.source().set_filter(Filter::Good);
            c.paint().ok()?;
            drop(c);
            self.tiles.insert(id, (key, small));
        }
        self.tiles.get(&id).map(|(_, s)| s)
    }
}

/// Paint a mosaic/blur tile through a Cairo surface pattern covering `rect`,
/// clipped to the shape's stroke path.
fn paint_brush_tile(
    ctx: &Context,
    shape: &Shape,
    base: &ImageSurface,
    cache: &mut RenderCache,
    kind: u8,
) {
    if shape.points.is_empty() {
        return;
    }
    let (bx0, by0, bx1, by1) = shape.bbox();
    let x0 = bx0.floor();
    let y0 = by0.floor();
    let x1 = bx1.ceil().max(x0 + 1.0);
    let y1 = by1.ceil().max(y0 + 1.0);
    let w = x1 - x0;
    let h = y1 - y0;
    let block = shape.block;
    let step = if kind == 0 {
        block.max(2) as f64
    } else {
        (w.max(h) / 24.0).clamp(8.0, 24.0)
    };
    let Some(tile) = cache.tile(shape.id, (x0, y0, x1, y1), base, kind, step, block) else {
        return;
    };
    let cols = tile.width() as f64;
    let rows = tile.height() as f64;
    let mut pattern = cairo::SurfacePattern::create(tile);
    pattern.set_filter(if kind == 0 {
        Filter::Nearest
    } else {
        Filter::Good
    });
    pattern.set_extend(cairo::Extend::Pad);
    pattern.set_matrix(cairo::Matrix::new(
        cols / w,
        0.0,
        0.0,
        rows / h,
        -x0 * cols / w,
        -y0 * rows / h,
    ));
    ctx.set_source(&pattern).ok();
    ctx.set_line_width(shape.width);
    ctx.set_line_cap(cairo::LineCap::Round);
    ctx.set_line_join(cairo::LineJoin::Round);
    if shape.points.len() == 1 {
        let (px, py) = shape.points[0];
        ctx.arc(
            px,
            py,
            (shape.width / 2.0).max(1.0),
            0.0,
            std::f64::consts::TAU,
        );
        ctx.fill().ok();
    } else {
        smooth_path(ctx, &shape.points);
        ctx.stroke().ok();
    }
}

/// Draw a single shape. `base` is the frozen screenshot in image coordinates;
/// `ctx` must be in image coordinate space.
pub fn draw_shape(ctx: &Context, shape: &Shape, base: &ImageSurface, cache: &mut RenderCache) {
    let c = shape.color;
    ctx.save();
    ctx.set_line_join(cairo::LineJoin::Round);
    ctx.set_line_cap(cairo::LineCap::Round);
    match shape.tool {
        Tool::Rect => {
            let (x, y, w, h) = norm_rect(shape);
            rounded_rect_path(ctx, x, y, w, h, (shape.width * 0.6).min(10.0));
            if shape.fill {
                // Fill uses the same RGBA color (including alpha) as the stroke.
                ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
                ctx.fill_preserve().ok();
            }
            ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
            ctx.set_line_width(shape.stroke_width());
            ctx.stroke().ok();
        }
        Tool::Ellipse => {
            let (x, y, w, h) = norm_rect(shape);
            ctx.save();
            ctx.translate(x + w / 2.0, y + h / 2.0);
            ctx.scale((w / 2.0).max(0.01), (h / 2.0).max(0.01));
            ctx.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
            ctx.restore();
            if shape.fill {
                // Fill uses the same RGBA color (including alpha) as the stroke.
                ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
                ctx.fill_preserve().ok();
            }
            ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
            ctx.set_line_width(shape.stroke_width());
            ctx.stroke().ok();
        }
        Tool::Arrow => draw_arrow(ctx, shape),
        Tool::Line => {
            ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
            ctx.set_line_width(shape.stroke_width());
            ctx.move_to(shape.x0, shape.y0);
            ctx.line_to(shape.x1, shape.y1);
            ctx.stroke().ok();
        }
        Tool::Pen => {
            if shape.points.len() >= 2 {
                ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
                stroke_pressured(ctx, shape, 1.0);
            }
        }
        Tool::Marker => {
            if shape.points.len() >= 2 {
                ctx.set_operator(Operator::Multiply);
                // Highlighter keeps its translucent look while respecting
                // the RGBA color's alpha.
                ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64 * 0.45);
                stroke_pressured(ctx, shape, 4.0);
            }
        }
        Tool::Mosaic | Tool::Blur => {
            let kind = if shape.tool == Tool::Mosaic { 0 } else { 1 };
            if !shape.fill {
                // Brush mode: mosaic / blur follows the drag as a thick stroke.
                paint_brush_tile(ctx, shape, base, cache, kind);
            } else {
                let (x, y, w, h) = norm_rect(shape);
                if w < 1.0 || h < 1.0 {
                    ctx.restore();
                    return;
                }
                let block = shape.block;
                let step = if kind == 0 {
                    block.max(2) as f64
                } else {
                    (w.max(h) / 24.0).clamp(8.0, 24.0)
                };
                if let Some(tile) =
                    cache.tile(shape.id, (x, y, x + w, y + h), base, kind, step, block)
                {
                    let cols = tile.width() as f64;
                    let rows = tile.height() as f64;
                    ctx.save();
                    ctx.rectangle(x, y, w, h);
                    ctx.clip();
                    ctx.translate(x, y);
                    ctx.scale(w / cols, h / rows);
                    ctx.set_source_surface(tile, 0.0, 0.0).ok();
                    ctx.source().set_filter(if kind == 0 {
                        Filter::Nearest
                    } else {
                        Filter::Good
                    });
                    ctx.paint().ok();
                    ctx.restore();
                }
            }
        }
        Tool::Text => {
            if !shape.text.is_empty() {
                draw_text_shape(
                    ctx,
                    &shape.text,
                    shape.x0,
                    shape.y0,
                    shape.font_size,
                    shape.color,
                    shape.fill,
                );
            }
        }
        Tool::Step => {
            let r = shape.step_radius();
            ctx.arc(shape.x0, shape.y0, r, 0.0, std::f64::consts::TAU);
            ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
            ctx.fill().ok();
            let label = shape.number.to_string();
            let (tw, th) = measure_text(&label, shape.font_size * 1.15, true);
            crate::text::draw_text(
                ctx,
                &label,
                shape.x0 - tw / 2.0,
                shape.y0 - th / 2.0,
                shape.font_size * 1.15,
                [1.0, 1.0, 1.0, 1.0],
                true,
            );
        }
        Tool::Eraser => {
            if shape.fill {
                // Rectangle eraser preview: dashed red outline (+ faint tint)
                // over the region that will be removed on release.
                let (x, y, w, h) = norm_rect(shape);
                rounded_rect_path(ctx, x, y, w, h, 2.0);
                ctx.set_source_rgba(1.0, 0.32, 0.28, 0.10);
                ctx.fill_preserve().ok();
                ctx.set_source_rgba(1.0, 0.36, 0.32, 0.95);
                ctx.set_line_width(1.6);
                ctx.set_dash(&[6.0, 4.0], 0.0);
                ctx.stroke().ok();
                ctx.set_dash(&[], 0.0);
            }
        }
    }
    ctx.restore();
}

/// Size of a text shape's glyph run plus background padding when `fill` is on.
pub fn text_shape_size(text: &str, font_size: f64, fill: bool) -> (f64, f64) {
    let (w, h) = measure_text(text, font_size, false);
    if fill {
        let pad = font_size * 0.28;
        (w + pad * 2.0, h + pad * 2.0)
    } else {
        (w, h)
    }
}

/// Text colour with enough contrast against the background colour `bg`.
pub fn text_fg(bg: Color, fill: bool) -> Color {
    if !fill {
        return bg;
    }
    let lum = 0.299 * bg[0] + 0.587 * bg[1] + 0.114 * bg[2];
    if lum > 0.58 {
        [0.07, 0.08, 0.10, 1.0]
    } else {
        [0.97, 0.98, 1.0, 1.0]
    }
}

/// Draw annotation text, optionally with a rounded background filled in the
/// current annotation colour (Snipaste text background fill). The glyph origin
/// stays at `(x, y)`; the background extends `pad` around the glyph box.
pub fn draw_text_shape(
    ctx: &Context,
    text: &str,
    x: f64,
    y: f64,
    font_size: f64,
    color: Color,
    fill: bool,
) -> (f64, f64) {
    let (tw, th) = measure_text(text, font_size, false);
    if fill {
        let pad = font_size * 0.28;
        rounded_rect_path(
            ctx,
            x - pad,
            y - pad,
            tw + pad * 2.0,
            th + pad * 2.0,
            (font_size * 0.22).min(10.0),
        );
        ctx.set_source_rgba(
            color[0] as f64,
            color[1] as f64,
            color[2] as f64,
            color[3] as f64,
        );
        ctx.fill().ok();
        let fg = text_fg(color, true);
        crate::text::draw_text(ctx, text, x, y, font_size, fg, false);
    } else {
        crate::text::draw_text(ctx, text, x, y, font_size, color, false);
    }
    (tw, th)
}

/// Apply the Shift-drag constraint to an in-progress two-point annotation:
/// rectangles / ellipses / mosaic / blur become squares / circles, and
/// straight lines / arrows snap to 45-degree increments.
pub fn constrain_drag(shape: &mut Shape, shift: bool) {
    if !shift {
        return;
    }
    let dx = shape.x1 - shape.x0;
    let dy = shape.y1 - shape.y0;
    match shape.tool {
        Tool::Rect | Tool::Ellipse => {
            let side = dx.abs().max(dy.abs());
            let sx = if dx < 0.0 { -1.0 } else { 1.0 };
            let sy = if dy < 0.0 { -1.0 } else { 1.0 };
            shape.x1 = shape.x0 + sx * side;
            shape.y1 = shape.y0 + sy * side;
        }
        Tool::Mosaic | Tool::Blur | Tool::Eraser if shape.fill => {
            let side = dx.abs().max(dy.abs());
            let sx = if dx < 0.0 { -1.0 } else { 1.0 };
            let sy = if dy < 0.0 { -1.0 } else { 1.0 };
            shape.x1 = shape.x0 + sx * side;
            shape.y1 = shape.y0 + sy * side;
        }
        Tool::Line | Tool::Arrow => {
            let len = dx.hypot(dy);
            if len <= f64::EPSILON {
                return;
            }
            let step = std::f64::consts::FRAC_PI_4;
            let ang = (dy.atan2(dx) / step).round() * step;
            shape.x1 = shape.x0 + ang.cos() * len;
            shape.y1 = shape.y0 + ang.sin() * len;
        }
        _ => {}
    }
}

fn norm_rect(shape: &Shape) -> (f64, f64, f64, f64) {
    let x = shape.x0.min(shape.x1);
    let y = shape.y0.min(shape.y1);
    let w = (shape.x1 - shape.x0).abs();
    let h = (shape.y1 - shape.y0).abs();
    (x, y, w, h)
}

fn draw_arrow(ctx: &Context, shape: &Shape) {
    let c = shape.color;
    let (x0, y0, x1, y1) = (shape.x0, shape.y0, shape.x1, shape.y1);
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = dx.hypot(dy);
    if len < 1.0 {
        return;
    }
    let angle = dy.atan2(dx);
    let sw = shape.stroke_width();
    let head = (sw * 4.5).max(14.0).min(len * 0.75);
    let half = head * 0.48;
    // Shaft ends inside the head.
    let sx = x1 - angle.cos() * head * 0.72;
    let sy = y1 - angle.sin() * head * 0.72;
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.set_line_width(sw);
    ctx.move_to(x0, y0);
    ctx.line_to(sx, sy);
    ctx.stroke().ok();
    // Head as a filled triangle.
    let bx = x1 - angle.cos() * head;
    let by = y1 - angle.sin() * head;
    let px = -angle.sin();
    let py = angle.cos();
    ctx.move_to(x1, y1);
    ctx.line_to(bx + px * half, by + py * half);
    ctx.line_to(bx - px * half, by - py * half);
    ctx.close_path();
    ctx.fill().ok();
}

/// Stroke a free-hand path, tapering each segment by the pen pressure at its
/// points when the stroke carries real pressure data. Falls back to the
/// constant-width smooth path for mouse input.
fn stroke_pressured(ctx: &Context, shape: &Shape, width_scale: f64) {
    let pts = &shape.points;
    let base = shape.width * width_scale;
    if shape.pressures.len() != pts.len() || shape.pressures.iter().all(|p| (*p - 1.0).abs() < 1e-3) {
        ctx.set_line_width(base);
        smooth_path(ctx, pts);
        ctx.stroke().ok();
        return;
    }
    ctx.set_line_cap(cairo::LineCap::Round);
    ctx.set_line_join(cairo::LineJoin::Round);
    let width_at = |i: usize| (base * pressure_factor(shape.pressure_at(i))).max(0.6);
    for i in 0..pts.len() - 1 {
        let w = (width_at(i) + width_at(i + 1)) * 0.5;
        ctx.set_line_width(w);
        ctx.move_to(pts[i].0, pts[i].1);
        ctx.line_to(pts[i + 1].0, pts[i + 1].1);
        ctx.stroke().ok();
    }
    // Round joints / end caps filled at each point's own pressure width.
    for (i, &(x, y)) in pts.iter().enumerate() {
        let r = width_at(i) * 0.5;
        ctx.arc(x, y, r, 0.0, std::f64::consts::TAU);
        ctx.fill().ok();
    }
}

fn smooth_path(ctx: &Context, pts: &[(f64, f64)]) {
    ctx.move_to(pts[0].0, pts[0].1);
    if pts.len() == 2 {
        ctx.line_to(pts[1].0, pts[1].1);
        return;
    }
    for i in 1..pts.len() - 1 {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[i + 1];
        let mx = (x0 + x1) / 2.0;
        let my = (y0 + y1) / 2.0;
        ctx.curve_to(x0, y0, x0, y0, mx, my);
    }
    let last = pts[pts.len() - 1];
    ctx.line_to(last.0, last.1);
}

/// Render the selected region of the frozen screenshot plus all annotations
/// into a new RGBA frame. `region` is `(x, y, w, h)` in image pixels.
pub fn render_region(
    base: &ImageSurface,
    shapes: &[Shape],
    region: (f64, f64, f64, f64),
) -> anyhow::Result<Frame> {
    let (rx, ry, rw, rh) = region;
    let w = rw.round().max(1.0) as i32;
    let h = rh.round().max(1.0) as i32;
    let surface = ImageSurface::create(cairo::Format::ARgb32, w, h)?;
    {
        let ctx = Context::new(&surface)?;
        // Clip to region and draw base.
        ctx.rectangle(0.0, 0.0, w as f64, h as f64);
        ctx.clip();
        ctx.translate(-rx, -ry);
        ctx.set_source_surface(base, 0.0, 0.0)?;
        ctx.source().set_filter(Filter::Nearest);
        ctx.paint()?;
        let mut cache = RenderCache::default();
        for s in shapes {
            draw_shape(&ctx, s, base, &mut cache);
        }
    }
    let mut surface = surface;
    Frame::from_cairo(&mut surface)
}

/// Render a full frame with annotations (used for pins of the whole screen).
pub fn render_full(base: &ImageSurface, shapes: &[Shape]) -> anyhow::Result<Frame> {
    let region = (0.0, 0.0, base.width() as f64, base.height() as f64);
    render_region(base, shapes, region)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_roundtrip() {
        let mut doc = Doc::default();
        let id = doc.new_id();
        let mut s = Shape::new(id, Tool::Rect, [1.0, 0.0, 0.0, 1.0], 4.0, false, 10.0, 10.0);
        s.x1 = 50.0;
        s.y1 = 40.0;
        doc.push(s);
        assert_eq!(doc.shapes.len(), 1);
        assert!(doc.undo());
        assert_eq!(doc.shapes.len(), 0);
        assert!(doc.redo());
        assert_eq!(doc.shapes.len(), 1);
        assert_eq!(doc.shapes[0].id, id);
        // erase + undo
        assert!(doc.erase_at(12.0, 12.0, 4.0));
        assert_eq!(doc.shapes.len(), 0);
        assert!(doc.undo());
        assert_eq!(doc.shapes.len(), 1);
        assert!(doc.undo());
        assert_eq!(doc.shapes.len(), 0);
    }

    #[test]
    fn render_region_smoke() {
        let frame = Frame::new(100, 80, vec![80; 100 * 80 * 4]).unwrap();
        let base = frame.to_cairo().unwrap();
        let mut doc = Doc::default();
        let id = doc.new_id();
        let mut s = Shape::new(id, Tool::Rect, [1.0, 0.0, 0.0, 1.0], 3.0, false, 10.0, 10.0);
        s.x1 = 60.0;
        s.y1 = 50.0;
        doc.push(s);
        let id2 = doc.new_id();
        let mut m = Shape::new(id2, Tool::Mosaic, [0.0; 4], 1.0, false, 20.0, 20.0);
        m.x1 = 70.0;
        m.y1 = 60.0;
        m.block = 8;
        doc.push(m);
        let out = render_region(&base, &doc.shapes, (5.0, 5.0, 80.0, 70.0)).unwrap();
        assert_eq!((out.width, out.height), (80, 70));
    }

    #[test]
    fn filled_shapes_blend_color() {
        let px = [200u8, 200, 200, 255];
        let raw: Vec<u8> = px.iter().copied().cycle().take(100 * 80 * 4).collect();
        let frame = Frame::new(100, 80, raw).unwrap();
        let base = frame.to_cairo().unwrap();
        let mut doc = Doc::default();
        let id = doc.new_id();
        let mut r = Shape::new(id, Tool::Rect, [1.0, 0.0, 0.0, 1.0], 2.0, true, 10.0, 10.0);
        r.x1 = 60.0;
        r.y1 = 50.0;
        doc.push(r);
        let id2 = doc.new_id();
        let mut e = Shape::new(
            id2,
            Tool::Ellipse,
            [0.0, 0.0, 1.0, 1.0],
            2.0,
            true,
            10.0,
            55.0,
        );
        e.x1 = 50.0;
        e.y1 = 78.0;
        doc.push(e);
        let out = render_region(&base, &doc.shapes, (0.0, 0.0, 100.0, 80.0)).unwrap();
        let inside = out.pixel(30, 30);
        assert!(
            inside[0] > 250 && inside[1] < 10 && inside[2] < 10,
            "opaque rect fill should be solid red: {inside:?}"
        );
        let e_inside = out.pixel(30, 66);
        assert!(
            e_inside[2] > 250 && e_inside[0] < 10,
            "opaque ellipse fill should be solid blue: {e_inside:?}"
        );
        let outside = out.pixel(80, 70);
        assert_eq!(&outside[..3], &[200, 200, 200]);
        // A non-filled rect must not blend the interior.
        let mut plain = Shape::new(1, Tool::Rect, [1.0, 0.0, 0.0, 1.0], 2.0, false, 10.0, 10.0);
        plain.x1 = 60.0;
        plain.y1 = 50.0;
        let out2 = render_region(&base, &[plain], (0.0, 0.0, 100.0, 80.0)).unwrap();
        let p = out2.pixel(30, 30);
        assert_eq!(&p[..3], &[200, 200, 200]);
    }

    #[test]
    fn filled_shapes_respect_rgba_alpha() {
        let px = [200u8, 200, 200, 255];
        let raw: Vec<u8> = px.iter().copied().cycle().take(100 * 80 * 4).collect();
        let frame = Frame::new(100, 80, raw).unwrap();
        let base = frame.to_cairo().unwrap();
        // Half-transparent red fill: interior must blend at 50%, same as the
        // border color's alpha instead of a fixed 0.4.
        let mut r = Shape::new(1, Tool::Rect, [1.0, 0.0, 0.0, 0.5], 2.0, true, 10.0, 10.0);
        r.x1 = 60.0;
        r.y1 = 50.0;
        let out = render_region(&base, &[r.clone()], (0.0, 0.0, 100.0, 80.0)).unwrap();
        let inside = out.pixel(30, 30);
        // Red: 0.5*255 + 0.5*200 = 227.5 -> 227/228; G/B: 0.5*200 = 100.
        assert!((227..=228).contains(&inside[0]), "inside={inside:?}");
        assert!((99..=100).contains(&inside[1]), "inside={inside:?}");
        assert!((99..=100).contains(&inside[2]), "inside={inside:?}");
        // Ellipse gets the same alpha behaviour.
        let mut e = Shape::new(
            2,
            Tool::Ellipse,
            [1.0, 0.0, 0.0, 0.5],
            2.0,
            true,
            10.0,
            55.0,
        );
        e.x1 = 50.0;
        e.y1 = 78.0;
        let out = render_region(&base, &[e], (0.0, 0.0, 100.0, 80.0)).unwrap();
        let p = out.pixel(30, 66);
        assert!((227..=228).contains(&p[0]), "ellipse inside={p:?}");
        assert!((99..=100).contains(&p[1]), "ellipse inside={p:?}");
        assert!((99..=100).contains(&p[2]), "ellipse inside={p:?}");
        // Fully transparent stays untouched.
        let mut t = Shape::new(3, Tool::Rect, [1.0, 0.0, 0.0, 0.0], 2.0, true, 10.0, 10.0);
        t.x1 = 60.0;
        t.y1 = 50.0;
        let out = render_region(&base, &[t], (0.0, 0.0, 100.0, 80.0)).unwrap();
        let p = out.pixel(30, 30);
        assert_eq!(&p[..3], &[200, 200, 200]);
    }

    #[test]
    fn shift_drag_constraints() {
        // Ellipse -> circle (following the drag direction).
        let mut e = Shape::new(1, Tool::Ellipse, [1.0; 4], 4.0, false, 100.0, 100.0);
        e.x1 = 160.0;
        e.y1 = 120.0;
        constrain_drag(&mut e, true);
        assert_eq!((e.x1, e.y1), (160.0, 160.0));
        // Rect -> square, dragging up-left.
        let mut r = Shape::new(2, Tool::Rect, [1.0; 4], 4.0, false, 100.0, 100.0);
        r.x1 = 40.0;
        r.y1 = 130.0;
        constrain_drag(&mut r, true);
        assert_eq!((r.x1, r.y1), (40.0, 160.0));
        // Shift off keeps raw endpoints.
        let mut raw = Shape::new(3, Tool::Rect, [1.0; 4], 4.0, false, 100.0, 100.0);
        raw.x1 = 160.0;
        raw.y1 = 120.0;
        constrain_drag(&mut raw, false);
        assert_eq!((raw.x1, raw.y1), (160.0, 120.0));
        // Line / arrow snap to 45-degree increments.
        let mut a = Shape::new(4, Tool::Arrow, [1.0; 4], 4.0, false, 0.0, 0.0);
        a.x1 = 100.0;
        a.y1 = 20.0;
        constrain_drag(&mut a, true);
        assert!(a.y1.abs() < 1e-9 && a.x1 > 100.0);
        let mut d = Shape::new(5, Tool::Line, [1.0; 4], 4.0, false, 0.0, 0.0);
        d.x1 = 80.0;
        d.y1 = 50.0;
        constrain_drag(&mut d, true);
        assert!((d.x1 - d.y1).abs() < 1e-6 && d.x1 > 0.0 && d.y1 > 0.0);
        assert!((d.x1.hypot(d.y1) - (80.0_f64.hypot(50.0))).abs() < 1e-6);
    }
}

#[cfg(test)]
mod visual_test {
    use super::*;

    #[test]
    fn render_shapes_visual() {
        let mut base = ImageSurface::create(cairo::Format::ARgb32, 800, 500).unwrap();
        {
            let c = Context::new(&base).unwrap();
            c.set_source_rgb(0.15, 0.18, 0.25);
            c.paint().unwrap();
            c.set_source_rgb(0.3, 0.35, 0.45);
            for i in 0..20 {
                c.rectangle(i as f64 * 40.0, 0.0, 20.0, 500.0);
                c.fill().unwrap();
            }
        }
        let mut shapes = Vec::new();
        let mk = |id, tool, x0, y0, x1, y1, w| {
            let mut s = Shape::new(id, tool, [1.0, 0.23, 0.19, 1.0], w, false, x0, y0);
            s.x1 = x1;
            s.y1 = y1;
            s
        };
        shapes.push(mk(1, Tool::Rect, 50.0, 50.0, 200.0, 150.0, 4.0));
        shapes.push(mk(2, Tool::Ellipse, 250.0, 50.0, 400.0, 150.0, 4.0));
        shapes.push(mk(3, Tool::Arrow, 450.0, 150.0, 650.0, 50.0, 4.0));
        shapes.push(mk(4, Tool::Line, 50.0, 200.0, 250.0, 200.0, 6.0));
        shapes.push(mk(5, Tool::Mosaic, 300.0, 200.0, 450.0, 300.0, 4.0));
        shapes.push(mk(6, Tool::Blur, 480.0, 200.0, 650.0, 300.0, 4.0));
        let mut pen = Shape::new(
            7,
            Tool::Pen,
            [0.0, 0.478, 1.0, 1.0],
            5.0,
            false,
            50.0,
            350.0,
        );
        for i in 0..40 {
            pen.points
                .push((50.0 + i as f64 * 6.0, 350.0 + (i as f64 * 0.4).sin() * 30.0));
        }
        shapes.push(pen);
        let mut step = Shape::new(
            8,
            Tool::Step,
            [0.2, 0.78, 0.35, 1.0],
            4.0,
            false,
            400.0,
            380.0,
        );
        step.font_size = 24.0;
        step.number = 1;
        shapes.push(step);
        let mut txt = Shape::new(
            9,
            Tool::Text,
            [1.0, 0.8, 0.0, 1.0],
            4.0,
            false,
            480.0,
            360.0,
        );
        txt.text = "测试文字 Test".into();
        txt.font_size = 28.0;
        shapes.push(txt);

        let f = render_region(&base, &shapes, (0.0, 0.0, 800.0, 500.0)).unwrap();
        f.save(
            std::path::Path::new("/tmp/opencode/annot_test.png"),
            "png",
            100,
        )
        .unwrap();
        drop(base);
    }
}

#[cfg(test)]
mod pressure_tests {
    use super::*;

    #[test]
    fn pressure_factor_preserves_mouse_width_at_one() {
        assert!((pressure_factor(1.0) - 1.0).abs() < 1e-9);
        assert!(pressure_factor(0.0) < pressure_factor(0.5));
        assert!(pressure_factor(0.5) < pressure_factor(1.0));
        assert!(pressure_factor(0.0) >= 0.2);
    }

    #[test]
    fn box_shape_stroke_width_tracks_pressure() {
        let mut rect = Shape::new(1, Tool::Rect, [1.0; 4], 10.0, false, 0.0, 0.0);
        assert!((rect.stroke_width() - 10.0).abs() < 1e-9);
        rect.pressure = 0.5;
        assert!(rect.stroke_width() < 10.0);
        assert!(rect.stroke_width() > 0.0);
        let brush = Shape::new(2, Tool::Pen, [1.0; 4], 6.0, false, 0.0, 0.0);
        assert!((brush.stroke_width() - 6.0).abs() < 1e-9);
    }

    #[test]
    fn pressure_stroke_renders_without_error() {
        let base = Frame::new(80, 80, vec![0u8; 80 * 80 * 4]).unwrap();
        let base_surface = base.to_cairo().unwrap();
        let canvas = ImageSurface::create(cairo::Format::ARgb32, 80, 80).unwrap();
        let ctx = Context::new(&canvas).unwrap();
        let mut shape = Shape::new(1, Tool::Pen, [1.0, 0.0, 0.0, 1.0], 8.0, false, 5.0, 5.0);
        shape.points = vec![(5.0, 5.0), (20.0, 15.0), (40.0, 30.0), (60.0, 50.0)];
        shape.pressures = vec![0.2, 0.5, 0.8, 1.0];
        let mut cache = RenderCache::default();
        draw_shape(&ctx, &shape, &base_surface, &mut cache);
    }
}

#[cfg(test)]
mod pressure_render_tests {
    use super::*;

    #[test]
    fn pressurized_pen_stroke_is_thinner_at_low_pressure() {
        let base = Frame::new(120, 60, vec![0u8; 120 * 60 * 4]).unwrap();
        let base_surface = base.to_cairo().unwrap();
        let mut canvas = ImageSurface::create(cairo::Format::ARgb32, 120, 60).unwrap();
        {
            let ctx = Context::new(&canvas).unwrap();
            let mut shape = Shape::new(1, Tool::Pen, [1.0, 0.0, 0.0, 1.0], 12.0, false, 10.0, 30.0);
            shape.points = vec![(10.0, 30.0), (60.0, 30.0), (110.0, 30.0)];
            shape.pressures = vec![0.1, 0.1, 1.0];
            let mut cache = RenderCache::default();
            draw_shape(&ctx, &shape, &base_surface, &mut cache);
        }
        canvas.flush();
        let data = canvas.data().unwrap().to_vec();
        let stride = canvas.stride() as usize;
        let alpha_at = |x: usize, y: usize| data[y * stride + x * 4 + 3];
        let count_col = |x: usize| (0..60).filter(|&y| alpha_at(x, y) > 200).count();
        // Near the low-pressure start the stroke is visibly thinner than near
        // the full-pressure end.
        let start = count_col(12);
        let mid = count_col(55);
        let end = count_col(108);
        assert!(start < end, "start {start} should be thinner than end {end}");
        assert!(mid < end, "mid {mid} should be thinner than end {end}");
    }
}
