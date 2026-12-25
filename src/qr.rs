//! QR code recognition powered by the pure-Rust `rqrr` crate.
//!
//! Decoding is fully local and synchronous. Callers pass a `Frame` (RGBA);
//! we composite onto white, convert to luma, run detection at native scale
//! and — when nothing was found and the image is small enough — retry once
//! at 2× so tiny QR codes (e.g. 40 px in a corner) still decode.

use crate::frame::Frame;
use anyhow::{Context, Result, anyhow, bail};
use std::process::{Command, Stdio};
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

/// Return the decoded payloads that look like web links (http/https only).
pub fn web_urls(hits: &[QrHit]) -> Vec<String> {
    let mut out = Vec::new();
    for h in hits {
        let t = h.text.trim();
        let lower = t.to_ascii_lowercase();
        if (lower.starts_with("http://") || lower.starts_with("https://"))
            && !t.chars().any(|c| c.is_control())
            && !out.contains(&t.to_string())
        {
            out.push(t.to_string());
        }
    }
    out
}

/// Launch `url` with the configured opener command (default `xdg-open`).
///
/// The command string is split on ASCII whitespace into program + fixed
/// arguments; the URL is appended as one final argument (never passed through
/// a shell, so arbitrary payload text cannot inject commands). The child is
/// spawned detached and reaped on a short-lived helper thread.
pub fn open_url(url: &str, opener: &str) -> Result<()> {
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        bail!("只支持用浏览器打开 http/https 链接");
    }
    if url.chars().any(|c| c.is_control()) {
        bail!("链接包含控制字符，已拒绝打开");
    }
    let cmd = opener.trim();
    let cmd = if cmd.is_empty() { "xdg-open" } else { cmd };
    let mut parts = cmd.split_whitespace();
    let prog = parts.next().ok_or_else(|| anyhow!("打开链接的命令为空"))?;
    let mut child = Command::new(prog)
        .args(parts)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("启动浏览器命令失败: {cmd}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Open every http(s) link among `hits`; returns (opened, errors).
pub fn open_hits(hits: &[QrHit], opener: &str) -> (Vec<String>, Vec<String>) {
    let mut opened = Vec::new();
    let mut errors = Vec::new();
    for url in web_urls(hits) {
        match open_url(&url, opener) {
            Ok(()) => opened.push(url),
            Err(e) => errors.push(format!("{url}: {e:#}")),
        }
    }
    (opened, errors)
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
    fn web_urls_filters_non_links_and_dupes() {
        let hits = vec![
            QrHit { text: "https://example.com/a".into(), x: 0, y: 0, width: 1, height: 1, version: 1, ecc_level: 0 },
            QrHit { text: "plain text".into(), x: 0, y: 0, width: 1, height: 1, version: 1, ecc_level: 0 },
            QrHit { text: "http://example.com/b".into(), x: 0, y: 0, width: 1, height: 1, version: 1, ecc_level: 0 },
            QrHit { text: "https://example.com/a".into(), x: 0, y: 0, width: 1, height: 1, version: 1, ecc_level: 0 },
            QrHit { text: "javascript:alert(1)".into(), x: 0, y: 0, width: 1, height: 1, version: 1, ecc_level: 0 },
        ];
        assert_eq!(web_urls(&hits), vec!["https://example.com/a", "http://example.com/b"]);
    }

    #[test]
    fn open_url_rejects_non_web_schemes() {
        assert!(open_url("file:///etc/passwd", "true").is_err());
        assert!(open_url("javascript:alert(1)", "true").is_err());
        assert!(open_url("https://example.com", "true").is_ok());
    }

    #[test]
    fn blank_frame_has_no_qr() {
        let frame = Frame::new(64, 64, vec![255; 64 * 64 * 4]).unwrap();
        assert!(scan_frame(&frame).is_empty());
        assert!(recognize_frame(&frame).is_err());
    }
}
