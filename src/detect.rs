//! Lightweight UI-element detection for screenshots.
//!
//! Snipaste highlights window/button rectangles under the cursor while
//! selecting a region. Doing full OCR / accessibility-tree inspection on
//! Wayland is not available to a layer-shell client, so we use an image
//! heuristic: extract strong colour edges, group connected edge pixels, and
//! keep components whose bounding box is outlined on all four sides
//! (rectangular UI controls, cards, windows) while rejecting text lines and
//! noisy photo regions. The result is a list of rectangles in the frame's
//! pixel coordinates; the overlay converts them to workspace coordinates.

use crate::frame::Frame;

pub type Rect = (f64, f64, f64, f64);

/// Detect candidate rectangular UI elements in `frame`.
/// Returned rectangles are `(x, y, w, h)` in frame pixels, sorted smallest
/// area first so hit-testing can pick the most specific element.
pub fn detect_ui_elements(frame: &Frame) -> Vec<Rect> {
    if frame.width < 16 || frame.height < 16 || frame.rgba.len() < 16 {
        return Vec::new();
    }
    let max_dim = frame.width.max(frame.height) as f64;
    let step = (max_dim / 1400.0).ceil().max(1.0) as u32;
    let w = (frame.width / step).max(1) as usize;
    let h = (frame.height / step).max(1) as usize;
    if w < 8 || h < 8 {
        return Vec::new();
    }
    let fw = frame.width as usize;

    // Luma sample grid.
    let mut luma = vec![0u8; w * h];
    for y in 0..h {
        let sy = ((y as u32 * step).min(frame.height - 1)) as usize;
        let row = sy * fw;
        for x in 0..w {
            let sx = ((x as u32 * step).min(frame.width - 1)) as usize;
            let p = (row + sx) * 4;
            let r = frame.rgba[p] as u32;
            let g = frame.rgba[p + 1] as u32;
            let b = frame.rgba[p + 2] as u32;
            luma[y * w + x] = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
        }
    }

    // Strong horizontal/vertical luminance edges.
    const THRESHOLD: i32 = 18;
    let mut edge = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let c = luma[y * w + x] as i32;
            let dx = if x + 1 < w {
                (luma[y * w + x + 1] as i32 - c).abs()
            } else {
                0
            };
            let dy = if y + 1 < h {
                (luma[(y + 1) * w + x] as i32 - c).abs()
            } else {
                0
            };
            if dx.max(dy) >= THRESHOLD {
                edge[y * w + x] = true;
            }
        }
    }

    // Connected components of edge pixels (8-neighbourhood).
    let mut visited = vec![false; w * h];
    let mut stack: Vec<usize> = Vec::new();
    let mut raw: Vec<(usize, usize, usize, usize, usize)> = Vec::new(); // minx,miny,maxx,maxy,count
    for start in 0..w * h {
        if !edge[start] || visited[start] {
            continue;
        }
        visited[start] = true;
        stack.push(start);
        let (mut minx, mut miny, mut maxx, mut maxy) = (usize::MAX, usize::MAX, 0usize, 0usize);
        let mut count = 0usize;
        while let Some(idx) = stack.pop() {
            let x = idx % w;
            let y = idx / w;
            minx = minx.min(x);
            miny = miny.min(y);
            maxx = maxx.max(x);
            maxy = maxy.max(y);
            count += 1;
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(h - 1);
            for ny in y0..=y1 {
                for nx in x0..=x1 {
                    let ni = ny * w + nx;
                    if edge[ni] && !visited[ni] {
                        visited[ni] = true;
                        stack.push(ni);
                    }
                }
            }
        }
        raw.push((minx, miny, maxx, maxy, count));
    }

    let at_edge = |x: usize, y: usize, edge: &[bool]| -> bool {
        // A border touching the screenshot edge is considered outlined there:
        // the compositor/desktop boundary itself supplies the visual edge.
        x == 0 || y == 0 || x + 1 == w || y + 1 == h || edge[y * w + x]
    };

    let mut out: Vec<Rect> = Vec::new();
    let total_w = frame.width as f64;
    let total_h = frame.height as f64;
    for (minx, miny, maxx, maxy, count) in raw {
        let bw = maxx - minx + 1;
        let bh = maxy - miny + 1;
        let rw = (bw as u32 * step) as f64;
        let rh = (bh as u32 * step) as f64;
        if rw < 24.0 || rh < 18.0 {
            continue;
        }
        if rw > total_w * 0.94 && rh > total_h * 0.94 {
            // The whole frame is never a helpful snap target.
            continue;
        }
        let aspect = rw / rh;
        if !(0.08..=25.0).contains(&aspect) {
            continue;
        }
        // A real rectangle's edge pixels concentrate along its outline.
        // Require most bounding-box pixels to sit in a 2px band, which
        // rejects text lines (glyph edges fill the interior, sparse sides).
        let band = 2usize;
        let mut inside_band = 0usize;
        for y in miny..=maxy {
            for x in minx..=maxx {
                let on_band =
                    x < minx + band || x + band > maxx || y < miny + band || y + band > maxy;
                if on_band && edge[y * w + x] {
                    inside_band += 1;
                }
            }
        }
        let band_area = (bw * bh) - (bw.saturating_sub(band * 2)) * (bh.saturating_sub(band * 2));
        if band_area == 0 || inside_band * 100 < band_area * 38 {
            continue;
        }
        if count * 100 < band_area * 30 {
            continue;
        }
        // Each side must be mostly covered, allowing for rounded corners.
        let mut top = 0usize;
        let mut bottom = 0usize;
        for x in minx..=maxx {
            if (miny..=(miny + band - 1).min(maxy)).any(|y| at_edge(x, y, &edge)) {
                top += 1;
            }
            if ((maxy + 1).saturating_sub(band).max(miny)..=maxy).any(|y| at_edge(x, y, &edge)) {
                bottom += 1;
            }
        }
        let mut left = 0usize;
        let mut right = 0usize;
        for y in miny..=maxy {
            if (minx..=(minx + band - 1).min(maxx)).any(|x| at_edge(x, y, &edge)) {
                left += 1;
            }
            if ((maxx + 1).saturating_sub(band).max(minx)..=maxx).any(|x| at_edge(x, y, &edge)) {
                right += 1;
            }
        }
        let top_f = top as f64 / bw as f64;
        let bottom_f = bottom as f64 / bw as f64;
        let left_f = left as f64 / bh as f64;
        let right_f = right as f64 / bh as f64;
        if top_f.max(bottom_f) < 0.45
            || top_f < 0.30
            || bottom_f < 0.30
            || left_f < 0.28
            || right_f < 0.28
        {
            continue;
        }
        let avg = (top_f + bottom_f + left_f + right_f) / 4.0;
        if avg < 0.55 {
            continue;
        }
        let rect = (
            (minx as u32 * step) as f64,
            (miny as u32 * step) as f64,
            rw,
            rh,
        );
        // Deduplicate near-identical boxes.
        if out.iter().any(|r| {
            (r.0 - rect.0).abs() <= step as f64 * 2.0
                && (r.1 - rect.1).abs() <= step as f64 * 2.0
                && (r.2 - rect.2).abs() <= step as f64 * 3.0
                && (r.3 - rect.3).abs() <= step as f64 * 3.0
        }) {
            continue;
        }
        out.push(rect);
    }
    out.sort_by(|a, b| (a.2 * a.3).total_cmp(&(b.2 * b.3)));
    out.truncate(512);
    out
}

