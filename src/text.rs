//! Text layout and rendering helpers built on Pango + Cairo.

use cairo::{Context, Format, ImageSurface};
use pangocairo::functions::{create_layout, show_layout};

pub const FONT_FAMILY: &str = "Sans";

fn apply_font(layout: &pango::Layout, size_px: f64, bold: bool) {
    let mut desc = pango::FontDescription::from_string(FONT_FAMILY);
    desc.set_absolute_size(size_px.max(1.0) * pango::SCALE as f64);
    desc.set_weight(if bold {
        pango::Weight::Bold
    } else {
        pango::Weight::Normal
    });
    layout.set_font_description(Some(&desc));
}

/// Build a Pango layout bound to `ctx`. If `max_width` is given, text wraps at
/// word/character boundaries.
pub fn layout_for(
    ctx: &Context,
    text: &str,
    size_px: f64,
    bold: bool,
    max_width: Option<f64>,
) -> pango::Layout {
    let layout = create_layout(ctx);
    apply_font(&layout, size_px, bold);
    if let Some(w) = max_width {
        layout.set_width((w.max(1.0) * pango::SCALE as f64) as i32);
        layout.set_wrap(pango::WrapMode::WordChar);
    }
    layout.set_text(text);
    layout
}

/// Build a Pango layout from markup (escaped text + basic inline tags).
pub fn layout_for_markup(
    ctx: &Context,
    markup: &str,
    size_px: f64,
    bold: bool,
    max_width: Option<f64>,
) -> pango::Layout {
    let layout = create_layout(ctx);
    apply_font(&layout, size_px, bold);
    if let Some(w) = max_width {
        layout.set_width((w.max(1.0) * pango::SCALE as f64) as i32);
        layout.set_wrap(pango::WrapMode::WordChar);
    }
    layout.set_markup(markup);
    layout
}

/// Measure text without an existing context (uses a tiny scratch surface).
pub fn measure_text(text: &str, size_px: f64, bold: bool) -> (f64, f64) {
    let surface = ImageSurface::create(Format::ARgb32, 1, 1).expect("scratch surface");
    let ctx = Context::new(&surface).expect("scratch context");
    let layout = layout_for(&ctx, text, size_px, bold, None);
    let (w, h) = layout.pixel_size();
    (w as f64, h as f64)
}

/// Draw `text` with its top-left corner at `(x, y)` in the current user space.
/// Returns the rendered box size `(width, height)` in pixels.
pub fn draw_text(
    ctx: &Context,
    text: &str,
    x: f64,
    y: f64,
    size_px: f64,
    color: [f32; 4],
    bold: bool,
) -> (f64, f64) {
    draw_text_wrapped(ctx, text, x, y, size_px, color, bold, None)
}

pub fn draw_text_wrapped(
    ctx: &Context,
    text: &str,
    x: f64,
    y: f64,
    size_px: f64,
    color: [f32; 4],
    bold: bool,
    max_width: Option<f64>,
) -> (f64, f64) {
    let layout = layout_for(ctx, text, size_px, bold, max_width);
    let (w, h) = layout.pixel_size();
    ctx.save();
    ctx.set_source_rgba(
        color[0] as f64,
        color[1] as f64,
        color[2] as f64,
        color[3] as f64,
    );
    ctx.move_to(x, y);
    show_layout(ctx, &layout);
    // Pango leaves the current point set; clear the path so later stroke/fill
    // calls don't connect to the text position.
    ctx.new_path();
    ctx.restore();
    (w as f64, h as f64)
}

/// Draw text centred inside a rectangle.
pub fn draw_text_centered(
    ctx: &Context,
    text: &str,
    rect: (f64, f64, f64, f64),
    size_px: f64,
    color: [f32; 4],
    bold: bool,
) {
    let layout = layout_for(ctx, text, size_px, bold, None);
    let (w, h) = layout.pixel_size();
    let x = rect.0 + (rect.2 - w as f64) / 2.0;
    let y = rect.1 + (rect.3 - h as f64) / 2.0;
    ctx.save();
    ctx.set_source_rgba(
        color[0] as f64,
        color[1] as f64,
        color[2] as f64,
        color[3] as f64,
    );
    ctx.move_to(x, y);
    show_layout(ctx, &layout);
    ctx.new_path();
    ctx.restore();
}

