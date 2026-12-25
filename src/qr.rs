//! QR code recognition powered by the pure-Rust `rqrr` crate.
//!
//! Decoding is fully local and synchronous. Callers pass a `Frame` (RGBA);
//! we composite onto white, convert to luma, run detection at native scale
//! and — when nothing was found and the image is small enough — retry once
//! at 2× so tiny QR codes (e.g. 40 px in a corner) still decode.

use crate::frame::Frame;
use anyhow::{Context, Result, bail};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct QrHit {
    /// Decoded payload (URL, text, Wi-Fi config, …).
    pub text: String,
    /// Bounding box of the QR code in image pixels.
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// QR version (1–40) and error-correction level (0–3).
    pub version: u8,
    pub ecc_level: u16,
}

/// Convert RGBA frame to grayscale, compositing any transparency onto white
/// (QR detectors expect dark modules on a light background).
fn to_gray(frame: &Frame) -> image::GrayImage {
    let mut out = image::GrayImage::new(frame.width, frame.height);
    for (px, rgba) in out.as_mut().chunks_exact_mut(1).zip(frame.rgba.chunks_exact(4)) {
        let a = rgba[3] as u32;
        let blend = |c: u8| -> u32 {
            (c as u32 * a + 255 * (255 - a) + 127) / 255
        };
        let r = blend(rgba[0]);
        let g = blend(rgba[1]);
        let b = blend(rgba[2]);
        let y = (299 * r + 587 * g + 114 * b + 500) / 1000;
        px[0] = y.min(255) as u8;
    }
    out
}

fn scan_gray(gray: &image::GrayImage, scale: u32) -> Vec<QrHit> {
    let mut prepared = rqrr::PreparedImage::prepare(gray.clone());
    let grids = prepared.detect_grids();
    let mut hits = Vec::new();
    for grid in grids {
        let Ok((meta, text)) = grid.decode() else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        let (mut min_x, mut min_y) = (i32::MAX, i32::MAX);
        let (mut max_x, mut max_y) = (i32::MIN, i32::MIN);
        for p in &grid.bounds {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        let sw = (gray.width() - 1).max(0) as i32;
        let sh = (gray.height() - 1).max(0) as i32;
        let x0 = (min_x.clamp(0, sw) as u32) / scale;
        let y0 = (min_y.clamp(0, sh) as u32) / scale;
        let x1 = (max_x.clamp(0, sw) as u32) / scale;
        let y1 = (max_y.clamp(0, sh) as u32) / scale;
        let (x, y) = (x0.min(x1), y0.min(y1));
        let (w, h) = (
            (x1.abs_diff(x0)).max(1),
            (y1.abs_diff(y0)).max(1),
        );
        if hits.iter().any(|h: &QrHit| h.text == text && h.x.abs_diff(x) < 4 && h.y.abs_diff(y) < 4)
        {
            continue;
        }
        hits.push(QrHit {
            text,
            x,
            y,
            width: w,
            height: h,
            version: meta.version.0 as u8,
            ecc_level: meta.ecc_level,
        });
    }
    hits
}

/// Detect and decode every QR code in `frame`. Returns an empty vector when
/// no QR code is found.
pub fn scan_frame(frame: &Frame) -> Vec<QrHit> {
    if frame.width == 0 || frame.height == 0 {
        return Vec::new();
    }
    let gray = to_gray(frame);
    let hits = scan_gray(&gray, 1);
    if !hits.is_empty() {
        return hits;
    }
    // Fallback: upscale 2× for small images so miniature codes decode.
    if frame.width <= 1600 && frame.height <= 1600 && frame.width >= 40 && frame.height >= 40 {
        let (w, h) = (frame.width * 2, frame.height * 2);
        let up = image::imageops::resize(
            &gray,
            w,
            h,
            image::imageops::FilterType::Triangle,
        );
        return scan_gray(&up, 2);
    }
    Vec::new()
}

/// Decode PNG bytes and scan for QR codes.
pub fn scan_png(png: &[u8]) -> Result<Vec<QrHit>> {
    let frame = Frame::from_encoded(png).context("解码图片失败")?;
    Ok(scan_frame(&frame))
}

/// Scan a frame and join payloads with newlines; errors when none found.
pub fn recognize_frame(frame: &Frame) -> Result<String> {
    let hits = scan_frame(frame);
    if hits.is_empty() {
        bail!("未识别到二维码");
    }
    Ok(hits
        .iter()
        .map(|h| h.text.as_str())
        .collect::<Vec<_>>()
        .join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qr_fixture() -> Frame {
        // Build a minimal QR with rqrr's sibling encoder? Not available, so
        // synthesize one by rendering a known payload matrix via a hand-rolled
        // version-1 QR? Instead embed a tiny pre-generated PNG (see tests).
        Frame::from_encoded(include_bytes!("../tests/data/qr_hello.png"))
            .expect("decode qr fixture")
    }

    #[test]
    fn scans_embedded_qr() {
        let frame = qr_fixture();
        let hits = scan_frame(&frame);
        assert!(!hits.is_empty(), "expected at least one QR");
        assert_eq!(hits[0].text, "https://github.com/leebro7/WayPin");
        assert!(hits[0].width >= 20 && hits[0].height >= 20);
    }

    #[test]
    fn blank_frame_has_no_qr() {
        let frame = Frame::new(64, 64, vec![255; 64 * 64 * 4]).unwrap();
        assert!(scan_frame(&frame).is_empty());
        assert!(recognize_frame(&frame).is_err());
    }
}