/// Smallest detected element containing `(x, y)` (frame pixel coordinates).
pub fn hit_element(boxes: &[Rect], x: f64, y: f64) -> Option<Rect> {
    boxes
        .iter()
        .filter(|r| x >= r.0 && x <= r.0 + r.2 && y >= r.1 && y <= r.1 + r.3)
        .min_by(|a, b| {
            (a.2 * a.3)
                .total_cmp(&(b.2 * b.3))
                .then_with(|| a.0.total_cmp(&b.0))
        })
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(w: u32, h: u32, bg: [u8; 4]) -> Frame {
        Frame::new(w, h, bg.repeat((w * h) as usize)).unwrap()
    }

    fn fill_rect(frame: &mut Frame, x: u32, y: u32, w: u32, h: u32, color: [u8; 4]) {
        for yy in y..(y + h).min(frame.height) {
            for xx in x..(x + w).min(frame.width) {
                let i = ((yy * frame.width + xx) * 4) as usize;
                frame.rgba[i..i + 4].copy_from_slice(&color);
            }
        }
    }

    #[test]
    fn detects_button_rectangle_and_ignores_flat_photo() {
        let mut f = canvas(640, 400, [38, 42, 50, 255]);
        fill_rect(&mut f, 80, 100, 140, 40, [232, 236, 242, 255]);
        fill_rect(&mut f, 400, 220, 200, 120, [70, 110, 160, 255]);
        // Text-like dark bars inside the first button; must not eat the box.
        for i in 0..5 {
            fill_rect(&mut f, 92 + i * 22, 114, 12, 12, [20, 22, 26, 255]);
        }
        let boxes = detect_ui_elements(&f);
        let hit_btn = hit_element(&boxes, 150.0, 120.0);
        assert!(hit_btn.is_some(), "button not detected; boxes={boxes:?}");
        let (x, y, w, h) = hit_btn.unwrap();
        assert!((x - 80.0).abs() <= 2.0, "x={x}");
        assert!((y - 100.0).abs() <= 2.0, "y={y}");
        assert!((w - 140.0).abs() <= 3.0, "w={w}");
        assert!((h - 40.0).abs() <= 3.0, "h={h}");
        // Both sharp rectangles are valid UI-like boxes.
        let hit_card = hit_element(&boxes, 500.0, 280.0);
        assert!(hit_card.is_some(), "card not detected; boxes={boxes:?}");
        let (cx, cy, cw, ch) = hit_card.unwrap();
        assert!(
            (cx - 400.0).abs() <= 2.0 && (cy - 220.0).abs() <= 2.0,
            "{hit_card:?}"
        );
        assert!(
            (cw - 200.0).abs() <= 3.0 && (ch - 120.0).abs() <= 3.0,
            "{hit_card:?}"
        );
        // Empty desktop area has no candidate box.
        assert!(hit_element(&boxes, 300.0, 370.0).is_none());
        // A smooth gradient (photo sky) is not boxed into fake controls.
        let mut g = canvas(320, 200, [0, 0, 0, 255]);
        for y in 0..200u32 {
            let v = (y * 255 / 200) as u8;
            fill_rect(&mut g, 0, y, 320, 1, [v, v, v, 255]);
        }
        assert!(detect_ui_elements(&g).is_empty());
    }

    #[test]
    fn text_lines_are_not_reported_as_ui_boxes() {
        let mut f = canvas(400, 200, [250, 250, 250, 255]);
        // Simulate a line of glyphs: small vertical strokes with gaps.
        for i in 0..12 {
            fill_rect(&mut f, 40 + i * 20, 60, 8, 18, [20, 20, 20, 255]);
        }
        let boxes = detect_ui_elements(&f);
        let hit = hit_element(&boxes, 100.0, 68.0);
        if let Some((_, _, w, h)) = hit {
            assert!(h >= 18.0 && w >= 24.0);
            // Text blocks should not masquerade as a big control box.
            assert!(!(w > 200.0 && h < 24.0), "text line detected: {hit:?}");
        }
    }

    #[test]
    fn empty_frame_has_no_elements() {
        let f = canvas(64, 64, [10, 10, 10, 255]);
        assert!(detect_ui_elements(&f).is_empty());
    }

    #[test]
    fn hit_element_prefers_smallest_containing() {
        let boxes = vec![(0.0, 0.0, 300.0, 200.0), (20.0, 30.0, 60.0, 24.0)];
        assert_eq!(
            hit_element(&boxes, 40.0, 40.0),
            Some((20.0, 30.0, 60.0, 24.0))
        );
        assert_eq!(
            hit_element(&boxes, 200.0, 100.0),
            Some((0.0, 0.0, 300.0, 200.0))
        );
        assert_eq!(hit_element(&boxes, 500.0, 500.0), None);
    }
}