/// Render clipboard text as a pinned "sticky note" image: rounded white card
/// with padding, soft shadow and dark text.
pub fn text_card(text: &str, font_size: f64, dark: bool) -> crate::frame::Frame {
    let trimmed = text.trim_end_matches(['\r', '\n']);
    render_card(trimmed, false, font_size, dark)
}

fn render_card(text: &str, markup: bool, font_size: f64, dark: bool) -> crate::frame::Frame {
    let max_text_w = 560.0;
    let pad = 18.0;
    let shadow = 14.0;

    // Measure with a scratch context.
    let scratch = ImageSurface::create(Format::ARgb32, 1, 1).expect("scratch surface");
    let sctx = Context::new(&scratch).expect("scratch context");
    let layout = if markup {
        layout_for_markup(&sctx, text, font_size, false, Some(max_text_w))
    } else {
        layout_for(&sctx, text, font_size, false, Some(max_text_w))
    };
    let (tw, th) = layout.pixel_size();
    let w = tw as f64 + pad * 2.0 + shadow * 2.0;
    let h = th as f64 + pad * 2.0 + shadow * 2.0;

    let mut surface = ImageSurface::create(Format::ARgb32, w.ceil() as i32, h.ceil() as i32)
        .expect("text card surface");
    let ctx = Context::new(&surface).expect("text card context");

    let (bg, fg, border) = card_palette(dark);
    let card = (shadow, shadow, w - shadow * 2.0, h - shadow * 2.0);
    paint_card(&ctx, card, bg, border);

    ctx.save();
    ctx.set_source_rgba(fg[0], fg[1], fg[2], fg[3]);
    ctx.move_to(shadow + pad, shadow + pad);
    show_layout(&ctx, &layout);
    ctx.new_path();
    ctx.restore();

    drop(ctx);
    crate::frame::Frame::from_cairo(&mut surface).expect("text card readback")
}

fn card_palette(dark: bool) -> ([f64; 4], [f64; 4], [f64; 4]) {
    if dark {
        (
            [0.11, 0.12, 0.14, 1.0],
            [0.93, 0.94, 0.96, 1.0],
            [1.0, 1.0, 1.0, 0.10],
        )
    } else {
        (
            [1.0, 1.0, 1.0, 1.0],
            [0.10, 0.11, 0.13, 1.0],
            [0.0, 0.0, 0.0, 0.10],
        )
    }
}

fn paint_card(ctx: &Context, card: (f64, f64, f64, f64), bg: [f64; 4], border: [f64; 4]) {
    for i in 0..6 {
        let grow = 6.0 - i as f64;
        rounded_rect_path(
            ctx,
            card.0 - grow,
            card.1 - grow + 2.0,
            card.2 + grow * 2.0,
            card.3 + grow * 2.0,
            10.0 + grow,
        );
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.035);
        let _ = ctx.fill();
    }
    rounded_rect_path(ctx, card.0, card.1, card.2, card.3, 10.0);
    ctx.set_source_rgba(bg[0], bg[1], bg[2], bg[3]);
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(border[0], border[1], border[2], border[3]);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();
}

// ---------------------------------------------------------------------------
// Clipboard color-info pins
// ---------------------------------------------------------------------------

