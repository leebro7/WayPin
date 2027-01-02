//! Custom-drawn UI primitives: toolbar, buttons, icons, panels. Everything is
//! rendered with Cairo so the app has a consistent look on any compositor and
//! needs no toolkit.

use crate::annotate::{Color, Tool};
use crate::text::{draw_text, draw_text_centered, rounded_rect_path};
use cairo::{Context, LineCap, LineJoin};

/// Fixed palette colors. The last two toolbar slots are dynamic: index
/// [`TEMP_SLOT`] shows the last picked temporary color, and index
/// [`WHEEL_SLOT`] is the color-wheel button that samples a color on screen.
pub const PALETTE: [(&str, Color); 6] = [
    ("红", [1.0, 0.231, 0.188, 1.0]),
    ("橙", [1.0, 0.584, 0.0, 1.0]),
    ("黄", [1.0, 0.8, 0.0, 1.0]),
    ("绿", [0.204, 0.78, 0.349, 1.0]),
    ("蓝", [0.0, 0.478, 1.0, 1.0]),
    ("紫", [0.686, 0.322, 0.871, 1.0]),
];

pub const TEMP_SLOT: usize = 6;
pub const WHEEL_SLOT: usize = 7;
pub const PALETTE_SLOTS: usize = 8;
/// Color shown in the temporary slot before anything has been picked.
pub const TEMP_DEFAULT: Color = [1.0, 1.0, 1.0, 1.0];

pub fn color_from_rgba8(p: [u8; 4]) -> Color {
    [
        p[0] as f32 / 255.0,
        p[1] as f32 / 255.0,
        p[2] as f32 / 255.0,
        p[3] as f32 / 255.0,
    ]
}