fn parse_hex_color(text: &str) -> Option<[f32; 4]> {
    let raw = text.trim().strip_prefix('#')?;
    if !matches!(raw.len(), 3 | 4 | 6 | 8) || !raw.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let hex = |i: usize| u8::from_str_radix(&raw[i..i + 1], 16).ok();
    let byte = |i: usize| u8::from_str_radix(&raw[i..i + 2], 16).ok();
    let (r, g, b, a) = match raw.len() {
        3 => {
            let (r, g, b) = (hex(0)?, hex(1)?, hex(2)?);
            (r * 17, g * 17, b * 17, 255)
        }
        4 => {
            let (r, g, b, a) = (hex(0)?, hex(1)?, hex(2)?, hex(3)?);
            (r * 17, g * 17, b * 17, a * 17)
        }
        6 => (byte(0)?, byte(2)?, byte(4)?, 255),
        8 => (byte(0)?, byte(2)?, byte(4)?, byte(6)?),
        _ => return None,
    };
    Some([
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    ])
}

fn parse_css_number(s: &str) -> Option<f32> {
    let s = s.trim();
    if let Some(p) = s.strip_suffix('%') {
        Some(p.trim().parse::<f32>().ok()? / 100.0)
    } else {
        s.parse::<f32>().ok()
    }
}

fn parse_rgb_func(text: &str) -> Option<[f32; 4]> {
    let lower = text.trim().to_ascii_lowercase();
    let inner = lower
        .strip_prefix("rgb(")
        .or_else(|| lower.strip_prefix("rgba("))?
        .strip_suffix(')')?;
    let normalized = inner.replace(['/', ','], " ");
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }
    let mut comps = [0.0f32; 4];
    comps[3] = 1.0;
    for (i, p) in parts.iter().enumerate() {
        let raw = p.trim();
        if i < 3 {
            let v = if let Some(pct) = raw.strip_suffix('%') {
                pct.trim().parse::<f32>().ok()? / 100.0 * 255.0
            } else {
                raw.parse::<f32>().ok()?
            };
            comps[i] = (v / 255.0).clamp(0.0, 1.0);
        } else {
            let v = parse_css_number(raw)?;
            comps[3] = v.clamp(0.0, 1.0);
        }
    }
    Some(comps)
}

/// Recognise clipboard text that is a single CSS-ish color expression.
/// Supported: `#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`, `rgb(...)`,
/// `rgba(...)` (comma or space separated), plus common CSS color names.
pub fn parse_color_text(text: &str) -> Option<[f32; 4]> {
    let s = text.trim();
    if let Some(c) = parse_hex_color(s) {
        return Some(c);
    }
    if let Some(c) = parse_rgb_func(s) {
        return Some(c);
    }
    let named: Option<[f32; 4]> = match s.to_ascii_lowercase().as_str() {
        "red" => Some([1.0, 0.0, 0.0, 1.0]),
        "green" => Some([0.0, 0.502, 0.0, 1.0]),
        "lime" => Some([0.0, 1.0, 0.0, 1.0]),
        "blue" => Some([0.0, 0.0, 1.0, 1.0]),
        "black" => Some([0.0, 0.0, 0.0, 1.0]),
        "white" => Some([1.0, 1.0, 1.0, 1.0]),
        "yellow" => Some([1.0, 1.0, 0.0, 1.0]),
        "orange" => Some([1.0, 0.647, 0.0, 1.0]),
        "purple" => Some([0.502, 0.0, 0.502, 1.0]),
        "pink" => Some([1.0, 0.753, 0.796, 1.0]),
        "gray" | "grey" => Some([0.502, 0.502, 0.502, 1.0]),
        "cyan" | "aqua" => Some([0.0, 1.0, 1.0, 1.0]),
        "magenta" | "fuchsia" => Some([1.0, 0.0, 1.0, 1.0]),
        "transparent" => Some([0.0, 0.0, 0.0, 0.0]),
        _ => None,
    };
    named
}

fn rgb888(c: [f32; 4]) -> (u8, u8, u8, u8) {
    let f = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    (f(c[0]), f(c[1]), f(c[2]), f(c[3]))
}

/// Render a clipboard color expression as a swatch + color-info card.
pub fn color_card(color: [f32; 4], original: &str, dark: bool) -> crate::frame::Frame {
    let shadow = 12.0;
    let body_w = 360.0;
    let body_h = 116.0;
    let w = body_w + shadow * 2.0;
    let h = body_h + shadow * 2.0;
    let mut surface =
        ImageSurface::create(Format::ARgb32, w as i32, h as i32).expect("color card surface");
    let ctx = Context::new(&surface).expect("color card context");
    let (bg, fg, border) = card_palette(dark);
    let card = (shadow, shadow, body_w, body_h);
    paint_card(&ctx, card, bg, border);

    let sx = shadow + 14.0;
    let sy = shadow + 14.0;
    let sw = 88.0;
    let sh = body_h - 28.0;
    rounded_rect_path(&ctx, sx, sy, sw, sh, 8.0);
    ctx.set_source_rgba(
        color[0] as f64,
        color[1] as f64,
        color[2] as f64,
        color[3] as f64,
    );
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(0.5, 0.5, 0.5, 0.35);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();

    let tx = sx + sw + 16.0;
    let (r, g, b, a) = rgb888(color);
    let hex = if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    };
    let rgb = if a == 255 {
        format!("rgb({r}, {g}, {b})")
    } else {
        format!("rgba({r}, {g}, {b}, {:.2})", a as f32 / 255.0)
    };
    draw_text(
        &ctx,
        &hex,
        tx,
        sy + 4.0,
        20.0,
        [fg[0] as f32, fg[1] as f32, fg[2] as f32, fg[3] as f32],
        true,
    );
    let dim = if dark {
        [0.68f32, 0.71, 0.78, 1.0]
    } else {
        [0.34, 0.37, 0.43, 1.0]
    };
    draw_text(&ctx, &rgb, tx, sy + 36.0, 13.5, dim, false);
    let trimmed = original.trim();
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(&hex) {
        let shown: String = trimmed.chars().take(32).collect();
        draw_text(&ctx, &shown, tx, sy + 60.0, 12.0, dim, false);
    }
    drop(ctx);
    crate::frame::Frame::from_cairo(&mut surface).expect("color card readback")
}

// ---------------------------------------------------------------------------
// Clipboard HTML pins
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct HtmlText {
    /// Escaped text with Pango inline markup (`b`, `i`, `u`, spans).
    pub markup: String,
    /// Plain text extraction for emptiness checks and tests.
    pub plain: String,
}