/// Format a color as `#RRGGBB`, or `#RRGGBBAA` when it is not fully opaque.
pub fn color_to_hex(c: Color) -> String {
    let r = (c[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = (c[3].clamp(0.0, 1.0) * 255.0).round() as u8;
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

/// Format a color as CSS `rgba(r, g, b, a)`, with alpha in `0..=1`.
pub fn color_to_rgba(c: Color) -> String {
    let r = (c[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = (c[3].clamp(0.0, 1.0) * 255.0).round() as u8;
    let alpha = if a == 255 {
        "1".to_string()
    } else {
        let s = format!("{:.3}", a as f64 / 255.0);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    format!("rgba({r}, {g}, {b}, {alpha})")
}

/// Format a color as CSS `rgb(r, g, b)` (alpha omitted).
pub fn color_to_rgb(c: Color) -> String {
    let r = (c[0].clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c[1].clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c[2].clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("rgb({r}, {g}, {b})")
}

/// Text copied for a picked color: one line with hex, one line with CSS rgba.
pub fn color_copy_text(c: Color) -> String {
    format!("{}\n{}", color_to_hex(c), color_to_rgba(c))
}

/// Same as [`color_copy_text`] for an RGBA8 pixel from the screenshot.
pub fn pixel_copy_text(p: [u8; 4]) -> String {
    color_copy_text(color_from_rgba8(p))
}

/// Resolve a palette slot to an RGB color. The wheel slot has no color of its
/// own; callers must intercept it before drawing with it.
pub fn slot_color(idx: usize, temp: Color) -> Color {
    match idx {
        TEMP_SLOT | WHEEL_SLOT => temp,
        _ => PALETTE[idx.min(PALETTE.len() - 1)].1,
    }
}

/// Index of a fixed palette color matching `hex`, if any. Opaque `#RRGGBBFF`
/// matches the same fixed color as `#RRGGBB`.
pub fn color_index(hex: &str) -> Option<usize> {
    let raw = hex.trim().trim_start_matches('#').to_ascii_uppercase();
    let want = if raw.len() == 8 && raw.ends_with("FF") {
        &raw[..6]
    } else {
        raw.as_str()
    };
    PALETTE.iter().position(|(_, c)| {
        color_to_hex(*c)
            .trim_start_matches('#')
            .eq_ignore_ascii_case(want)
    })
}

fn palette_slot_label(idx: usize, temp: Color) -> String {
    match idx {
        TEMP_SLOT => format!("临时颜色 {} (Ctrl+7)", color_to_hex(temp)),
        WHEEL_SLOT => "色盘 · 从屏幕取色 (Ctrl+8)".into(),
        _ => format!(
            "{} (Ctrl+{})",
            PALETTE[idx.min(PALETTE.len() - 1)].0,
            idx + 1
        ),
    }
}

/// Context-sensitive label for the Fill (`G`) button. The Fill toggle means
/// outline fill for Rect/Ellipse, rectangle mode for Mosaic/Blur/Eraser, a
/// background behind Text, and is inert for the other tools.
pub fn fill_tooltip(tool: Tool, fill: bool) -> String {
    let what = match tool {
        Tool::Rect | Tool::Ellipse => "填充",
        Tool::Mosaic | Tool::Blur | Tool::Eraser => "矩形填充模式",
        Tool::Text => "文字背景填充",
        _ => "填充",
    };
    if fill {
        format!("{what}：开 (G)")
    } else {
        format!("{what} (G)")
    }
}

pub const ALL_TOOLS: [Tool; 11] = [
    Tool::Rect,
    Tool::Ellipse,
    Tool::Arrow,
    Tool::Line,
    Tool::Pen,
    Tool::Marker,
    Tool::Mosaic,
    Tool::Blur,
    Tool::Text,
    Tool::Step,
    Tool::Eraser,
];

pub fn tool_hotkey(t: Tool) -> &'static str {
    match t {
        Tool::Rect => "R",
        Tool::Ellipse => "O",
        Tool::Arrow => "A",
        Tool::Line => "L",
        Tool::Pen => "P",
        Tool::Marker => "H",
        Tool::Mosaic => "M",
        Tool::Blur => "U",
        Tool::Text => "T",
        Tool::Step => "N",
        Tool::Eraser => "X",
    }
}

pub fn tool_tip(t: Tool) -> &'static str {
    match t {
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Item {
    /// Mouse/select mode: dragging re-selects the capture region instead of
    /// drawing an annotation (shown only on the screenshot overlay toolbar).
    Pointer,
    Tool(Tool),
    Undo,
    Redo,
    Color(usize),
    WidthMinus,
    WidthPlus,
    Pin,
    Copy,
    Upload,
    Redact,
    Ocr,
    Save,
    Fill,
    RecordGif,
    Cancel,
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub item: Item,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub const TOOLBAR_H: f64 = 46.0;
const BTN: f64 = 36.0;
const SW: f64 = 24.0;
const GAP: f64 = 10.0;
const PAD: f64 = 8.0;

/// Compute toolbar layout in local coordinates (origin = toolbar top-left).
/// `show_gif` adds the screenshot-overlay "record selection as GIF" button
/// (pin edit toolbars omit it).
pub fn toolbar_hits(toolbar_w: f64, show_gif: bool) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut x = PAD;
    let y = 5.0;
    if show_gif {
        // Mouse/select mode button (screenshot overlay only).
        hits.push(Hit {
            item: Item::Pointer,
            x,
            y,
            w: BTN,
            h: BTN,
        });
        x += BTN;
    }
    for t in ALL_TOOLS {
        hits.push(Hit {
            item: Item::Tool(t),
            x,
            y,
            w: BTN,
            h: BTN,
        });
        x += BTN;
    }
    x += GAP - 4.0;
    // Fill toggle (rect/ellipse).
    hits.push(Hit {
        item: Item::Fill,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    x += GAP - 4.0;
    // width - / width +
    hits.push(Hit {
        item: Item::WidthMinus,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    hits.push(Hit {
        item: Item::WidthPlus,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    x += GAP - 4.0;
    hits.push(Hit {
        item: Item::Undo,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    hits.push(Hit {
        item: Item::Redo,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += GAP;
    let sw_total = PALETTE_SLOTS as f64 * SW + (PALETTE_SLOTS - 1) as f64 * 2.0;
    for i in 0..PALETTE_SLOTS {
        hits.push(Hit {
            item: Item::Color(i),
            x: x + i as f64 * (SW + 2.0),
            y: (TOOLBAR_H - SW) / 2.0,
            w: SW,
            h: SW,
        });
    }
    x += sw_total + GAP;
    if show_gif {
        hits.push(Hit {
            item: Item::RecordGif,
            x,
            y,
            w: BTN,
            h: BTN,
        });
        x += BTN;
    }
    hits.push(Hit {
        item: Item::Pin,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    hits.push(Hit {
        item: Item::Copy,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    hits.push(Hit {
        item: Item::Upload,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    hits.push(Hit {
        item: Item::Ocr,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    hits.push(Hit {
        item: Item::Save,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN;
    hits.push(Hit {
        item: Item::Cancel,
        x,
        y,
        w: BTN,
        h: BTN,
    });
    x += BTN + PAD;
    let _ = toolbar_w;
    hits
}

pub fn toolbar_width(show_gif: bool) -> f64 {
    let hits = toolbar_hits(0.0, show_gif);
    hits.last().map(|h| h.x + h.w + PAD).unwrap_or(800.0)
}

pub fn toolbar_hit_at(hits: &[Hit], lx: f64, ly: f64) -> Option<Hit> {
    hits.iter().copied().find(|h| {
        lx >= h.x - 2.0 && lx <= h.x + h.w + 2.0 && ly >= h.y - 2.0 && ly <= h.y + h.h + 2.0
    })
}

/// Draw the annotation toolbar. `ctx` origin is the toolbar's top-left.
pub fn draw_toolbar(
    ctx: &Context,
    w: f64,
    hover: Option<Item>,
    tool: Tool,
    pointer_mode: bool,
    color_idx: usize,
    temp_color: Color,
    stroke_width: f64,
    fill: bool,
    can_undo: bool,
    can_redo: bool,
    show_gif: bool,
) {
    let h = TOOLBAR_H;
    // Shadow.
    for i in 0..5 {
        let g = 5.0 - i as f64;
        rounded_rect_path(ctx, -g + 1.0, -g + 3.0, w + g * 2.0, h + g * 2.0, 12.0 + g);
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.04);
        let _ = ctx.fill();
    }
    rounded_rect_path(ctx, 0.0, 0.0, w, h, 12.0);
    ctx.set_source_rgba(0.105, 0.11, 0.125, 0.97);
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();

    let fill_active = fill && tool.supports_fill();
    let hits = toolbar_hits(w, show_gif);
    for hit in &hits {
        let is_hover = hover == Some(hit.item);
        match hit.item {
            Item::Pointer => {
                if is_hover || pointer_mode {
                    rounded_rect_path(ctx, hit.x, hit.y, hit.w, hit.h, 8.0);
                    if pointer_mode {
                        ctx.set_source_rgba(0.24, 0.52, 1.0, 0.95);
                    } else {
                        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
                    }
                    let _ = ctx.fill();
                }
                draw_pointer_icon(
                    ctx,
                    hit.x + hit.w / 2.0,
                    hit.y + hit.h / 2.0,
                    20.0,
                    [0.94, 0.95, 0.97, 1.0],
                );
            }
            Item::Tool(t) => {
                let active = !pointer_mode && t == tool;
                if is_hover || active {
                    rounded_rect_path(ctx, hit.x, hit.y, hit.w, hit.h, 8.0);
                    if active {
                        ctx.set_source_rgba(0.24, 0.52, 1.0, 0.95);
                    } else {
                        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
                    }
                    let _ = ctx.fill();
                }
                let fg = if t == Tool::Eraser {
                    [1.0, 0.45, 0.42, 1.0]
                } else {
                    [0.94, 0.95, 0.97, 1.0]
                };
                draw_tool_icon(ctx, t, hit.x + hit.w / 2.0, hit.y + hit.h / 2.0, 20.0, fg);
            }
            Item::Undo | Item::Redo => {
                let enabled = if hit.item == Item::Undo {
                    can_undo
                } else {
                    can_redo
                };
                if is_hover && enabled {
                    rounded_rect_path(ctx, hit.x, hit.y, hit.w, hit.h, 8.0);
                    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
                    let _ = ctx.fill();
                }
                let a = if enabled { 0.92 } else { 0.28 };
                draw_undo_icon(
                    ctx,
                    hit.x + hit.w / 2.0,
                    hit.y + hit.h / 2.0,
                    hit.item == Item::Redo,
                    [1.0, 1.0, 1.0, a],
                );
            }
            Item::WidthMinus | Item::WidthPlus => {
                if is_hover {
                    rounded_rect_path(ctx, hit.x, hit.y, hit.w, hit.h, 8.0);
                    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
                    let _ = ctx.fill();
                }
                let cx = hit.x + hit.w / 2.0;
                let cy = hit.y + hit.h / 2.0;
                ctx.set_source_rgba(0.92, 0.93, 0.95, 1.0);
                ctx.set_line_width(2.0);
                ctx.set_line_cap(LineCap::Round);
                ctx.move_to(cx - 6.0, cy);
                ctx.line_to(cx + 6.0, cy);
                if hit.item == Item::WidthPlus {
                    ctx.move_to(cx, cy - 6.0);
                    ctx.line_to(cx, cy + 6.0);
                }
                let _ = ctx.stroke();
                if is_hover {
                    // Width preview as tooltip text above.
                    let label = format!("粗细 {:.0}", stroke_width);
                    draw_bubble(ctx, cx, hit.y - 6.0, &label);
                }
            }
            Item::Color(i) => {
                let cx = hit.x + hit.w / 2.0;
                let cy = hit.y + hit.h / 2.0;
                let r = SW / 2.0 - 1.0;
                if i == WHEEL_SLOT {
                    if is_hover {
                        ctx.arc(cx, cy, r + 2.0, 0.0, std::f64::consts::TAU);
                        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                        let _ = ctx.fill();
                    }
                    draw_color_wheel(ctx, cx, cy, r);
                    if is_hover {
                        let label = palette_slot_label(i, temp_color);
                        draw_bubble(ctx, cx, hit.y - 6.0, &label);
                    }
                    continue;
                }
                let c = slot_color(i, temp_color);
                if i == color_idx {
                    ctx.arc(cx, cy, r + 2.5, 0.0, std::f64::consts::TAU);
                    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.95);
                    let _ = ctx.fill();
                } else if is_hover {
                    ctx.arc(cx, cy, r + 2.0, 0.0, std::f64::consts::TAU);
                    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                    let _ = ctx.fill();
                }
                ctx.arc(cx, cy, r, 0.0, std::f64::consts::TAU);
                ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
                let _ = ctx.fill_preserve();
                ctx.set_source_rgba(0.0, 0.0, 0.0, 0.35);
                ctx.set_line_width(1.0);
                let _ = ctx.stroke();
                if is_hover {
                    let label = palette_slot_label(i, temp_color);
                    draw_bubble(ctx, cx, hit.y - 6.0, &label);
                }
            }
            Item::Fill => {
                if fill_active || is_hover {
                    rounded_rect_path(ctx, hit.x, hit.y, hit.w, hit.h, 8.0);
                    if fill_active {
                        ctx.set_source_rgba(0.24, 0.52, 1.0, 0.95);
                    } else {
                        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
                    }
                    let _ = ctx.fill();
                }
                let cx = hit.x + hit.w / 2.0;
                let cy = hit.y + hit.h / 2.0;
                // Square outline with an inner swatch showing the fill state.
                rounded_rect_path(ctx, cx - 9.0, cy - 9.0, 18.0, 18.0, 3.0);
                ctx.set_source_rgba(0.94, 0.95, 0.97, 0.95);
                ctx.set_line_width(1.8);
                let _ = ctx.stroke();
                rounded_rect_path(ctx, cx - 5.0, cy - 5.0, 10.0, 10.0, 1.5);
                ctx.set_source_rgba(0.94, 0.95, 0.97, if fill_active { 1.0 } else { 0.25 });
                let _ = ctx.fill();
                if is_hover {
                    let label = fill_tooltip(tool, fill);
                    draw_bubble(ctx, cx, hit.y - 6.0, &label);
                }
            }
            Item::Pin
            | Item::Copy
            | Item::Upload
            | Item::Redact
            | Item::Ocr
            | Item::Save
            | Item::RecordGif
            | Item::Cancel => {
                if is_hover {
                    rounded_rect_path(ctx, hit.x, hit.y, hit.w, hit.h, 8.0);
                    let accent = match hit.item {
                        Item::Cancel => [0.9, 0.25, 0.22, 0.85],
                        Item::RecordGif => [0.92, 0.30, 0.22, 0.95],
                        Item::Copy | Item::Upload | Item::Save | Item::Pin => {
                            [0.24, 0.52, 1.0, 0.9]
                        }
                        _ => [1.0, 1.0, 1.0, 0.1],
                    };
                    ctx.set_source_rgba(accent[0], accent[1], accent[2], accent[3]);
                    let _ = ctx.fill();
                }
                let fg = [0.95, 0.96, 0.98, 1.0];
                let cx = hit.x + hit.w / 2.0;
                let cy = hit.y + hit.h / 2.0;
                match hit.item {
                    Item::Pin => draw_pin_icon(ctx, cx, cy, fg),
                    Item::Copy => draw_copy_icon(ctx, cx, cy, fg),
                    Item::Upload => draw_upload_icon(ctx, cx, cy, fg),
                    Item::Redact => draw_redact_icon(ctx, cx, cy, fg),
                    Item::Ocr => draw_ocr_icon(ctx, cx, cy, fg),
                    Item::Save => draw_save_icon(ctx, cx, cy, fg),
                    Item::RecordGif => draw_gif_icon(ctx, cx, cy, fg),
                    Item::Cancel => draw_x_icon(ctx, cx, cy, 10.0, fg),
                    _ => {}
                }
                if is_hover {
                    let label = match hit.item {
                        Item::Pin => "贴图 (Ctrl+P)",
                        Item::Copy => "复制 (Enter)",
                        Item::Upload => "上传到图床 (Ctrl+U)",
                        Item::Redact => "自动打码敏感信息 (Ctrl+D)",
                        Item::Ocr => "识别文字 OCR (Ctrl+O)",
                        Item::Save => "保存到指定位置 (Ctrl+S)",
                        Item::RecordGif => "录制选区为 GIF (Ctrl+G)",
                        Item::Cancel => "取消 (Esc)",
                        _ => "",
                    };
                    draw_bubble(ctx, cx, hit.y - 6.0, label);
                }
            }
        }
    }
    let _ = tool_hotkey(tool);
}

fn draw_bubble(ctx: &Context, cx: f64, bottom: f64, text: &str) {
    let (tw, th) = crate::text::measure_text(text, 13.0, false);
    let w = tw + 16.0;
    let h = th + 8.0;
    let x = cx - w / 2.0;
    let y = bottom - h;
    rounded_rect_path(ctx, x, y, w, h, 6.0);
    ctx.set_source_rgba(0.05, 0.055, 0.065, 0.94);
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.14);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();
    draw_text_centered(
        ctx,
        text,
        (x, y, w, h),
        13.0,
        [0.95, 0.96, 0.98, 1.0],
        false,
    );
}

/// Draw the color-wheel palette button: a small rainbow disc with a white
/// centre so it reads as "pick a custom color" rather than a fixed swatch.
fn draw_color_wheel(ctx: &Context, cx: f64, cy: f64, r: f64) {
    let segs = 48;
    let tau = std::f64::consts::TAU;
    for k in 0..segs {
        let a0 = k as f64 / segs as f64 * tau;
        let a1 = (k as f64 + 1.0) / segs as f64 * tau + 0.012;
        let (rr, gg, bb) = hsv_to_rgb(k as f64 / segs as f64, 0.85, 0.95);
        ctx.move_to(cx, cy);
        ctx.arc(cx, cy, r, a0, a1);
        ctx.close_path();
        ctx.set_source_rgb(rr, gg, bb);
        let _ = ctx.fill();
    }
    ctx.arc(cx, cy, r * 0.32, 0.0, tau);
    ctx.set_source_rgba(0.97, 0.97, 0.98, 1.0);
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(0.0, 0.0, 0.0, 0.30);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();
    ctx.arc(cx, cy, r, 0.0, tau);
    ctx.set_source_rgba(0.0, 0.0, 0.0, 0.35);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (f64, f64, f64) {
    let h = (h.fract() + 1.0).fract() * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f64;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

/// Draw the mouse-pointer icon (arrow cursor) for the select mode button.
pub fn draw_pointer_icon(ctx: &Context, cx: f64, cy: f64, size: f64, c: [f32; 4]) {
    let s = size / 2.0;
    ctx.save();
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.move_to(cx - s * 0.42, cy - s * 0.85);
    ctx.line_to(cx - s * 0.42, cy + s * 0.62);
    ctx.line_to(cx - s * 0.05, cy + s * 0.24);
    ctx.line_to(cx + s * 0.18, cy + s * 0.78);
    ctx.line_to(cx + s * 0.45, cy + s * 0.64);
    ctx.line_to(cx + s * 0.22, cy + s * 0.12);
    ctx.line_to(cx + s * 0.66, cy + s * 0.12);
    ctx.close_path();
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(0.08, 0.09, 0.11, 0.9);
    ctx.set_line_width(1.2);
    ctx.set_line_join(LineJoin::Round);
    let _ = ctx.stroke();
    ctx.restore();
}

pub fn draw_tool_icon(ctx: &Context, tool: Tool, cx: f64, cy: f64, size: f64, c: [f32; 4]) {
    let s = size / 2.0;
    ctx.save();
    ctx.set_line_cap(LineCap::Round);
    ctx.set_line_join(LineJoin::Round);
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.set_line_width(2.0);
    match tool {
        Tool::Rect => {
            ctx.rectangle(cx - s * 0.75, cy - s * 0.62, s * 1.5, s * 1.24);
            let _ = ctx.stroke();
        }
        Tool::Ellipse => {
            ctx.save();
            ctx.translate(cx, cy);
            ctx.scale(s * 0.82, s * 0.64);
            ctx.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
            ctx.restore();
            let _ = ctx.stroke();
        }
        Tool::Arrow => {
            ctx.move_to(cx - s * 0.7, cy + s * 0.7);
            ctx.line_to(cx + s * 0.65, cy - s * 0.65);
            let _ = ctx.stroke();
            ctx.move_to(cx + s * 0.65, cy - s * 0.65);
            ctx.line_to(cx + s * 0.05, cy - s * 0.65);
            ctx.line_to(cx + s * 0.65, cy - s * 0.05);
            ctx.close_path();
            let _ = ctx.fill();
        }
        Tool::Line => {
            ctx.move_to(cx - s * 0.7, cy + s * 0.7);
            ctx.line_to(cx + s * 0.7, cy - s * 0.7);
            let _ = ctx.stroke();
        }
        Tool::Pen => {
            ctx.move_to(cx - s * 0.75, cy + s * 0.35);
            ctx.curve_to(
                cx - s * 0.35,
                cy - s * 0.85,
                cx - s * 0.05,
                cy + s * 0.85,
                cx + s * 0.25,
                cy - s * 0.1,
            );
            ctx.curve_to(
                cx + s * 0.45,
                cy - s * 0.55,
                cx + s * 0.6,
                cy + s * 0.2,
                cx + s * 0.78,
                cy - s * 0.35,
            );
            let _ = ctx.stroke();
        }
        Tool::Marker => {
            ctx.save();
            ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64 * 0.45);
            ctx.set_line_width(6.5);
            ctx.move_to(cx - s * 0.7, cy + s * 0.25);
            ctx.line_to(cx + s * 0.7, cy - s * 0.25);
            let _ = ctx.stroke();
            ctx.restore();
            ctx.set_line_width(2.0);
            ctx.move_to(cx - s * 0.7, cy + s * 0.25);
            ctx.line_to(cx + s * 0.7, cy - s * 0.25);
            let _ = ctx.stroke();
        }
        Tool::Mosaic => {
            let cell = s * 0.5;
            for gy in 0..4 {
                for gx in 0..4 {
                    if (gx + gy) % 2 == 0 || (gx == 1 && gy == 2) || (gx == 2 && gy == 1) {
                        let x = cx - s * 0.8 + gx as f64 * cell * 0.8;
                        let y = cy - s * 0.8 + gy as f64 * cell * 0.8;
                        ctx.rectangle(x, y, cell * 0.76, cell * 0.76);
                        let _ = ctx.fill();
                    }
                }
            }
        }
        Tool::Blur => {
            for i in 0..3 {
                let r = s * (0.35 + i as f64 * 0.24);
                ctx.arc(cx, cy, r, 0.0, std::f64::consts::TAU);
                ctx.set_source_rgba(
                    c[0] as f64,
                    c[1] as f64,
                    c[2] as f64,
                    (c[3] * (0.75 - i as f32 * 0.22)) as f64,
                );
                let _ = ctx.stroke();
            }
            ctx.arc(cx, cy, 1.6, 0.0, std::f64::consts::TAU);
            ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
            let _ = ctx.fill();
        }
        Tool::Text => {
            let _ = draw_text(ctx, "T", cx - s * 0.48, cy - s * 0.82, 20.0, c, true);
        }
        Tool::Step => {
            ctx.arc(cx, cy, s * 0.78, 0.0, std::f64::consts::TAU);
            let _ = ctx.stroke();
            let _ = draw_text(ctx, "1", cx - 3.5, cy - s * 0.62, 15.0, c, true);
        }
        Tool::Eraser => {
            ctx.save();
            ctx.translate(cx, cy);
            ctx.rotate(-0.7);
            ctx.rectangle(-s * 0.7, -s * 0.38, s * 1.4, s * 0.76);
            let _ = ctx.stroke();
            ctx.move_to(0.0, -s * 0.38);
            ctx.line_to(0.0, s * 0.38);
            let _ = ctx.stroke();
            ctx.restore();
        }
    }
    ctx.restore();
}

fn draw_undo_icon(ctx: &Context, cx: f64, cy: f64, redo: bool, c: [f32; 4]) {
    ctx.save();
    ctx.translate(cx, cy);
    if redo {
        ctx.scale(-1.0, 1.0);
    }
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.set_line_width(2.0);
    ctx.set_line_cap(LineCap::Round);
    ctx.set_line_join(LineJoin::Round);
    // Curved arrow pointing left.
    ctx.arc(1.0, 1.0, 6.5, -std::f64::consts::PI, 0.15);
    let _ = ctx.stroke();
    ctx.move_to(-6.5, -2.0);
    ctx.line_to(-10.0, 1.5);
    ctx.line_to(-5.0, 2.8);
    ctx.close_path();
    let _ = ctx.fill();
    ctx.restore();
}

fn draw_pin_icon(ctx: &Context, cx: f64, cy: f64, c: [f32; 4]) {
    ctx.save();
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.set_line_width(2.0);
    ctx.set_line_cap(LineCap::Round);
    // Pushpin: head + needle.
    ctx.arc(cx - 1.0, cy - 3.0, 4.5, 0.0, std::f64::consts::TAU);
    let _ = ctx.fill();
    ctx.move_to(cx - 3.5, cy + 0.5);
    ctx.line_to(cx + 1.5, cy + 0.5);
    ctx.stroke().ok();
    ctx.move_to(cx - 1.0, cy + 0.5);
    ctx.line_to(cx - 1.0, cy + 8.0);
    let _ = ctx.stroke();
    ctx.restore();
}

fn draw_copy_icon(ctx: &Context, cx: f64, cy: f64, c: [f32; 4]) {
    ctx.save();
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.set_line_width(2.0);
    rounded_rect_path(ctx, cx - 8.0, cy - 4.0, 11.0, 12.0, 2.5);
    let _ = ctx.stroke();
    rounded_rect_path(ctx, cx - 3.0, cy - 8.0, 11.0, 12.0, 2.5);
    let _ = ctx.stroke();
    ctx.restore();
}

fn draw_upload_icon(ctx: &Context, cx: f64, cy: f64, c: [f32; 4]) {
    ctx.save();
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.set_line_width(2.0);
    ctx.set_line_cap(LineCap::Round);
    ctx.set_line_join(LineJoin::Round);
    // Upward arrow over a shallow tray.
    ctx.move_to(cx, cy + 2.0);
    ctx.line_to(cx, cy - 8.0);
    let _ = ctx.stroke();
    ctx.move_to(cx - 4.5, cy - 3.5);
    ctx.line_to(cx, cy - 8.0);
    ctx.line_to(cx + 4.5, cy - 3.5);
    let _ = ctx.stroke();
    ctx.move_to(cx - 8.0, cy + 4.0);
    ctx.line_to(cx - 8.0, cy + 8.0);
    ctx.line_to(cx + 8.0, cy + 8.0);
    ctx.line_to(cx + 8.0, cy + 4.0);
    let _ = ctx.stroke();
    ctx.restore();
}

/// A filled "mask" bar: an opaque black rectangle covering a line of text.
fn draw_redact_icon(ctx: &Context, cx: f64, cy: f64, c: [f32; 4]) {
    ctx.save();
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    // Two hidden text lines.
    ctx.rectangle(cx - 8.0, cy - 6.0, 16.0, 4.5);
    let _ = ctx.fill();
    ctx.rectangle(cx - 8.0, cy + 2.0, 11.0, 4.5);
    let _ = ctx.fill();
    ctx.restore();
}

/// "OCR" text glyph inside scan-corner brackets.
fn draw_ocr_icon(ctx: &Context, cx: f64, cy: f64, c: [f32; 4]) {
    ctx.save();
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64 * 0.85);
    ctx.set_line_width(1.4);
    let (l, t, r, b) = (cx - 12.0, cy - 9.0, cx + 12.0, cy + 9.0);
    for (x, y, dx, dy) in [
        (l, t, 4.5, 4.5),
        (r, t, -4.5, 4.5),
        (l, b, 4.5, -4.5),
        (r, b, -4.5, -4.5),
    ] {
        ctx.move_to(x + dx, y);
        ctx.line_to(x, y);
        ctx.line_to(x, y + dy);
    }
    let _ = ctx.stroke();
    draw_text_centered(ctx, "OCR", (cx - 10.0, cy - 7.0, 20.0, 14.0), 8.0, c, true);
    ctx.restore();
}

fn draw_save_icon(ctx: &Context, cx: f64, cy: f64, c: [f32; 4]) {
    ctx.save();
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.set_line_width(2.0);
    ctx.move_to(cx - 8.0, cy - 8.0);
    ctx.line_to(cx + 5.0, cy - 8.0);
    ctx.line_to(cx + 8.0, cy - 5.0);
    ctx.line_to(cx + 8.0, cy + 8.0);
    ctx.line_to(cx - 8.0, cy + 8.0);
    ctx.close_path();
    let _ = ctx.stroke();
    ctx.rectangle(cx - 4.0, cy - 8.0, 7.0, 5.0);
    let _ = ctx.stroke();
    ctx.rectangle(cx - 4.5, cy + 1.0, 9.0, 7.0);
    let _ = ctx.stroke();
    ctx.restore();
}

/// "GIF" text glyph for the record-selection toolbar item.
fn draw_gif_icon(ctx: &Context, cx: f64, cy: f64, c: [f32; 4]) {
    // Small screen-frame outline behind the letters reads as "record area".
    rounded_rect_path(ctx, cx - 12.5, cy - 8.5, 25.0, 17.0, 4.0);
    ctx.set_source_rgba(0.92, 0.30, 0.22, 0.85);
    ctx.set_line_width(1.5);
    let _ = ctx.stroke();
    draw_text_centered(ctx, "GIF", (cx - 11.0, cy - 8.0, 22.0, 16.0), 8.0, c, true);
}

pub fn draw_x_icon(ctx: &Context, cx: f64, cy: f64, r: f64, c: [f32; 4]) {
    ctx.save();
    ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);
    ctx.set_line_width(2.2);
    ctx.set_line_cap(LineCap::Round);
    ctx.move_to(cx - r, cy - r);
    ctx.line_to(cx + r, cy + r);
    ctx.move_to(cx + r, cy - r);
    ctx.line_to(cx - r, cy + r);
    let _ = ctx.stroke();
    ctx.restore();
}

/// Draw a generic rounded panel background with soft shadow.
pub fn draw_panel(ctx: &Context, x: f64, y: f64, w: f64, h: f64, r: f64, dark: bool) {
    for i in 0..6 {
        let g = 6.0 - i as f64;
        rounded_rect_path(ctx, x - g, y - g + 3.0, w + g * 2.0, h + g * 2.0, r + g);
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.035);
        let _ = ctx.fill();
    }
    rounded_rect_path(ctx, x, y, w, h, r);
    if dark {
        ctx.set_source_rgba(0.11, 0.115, 0.13, 0.98);
    } else {
        ctx.set_source_rgba(0.98, 0.98, 0.99, 0.98);
    }
    let _ = ctx.fill_preserve();
    if dark {
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.10);
    } else {
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.10);
    }
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();
}

/// Draw a pill-shaped button. Returns nothing; caller keeps the rect.
pub fn draw_button(
    ctx: &Context,
    rect: (f64, f64, f64, f64),
    label: &str,
    primary: bool,
    hover: bool,
    enabled: bool,
    dark: bool,
) {
    let (x, y, w, h) = rect;
    rounded_rect_path(ctx, x, y, w, h, 7.0);
    if !enabled {
        ctx.set_source_rgba(0.5, 0.5, 0.5, 0.25);
    } else if primary {
        let a = if hover { 1.0 } else { 0.9 };
        ctx.set_source_rgba(0.16, 0.46, 1.0, a);
    } else if dark {
        ctx.set_source_rgba(1.0, 1.0, 1.0, if hover { 0.16 } else { 0.08 });
    } else {
        ctx.set_source_rgba(0.0, 0.0, 0.0, if hover { 0.10 } else { 0.05 });
    }
    let _ = ctx.fill();
    let fg = if !enabled {
        [0.55, 0.56, 0.6, 1.0]
    } else if primary {
        [1.0, 1.0, 1.0, 1.0]
    } else if dark {
        [0.92, 0.93, 0.96, 1.0]
    } else {
        [0.12, 0.13, 0.16, 1.0]
    };
    draw_text_centered(ctx, label, rect, 14.0, fg, false);
}

/// Fill a rounded rectangle.
pub fn fill_round_rect(ctx: &Context, x: f64, y: f64, w: f64, h: f64, r: f64, c: [f64; 4]) {
    rounded_rect_path(ctx, x, y, w, h, r);
    ctx.set_source_rgba(c[0], c[1], c[2], c[3]);
    let _ = ctx.fill();
}

/// Draw a small rounded checkbox; returns nothing.
pub fn draw_checkbox(ctx: &Context, x: f64, y: f64, size: f64, checked: bool, dark: bool) {
    rounded_rect_path(ctx, x, y, size, size, 4.0);
    if checked {
        ctx.set_source_rgba(0.16, 0.46, 1.0, 1.0);
        let _ = ctx.fill();
        ctx.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        ctx.set_line_width(2.0);
        ctx.set_line_cap(LineCap::Round);
        ctx.set_line_join(LineJoin::Round);
        ctx.move_to(x + size * 0.22, y + size * 0.52);
        ctx.line_to(x + size * 0.42, y + size * 0.72);
        ctx.line_to(x + size * 0.78, y + size * 0.3);
        let _ = ctx.stroke();
    } else {
        if dark {
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.08);
        } else {
            ctx.set_source_rgba(0.0, 0.0, 0.0, 0.06);
        }
        let _ = ctx.fill_preserve();
        if dark {
            ctx.set_source_rgba(1.0, 1.0, 1.0, 0.28);
        } else {
            ctx.set_source_rgba(0.0, 0.0, 0.0, 0.25);
        }
        ctx.set_line_width(1.2);
        let _ = ctx.stroke();
    }
}

pub fn text_color(dark: bool) -> [f32; 4] {
    if dark {
        [0.92, 0.93, 0.96, 1.0]
    } else {
        [0.12, 0.13, 0.16, 1.0]
    }
}

pub fn dim_color(dark: bool) -> [f32; 4] {
    if dark {
        [0.62, 0.64, 0.70, 1.0]
    } else {
        [0.42, 0.44, 0.50, 1.0]
    }
}

#[cfg(test)]
mod visual_test {
    use super::*;

    #[test]
    fn render_toolbar_visual() {
        use cairo::{Context, ImageSurface};
        let tw = toolbar_width(true);
        let mut s = ImageSurface::create(cairo::Format::ARgb32, tw as i32 + 40, 120).unwrap();
        {
            let c = Context::new(&s).unwrap();
            c.set_source_rgb(0.35, 0.4, 0.45);
            c.paint().unwrap();
            c.translate(20.0, 50.0);
            draw_toolbar(
                &c,
                tw,
                Some(Item::Color(TEMP_SLOT)),
                Tool::Rect,
                false,
                TEMP_SLOT,
                [0.15, 0.72, 0.62, 1.0],
                4.0,
                true,
                true,
                false,
                true,
            );
        }
        let f = crate::frame::Frame::from_cairo(&mut s).unwrap();
        f.save(
            std::path::Path::new("/tmp/opencode/toolbar_test.png"),
            "png",
            100,
        )
        .unwrap();
        eprintln!("toolbar width = {tw}");
    }

    #[test]
    fn toolbar_has_temp_and_wheel_slots() {
        let hits = toolbar_hits(0.0, true);
        let colors: Vec<usize> = hits
            .iter()
            .filter_map(|h| match h.item {
                Item::Color(i) => Some(i),
                _ => None,
            })
            .collect();
        assert_eq!(colors, (0..PALETTE_SLOTS).collect::<Vec<_>>());
        assert!(toolbar_width(true) > 0.0);
        assert!(hits.iter().any(|h| h.item == Item::RecordGif));
        assert!(hits.iter().any(|h| h.item == Item::Pointer));
        assert!(hits.iter().any(|h| h.item == Item::Ocr));
        // Pin edit toolbars use the same layout without the GIF recorder or
        // the overlay-only mouse/select button.
        let pin_hits = toolbar_hits(0.0, false);
        assert!(!pin_hits.iter().any(|h| h.item == Item::RecordGif));
        assert!(!pin_hits.iter().any(|h| h.item == Item::Pointer));
        assert!(pin_hits.iter().any(|h| h.item == Item::Ocr));
        assert!(toolbar_width(true) > toolbar_width(false));
    }

    #[test]
    fn slot_color_resolves_fixed_and_temp_slots() {
        let temp = [0.1, 0.2, 0.3, 1.0];
        assert_eq!(slot_color(0, temp), PALETTE[0].1);
        assert_eq!(
            slot_color(PALETTE.len() - 1, temp),
            PALETTE[PALETTE.len() - 1].1
        );
        assert_eq!(slot_color(TEMP_SLOT, temp), temp);
        assert_eq!(slot_color(999, temp), PALETTE[PALETTE.len() - 1].1);
    }

    #[test]
    fn color_index_matches_only_fixed_palette() {
        assert_eq!(color_index("#FF3B30"), Some(0));
        assert_eq!(color_index("007aff"), Some(4));
        assert_eq!(color_index("#AF52DE"), Some(5));
        assert_eq!(color_index("#FFFFFF"), None);
        assert_eq!(color_index("#000000"), None);
        assert_eq!(color_index("#FF3B30FF"), Some(0));
        assert_eq!(color_index("#FF3B3080"), None);
    }

    #[test]
    fn rgba_hex_conversion_roundtrips() {
        let c = color_from_rgba8([255, 59, 48, 255]);
        assert_eq!(color_to_hex(c), "#FF3B30");
        assert!((c[3] - 1.0).abs() < f32::EPSILON);
        assert_eq!(color_from_rgba8([0, 0, 0, 128])[3], 128.0 / 255.0);
        assert_eq!(color_to_hex([1.0, 0.0, 0.0, 128.0 / 255.0]), "#FF000080");
    }

    #[test]
    fn color_copy_text_contains_hex_and_rgba() {
        assert_eq!(
            pixel_copy_text([255, 59, 48, 255]),
            "#FF3B30\nrgba(255, 59, 48, 1)"
        );
        assert_eq!(
            pixel_copy_text([0, 128, 255, 128]),
            "#0080FF80\nrgba(0, 128, 255, 0.502)"
        );
        assert_eq!(pixel_copy_text([0, 0, 0, 0]), "#00000000\nrgba(0, 0, 0, 0)");
        assert_eq!(
            color_to_rgba(color_from_rgba8([10, 20, 30, 51])),
            "rgba(10, 20, 30, 0.2)"
        );
    }

    #[test]
    fn color_to_rgb_omits_alpha_and_prefixes_css_rgb() {
        assert_eq!(
            color_to_rgb(color_from_rgba8([255, 59, 48, 255])),
            "rgb(255, 59, 48)"
        );
        assert_eq!(
            color_to_rgb(color_from_rgba8([10, 20, 30, 51])),
            "rgb(10, 20, 30)"
        );
    }
}