fn escape_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '&' {
            if let Some(rel) = chars[i + 1..].iter().position(|&c| c == ';') {
                let entity: String = chars[i + 1..i + 1 + rel].iter().collect();
                let decoded: Option<String> = match entity.as_str() {
                    "amp" => Some("&".into()),
                    "lt" => Some("<".into()),
                    "gt" => Some(">".into()),
                    "quot" => Some("\"".into()),
                    "apos" | "#39" => Some("'".into()),
                    "nbsp" => Some(" ".into()),
                    "mdash" => Some("—".into()),
                    "ndash" => Some("–".into()),
                    "hellip" => Some("…".into()),
                    "copy" => Some("©".into()),
                    "reg" => Some("®".into()),
                    "trade" => Some("™".into()),
                    "laquo" => Some("«".into()),
                    "raquo" => Some("»".into()),
                    _ => {
                        if let Some(hex) = entity
                            .strip_prefix("#x")
                            .or_else(|| entity.strip_prefix("#X"))
                        {
                            u32::from_str_radix(hex, 16)
                                .ok()
                                .and_then(char::from_u32)
                                .map(|c| c.to_string())
                        } else if let Some(dec) = entity.strip_prefix('#') {
                            dec.parse::<u32>()
                                .ok()
                                .and_then(char::from_u32)
                                .map(|c| c.to_string())
                        } else {
                            None
                        }
                    }
                };
                if let Some(d) = decoded {
                    out.push_str(&d);
                    i += rel + 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn css_color_to_hex(value: &str) -> Option<String> {
    let v = value.trim().trim_matches(['"', '\'']);
    if let Some(c) = parse_color_text(v) {
        let (r, g, b, _) = rgb888(c);
        return Some(format!("#{r:02X}{g:02X}{b:02X}"));
    }
    None
}

/// Convert clipboard HTML into a safe Pango-markup text document. Basic
/// structure (paragraphs, line breaks, lists, tables) and inline styling
/// (bold/italic/underline/strike/color/links) are preserved; scripts, styles
/// and unknown tags are stripped.
pub fn html_to_text(html: &str) -> HtmlText {
    // Strip HTML comments first.
    let mut cleaned = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        cleaned.push_str(&rest[..start]);
        if let Some(end) = rest[start + 4..].find("-->") {
            rest = &rest[start + 4 + end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    cleaned.push_str(rest);

    let bytes = cleaned.as_bytes();
    let mut i = 0usize;
    let mut markup = String::new();
    let mut plain = String::new();
    let mut stack: Vec<(String, String)> = Vec::new(); // (tag name, closing markup)
    let mut current_color: Option<String> = None;

    let add_text = |raw: &str, markup: &mut String, plain: &mut String| {
        let decoded = decode_entities(raw);
        // Collapse whitespace in normal flow.
        let mut text = String::with_capacity(decoded.len());
        let mut prev_space = plain.ends_with(' ') || plain.ends_with('\n') || plain.is_empty();
        for ch in decoded.chars() {
            if ch.is_whitespace() {
                if !prev_space {
                    text.push(' ');
                    prev_space = true;
                }
            } else {
                text.push(ch);
                prev_space = false;
            }
        }
        if !text.is_empty() {
            plain.push_str(&text);
            markup.push_str(&escape_markup(&text));
        }
    };
    let block_break = |markup: &mut String, plain: &mut String| {
        while plain.ends_with(' ') {
            plain.pop();
        }
        while markup.ends_with(' ') {
            markup.pop();
        }
        if !plain.is_empty() && !plain.ends_with('\n') {
            plain.push('\n');
            markup.push('\n');
        }
    };

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = cleaned[i..].find('>') else {
                add_text(&cleaned[i..], &mut markup, &mut plain);
                break;
            };
            let end = i + rel_end;
            let inner = cleaned[i + 1..end].trim();
            i = end + 1;
            if inner.is_empty() || inner.starts_with('!') || inner.starts_with('?') {
                continue;
            }
            let is_close = inner.starts_with('/');
            let body = if is_close {
                inner[1..].trim_start()
            } else {
                inner
            };
            let self_close = body.ends_with('/');
            let body = body.trim_end_matches('/').trim();
            let tag_end = body.find(|c: char| c.is_whitespace()).unwrap_or(body.len());
            let tag = body[..tag_end].to_ascii_lowercase();
            let attrs = body[tag_end..].trim();

            // Skip the content of script/style/head entirely.
            if !is_close && matches!(tag.as_str(), "script" | "style" | "head") && !self_close {
                let close_pat = format!("</{tag}");
                let lower_rest = cleaned[i..].to_ascii_lowercase();
                if let Some(pos) = lower_rest.find(&close_pat) {
                    let after = i + pos + close_pat.len();
                    if let Some(gt) = cleaned[after..].find('>') {
                        i = after + gt + 1;
                    } else {
                        i = cleaned.len();
                    }
                } else {
                    i = cleaned.len();
                }
                continue;
            }

            if is_close {
                if let Some(pos) = stack.iter().rposition(|(name, _)| *name == tag) {
                    while stack.len() > pos {
                        let (name, close) = stack.pop().unwrap();
                        markup.push_str(&close);
                        if name == "span-color" {
                            current_color = None;
                        }
                    }
                }
                if matches!(
                    tag.as_str(),
                    "p" | "div"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "li"
                        | "tr"
                        | "blockquote"
                        | "pre"
                        | "table"
                        | "ul"
                        | "ol"
                ) {
                    block_break(&mut markup, &mut plain);
                }
                continue;
            }

            match tag.as_str() {
                "br" | "hr" => {
                    if tag == "hr" {
                        block_break(&mut markup, &mut plain);
                        plain.push_str("────────\n");
                        markup.push_str("────────\n");
                    } else {
                        plain.push('\n');
                        markup.push('\n');
                    }
                }
                "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "pre"
                | "table" | "tr" | "ul" | "ol" => {
                    block_break(&mut markup, &mut plain);
                }
                "li" => {
                    block_break(&mut markup, &mut plain);
                    plain.push_str("• ");
                    markup.push_str("• ");
                }
                "td" | "th" => {
                    if !plain.is_empty() && !plain.ends_with('\n') && !plain.ends_with(' ') {
                        plain.push_str("  ");
                        markup.push_str("  ");
                    }
                }
                "b" | "strong" => {
                    markup.push_str("<b>");
                    stack.push(("b".into(), "</b>".into()));
                }
                "i" | "em" => {
                    markup.push_str("<i>");
                    stack.push(("i".into(), "</i>".into()));
                }
                "u" | "a" => {
                    markup.push_str("<u>");
                    stack.push(("u".into(), "</u>".into()));
                }
                "s" | "strike" | "del" => {
                    markup.push_str("<s>");
                    stack.push(("s".into(), "</s>".into()));
                }
                "code" | "tt" | "kbd" | "samp" => {
                    markup.push_str("<span font_family=\"monospace\">");
                    stack.push(("code".into(), "</span>".into()));
                }
                "span" | "font" | "mark" => {
                    let mut color = extract_html_color(attrs);
                    if color.is_none() && tag == "mark" {
                        color = Some("#FFF176".into());
                    }
                    if let Some(c) = color {
                        markup.push_str(&format!("<span foreground=\"{c}\">"));
                        stack.push(("span-color".into(), "</span>".into()));
                        let _ = &mut current_color;
                    } else {
                        stack.push(("span".into(), String::new()));
                    }
                }
                "img" => {
                    if let Some(alt) = extract_attr(attrs, "alt") {
                        add_text(&alt, &mut markup, &mut plain);
                    }
                }
                _ => {}
            }
            let _ = self_close;
            continue;
        }
        let next_lt = cleaned[i..]
            .find('<')
            .map(|p| i + p)
            .unwrap_or(cleaned.len());
        let chunk = &cleaned[i..next_lt];
        add_text(chunk, &mut markup, &mut plain);
        i = next_lt;
    }
    while let Some((_, close)) = stack.pop() {
        markup.push_str(&close);
    }

    // Normalize trailing spaces/newlines.
    let mut lines: Vec<String> = Vec::new();
    for raw in plain.split('\n') {
        let line = raw.trim_end().to_string();
        if line.trim().is_empty() {
            if !lines.is_empty() && lines.last().map(|l| !l.is_empty()).unwrap_or(false) {
                lines.push(String::new());
            }
        } else {
            lines.push(line);
        }
    }
    while lines.last().map(|l| l.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    let plain = lines.join("\n");
    // Rebuild markup newlines similarly (markup may contain tags around text).
    let markup = markup.trim().to_string();
    HtmlText { markup, plain }
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(pos) = lower[search..].find(name) {
        let at = search + pos;
        let before_ok = at == 0 || !lower.as_bytes()[at - 1].is_ascii_alphanumeric();
        let after = at + name.len();
        let after_ok = lower
            .as_bytes()
            .get(after)
            .map(|b| *b == b'=' || *b == b' ' || *b == b'\t' || *b == b'\n')
            .unwrap_or(false);
        if before_ok && after_ok {
            let rest = attrs[after..].trim_start();
            if let Some(eq) = rest.strip_prefix('=') {
                let val = eq.trim_start();
                if let Some(quote) = val.chars().next().filter(|c| *c == '"' || *c == '\'') {
                    if let Some(end) = val[1..].find(quote) {
                        return Some(val[1..1 + end].to_string());
                    }
                } else {
                    let end = val.find(|c: char| c.is_whitespace()).unwrap_or(val.len());
                    return Some(val[..end].to_string());
                }
            }
        }
        search = at + name.len();
    }
    None
}

fn extract_html_color(attrs: &str) -> Option<String> {
    if let Some(style) = extract_attr(attrs, "style") {
        for decl in style.split(';') {
            let mut kv = decl.splitn(2, ':');
            let key = kv.next()?.trim().to_ascii_lowercase();
            let val = kv.next()?.trim();
            if key == "color" || key == "background-color" || key == "background" {
                if let Some(hex) = css_color_to_hex(val) {
                    return Some(hex);
                }
            }
        }
    }
    extract_attr(attrs, "color").and_then(|v| css_color_to_hex(&v))
}

/// Render clipboard HTML as a rich text card pin.
pub fn html_card(html: &str, font_size: f64, dark: bool) -> crate::frame::Frame {
    let parsed = html_to_text(html);
    render_card(&parsed.markup, true, font_size, dark)
}

/// Append a rounded-rectangle sub-path.
pub fn rounded_rect_path(ctx: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    ctx.new_sub_path();
    ctx.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    ctx.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    ctx.arc(
        x + r,
        y + h - r,
        r,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
    );
    ctx.arc(
        x + r,
        y + r,
        r,
        std::f64::consts::PI,
        1.5 * std::f64::consts::PI,
    );
    ctx.close_path();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_and_draws() {
        let (w, h) = measure_text("Hello 世界", 18.0, false);
        assert!(w > 20.0 && h > 8.0, "unexpected size {w}x{h}");
        let card = text_card("你好，WayPin!\nsecond line", 16.0, false);
        assert!(card.width > 60 && card.height > 40);
    }

    #[test]
    fn parses_css_color_expressions() {
        let c = parse_color_text("#FF3B30").unwrap();
        assert!((c[0] - 1.0).abs() < 0.01 && c[2] < 0.3 && c[3] == 1.0);
        let short = parse_color_text("#0f8").unwrap();
        assert_eq!(rgb888(short), (0, 255, 136, 255));
        let rgba = parse_color_text("rgba(255, 59, 48, 0.5)").unwrap();
        assert_eq!(rgb888(rgba), (255, 59, 48, 128));
        let modern = parse_color_text("rgb(0 0 255 / 50%)").unwrap();
        assert_eq!(rgb888(modern), (0, 0, 255, 128));
        assert_eq!(parse_color_text("red").map(rgb888), Some((255, 0, 0, 255)));
        assert!(parse_color_text("not a color").is_none());
        let card = color_card(c, "#FF3B30", true);
        assert!(card.width > 300 && card.height > 100);
    }

    #[test]
    fn html_to_text_strips_scripts_and_keeps_basic_markup() {
        let html = r#"<html><head><style>p{color:red}</style><script>alert(1)</script></head>
            <body><h2>Hello &amp; 世界</h2><p><b>bold</b> and <i>italic</i> <span style="color:#00ff00">green</span></p>
            <ul><li>one</li><li>two</li></ul><img alt="pic"></body></html>"#;
        let doc = html_to_text(html);
        assert!(!doc.plain.contains("alert"), "script leaked: {}", doc.plain);
        assert!(
            !doc.plain.contains("color:red"),
            "style leaked: {}",
            doc.plain
        );
        assert!(doc.plain.contains("Hello & 世界"), "{}", doc.plain);
        assert!(doc.plain.contains("• one"), "{}", doc.plain);
        assert!(doc.plain.contains("pic"), "{}", doc.plain);
        assert!(doc.markup.contains("<b>bold</b>"), "{}", doc.markup);
        assert!(doc.markup.contains("<i>italic</i>"), "{}", doc.markup);
        assert!(
            doc.markup.contains("foreground=\"#00FF00\""),
            "{}",
            doc.markup
        );
        let card = html_card(html, 18.0, true);
        assert!(card.width > 120 && card.height > 90);
    }
}
