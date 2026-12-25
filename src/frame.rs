//! A simple RGBA8888 image buffer plus conversions to/from Cairo surfaces and
//! common on-disk formats.

use anyhow::{Context, Result, anyhow};
use cairo::{Context as CairoContext, Format, ImageSurface};
use image::ImageEncoder;
use std::io::Cursor;
use std::path::Path;

/// Unpremultiplied RGBA8888, row-major, `width * height * 4` bytes.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

/// Whether `bytes` starts with a GIF87a / GIF89a signature.
pub fn is_gif(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

impl Frame {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self> {
        if rgba.len() != width as usize * height as usize * 4 {
            return Err(anyhow!(
                "bad frame buffer: {}x{} needs {} bytes, got {}",
                width,
                height,
                width as usize * height as usize * 4,
                rgba.len()
            ));
        }
        Ok(Frame {
            width,
            height,
            rgba,
        })
    }

    /// Decode PNG/JPEG/WebP/... bytes into a frame.
    pub fn from_encoded(bytes: &[u8]) -> Result<Self> {
        let img = image::load_from_memory(bytes).context("decoding image")?;
        let rgba = img.to_rgba8();
        Ok(Frame {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        })
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_encoded(&bytes)
    }

    /// Decode every frame of an animated GIF, returning `(frame, delay_ms)`.
    /// Returns an error for non-GIF input (so callers can fall back to the
    /// still-image decoders) or for a malformed GIF.
    pub fn gif_frames(bytes: &[u8]) -> Result<Vec<(Frame, u32)>> {
        use image::AnimationDecoder;
        if !is_gif(bytes) {
            return Err(anyhow!("not a GIF stream"));
        }
        let decoder =
            image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).context("decoding GIF")?;
        let frames = decoder
            .into_frames()
            .collect_frames()
            .context("reading GIF frames")?;
        if frames.is_empty() {
            return Err(anyhow!("GIF has no frames"));
        }
        let mut out = Vec::with_capacity(frames.len());
        for f in frames {
            let (num, den) = f.delay().numer_denom_ms();
            let delay = if den == 0 { 100 } else { num / den };
            let delay = delay.clamp(20, 10_000);
            let buf = f.into_buffer();
            let frame = Frame {
                width: buf.width(),
                height: buf.height(),
                rgba: buf.into_raw(),
            };
            out.push((frame, delay));
        }
        Ok(out)
    }

    /// Convert from raw bytes described by KWin ScreenShot2 results:
    /// QImage::Format values with their natural byte layout.
    pub fn from_qimage(
        format: u32,
        width: u32,
        height: u32,
        stride: u32,
        data: &[u8],
    ) -> Result<Self> {
        let w = width as usize;
        let h = height as usize;
        let stride = stride as usize;
        if data.len() < stride * h {
            return Err(anyhow!(
                "short image buffer: {} bytes for stride {} x {}",
                data.len(),
                stride,
                h
            ));
        }
        let mut rgba = vec![0u8; w * h * 4];
        match format {
            // Format_RGB32 = 4, Format_ARGB32 = 5, Format_ARGB32_Premultiplied = 6
            // All three are 0xAARRGGBB stored as B,G,R,A in memory on little endian.
            4 | 5 | 6 => {
                let premul = format == 6;
                for y in 0..h {
                    let row = &data[y * stride..y * stride + w * 4];
                    let out = &mut rgba[y * w * 4..(y + 1) * w * 4];
                    for x in 0..w {
                        let b = row[x * 4] as u32;
                        let g = row[x * 4 + 1] as u32;
                        let r = row[x * 4 + 2] as u32;
                        let a = if format == 4 {
                            255
                        } else {
                            row[x * 4 + 3] as u32
                        };
                        let (r, g, b) = if premul && a != 0 && a != 255 {
                            (
                                (r * 255 / a).min(255),
                                (g * 255 / a).min(255),
                                (b * 255 / a).min(255),
                            )
                        } else {
                            (r, g, b)
                        };
                        out[x * 4] = r as u8;
                        out[x * 4 + 1] = g as u8;
                        out[x * 4 + 2] = b as u8;
                        out[x * 4 + 3] = a as u8;
                    }
                }
            }
            // Format_RGB888 = 13
            13 => {
                for y in 0..h {
                    let row = &data[y * stride..y * stride + w * 3];
                    let out = &mut rgba[y * w * 4..(y + 1) * w * 4];
                    for x in 0..w {
                        out[x * 4] = row[x * 3];
                        out[x * 4 + 1] = row[x * 3 + 1];
                        out[x * 4 + 2] = row[x * 3 + 2];
                        out[x * 4 + 3] = 255;
                    }
                }
            }
            // Format_RGBA8888 = 17, Format_RGBA8888_Premultiplied = 18
            17 | 18 => {
                let premul = format == 18;
                for y in 0..h {
                    let row = &data[y * stride..y * stride + w * 4];
                    let out = &mut rgba[y * w * 4..(y + 1) * w * 4];
                    for x in 0..w {
                        let r = row[x * 4] as u32;
                        let g = row[x * 4 + 1] as u32;
                        let b = row[x * 4 + 2] as u32;
                        let a = row[x * 4 + 3] as u32;
                        let (r, g, b) = if premul && a != 0 && a != 255 {
                            (
                                (r * 255 / a).min(255),
                                (g * 255 / a).min(255),
                                (b * 255 / a).min(255),
                            )
                        } else {
                            (r, g, b)
                        };
                        out[x * 4] = r as u8;
                        out[x * 4 + 1] = g as u8;
                        out[x * 4 + 2] = b as u8;
                        out[x * 4 + 3] = a as u8;
                    }
                }
            }
            // Format_RGBX8888 = 16
            16 => {
                for y in 0..h {
                    let row = &data[y * stride..y * stride + w * 4];
                    let out = &mut rgba[y * w * 4..(y + 1) * w * 4];
                    for x in 0..w {
                        out[x * 4] = row[x * 4];
                        out[x * 4 + 1] = row[x * 4 + 1];
                        out[x * 4 + 2] = row[x * 4 + 2];
                        out[x * 4 + 3] = 255;
                    }
                }
            }
            // Format_BGR888 = 14
            14 => {
                for y in 0..h {
                    let row = &data[y * stride..y * stride + w * 3];
                    let out = &mut rgba[y * w * 4..(y + 1) * w * 4];
                    for x in 0..w {
                        out[x * 4] = row[x * 3 + 2];
                        out[x * 4 + 1] = row[x * 3 + 1];
                        out[x * 4 + 2] = row[x * 3];
                        out[x * 4 + 3] = 255;
                    }
                }
            }
            other => return Err(anyhow!("unsupported QImage format {other}")),
        }
        Ok(Frame {
            width,
            height,
            rgba,
        })
    }

    pub fn pixel(&self, x: i64, y: i64) -> [u8; 4] {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            return [0, 0, 0, 0];
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    /// Crop to `(x, y, w, h)` in pixels, clamped to the image bounds.
    pub fn crop(&self, x: i64, y: i64, w: u32, h: u32) -> Frame {
        let x0 = x.clamp(0, self.width as i64) as u32;
        let y0 = y.clamp(0, self.height as i64) as u32;
        let x1 = (x + w as i64).clamp(0, self.width as i64) as u32;
        let y1 = (y + h as i64).clamp(0, self.height as i64) as u32;
        let cw = x1.saturating_sub(x0).max(1);
        let ch = y1.saturating_sub(y0).max(1);
        let mut out = vec![0u8; cw as usize * ch as usize * 4];
        for row in 0..ch {
            let sy = (y0 + row).min(self.height.saturating_sub(1)) as usize;
            let sx = x0.min(self.width.saturating_sub(1)) as usize;
            let src_start = (sy * self.width as usize + sx) * 4;
            let dst_start = row as usize * cw as usize * 4;
            out[dst_start..dst_start + cw as usize * 4]
                .copy_from_slice(&self.rgba[src_start..src_start + cw as usize * 4]);
        }
        Frame {
            width: cw,
            height: ch,
            rgba: out,
        }
    }

    /// Resize using a Lanczos filter (used for thumbnails).
    pub fn resize(&self, nw: u32, nh: u32) -> Frame {
        let img = image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone())
            .expect("frame buffer size already validated");
        let resized = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Lanczos3);
        Frame {
            width: nw,
            height: nh,
            rgba: resized.into_raw(),
        }
    }

    /// Convert to a Cairo ARGB32 (premultiplied) image surface.
    pub fn to_cairo(&self) -> Result<ImageSurface> {
        let mut buf = vec![0u8; self.width as usize * self.height as usize * 4];
        for (src, dst) in self.rgba.chunks_exact(4).zip(buf.chunks_exact_mut(4)) {
            let a = src[3] as u32;
            dst[0] = ((src[2] as u32 * a + 127) / 255) as u8;
            dst[1] = ((src[1] as u32 * a + 127) / 255) as u8;
            dst[2] = ((src[0] as u32 * a + 127) / 255) as u8;
            dst[3] = src[3];
        }
        let mut surface =
            ImageSurface::create(Format::ARgb32, self.width as i32, self.height as i32)
                .context("creating cairo image surface")?;
        {
            let stride = surface.stride() as usize;
            let mut data = surface
                .data()
                .map_err(|e| anyhow!("surface borrow: {e:?}"))?;
            if stride == self.width as usize * 4 {
                data.copy_from_slice(&buf);
            } else {
                for y in 0..self.height as usize {
                    let src = &buf[y * self.width as usize * 4..(y + 1) * self.width as usize * 4];
                    data[y * stride..y * stride + src.len()].copy_from_slice(src);
                }
            }
        }
        surface.mark_dirty();
        Ok(surface)
    }

    /// Read back a Cairo ARGB32 surface into an unpremultiplied RGBA frame.
    pub fn from_cairo(surface: &mut ImageSurface) -> Result<Frame> {
        surface.flush();
        let w = surface.width() as u32;
        let h = surface.height() as u32;
        let stride = surface.stride() as usize;
        let data = surface
            .data()
            .map_err(|e| anyhow!("surface borrow: {e:?}"))?;
        let mut rgba = vec![0u8; w as usize * h as usize * 4];
        for y in 0..h as usize {
            let row = &data[y * stride..y * stride + w as usize * 4];
            let out = &mut rgba[y * w as usize * 4..(y + 1) * w as usize * 4];
            for x in 0..w as usize {
                let b = row[x * 4] as u32;
                let g = row[x * 4 + 1] as u32;
                let r = row[x * 4 + 2] as u32;
                let a = row[x * 4 + 3] as u32;
                let (r, g, b) = if a == 0 {
                    (0, 0, 0)
                } else if a == 255 {
                    (r, g, b)
                } else {
                    (
                        (r * 255 / a).min(255),
                        (g * 255 / a).min(255),
                        (b * 255 / a).min(255),
                    )
                };
                out[x * 4] = r as u8;
                out[x * 4 + 1] = g as u8;
                out[x * 4 + 2] = b as u8;
                out[x * 4 + 3] = a as u8;
            }
        }
        Ok(Frame {
            width: w,
            height: h,
            rgba,
        })
    }

    /// Encode as PNG.
    pub fn to_png(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let enc = image::codecs::png::PngEncoder::new_with_quality(
            &mut out,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        );
        enc.write_image(
            &self.rgba,
            self.width,
            self.height,
            image::ExtendedColorType::Rgba8,
        )
        .context("encoding png")?;
        Ok(out)
    }

    /// Encode as PNG, JPEG or WebP.
    pub fn encode(&self, format: &str, quality: u8) -> Result<Vec<u8>> {
        match format.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => {
                let mut out = Vec::new();
                let q = quality.clamp(1, 100);
                // JPEG has no alpha: flatten onto white.
                let rgb: Vec<u8> = self
                    .rgba
                    .chunks_exact(4)
                    .flat_map(|p| {
                        let a = p[3] as u32;
                        [
                            ((p[0] as u32 * a + 255 * (255 - a)) / 255) as u8,
                            ((p[1] as u32 * a + 255 * (255 - a)) / 255) as u8,
                            ((p[2] as u32 * a + 255 * (255 - a)) / 255) as u8,
                        ]
                    })
                    .collect();
                let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q);
                enc.write_image(
                    &rgb,
                    self.width,
                    self.height,
                    image::ExtendedColorType::Rgb8,
                )
                .context("encoding jpeg")?;
                Ok(out)
            }
            "webp" => {
                let mut out = Vec::new();
                let enc = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
                enc.write_image(
                    &self.rgba,
                    self.width,
                    self.height,
                    image::ExtendedColorType::Rgba8,
                )
                .context("encoding webp")?;
                Ok(out)
            }
            "bmp" => {
                let mut out = Vec::new();
                let mut enc = image::codecs::bmp::BmpEncoder::new(&mut out);
                enc.encode(
                    &self.rgba,
                    self.width,
                    self.height,
                    image::ExtendedColorType::Rgba8,
                )
                .context("encoding bmp")?;
                Ok(out)
            }
            _ => self.to_png(),
        }
    }

    /// Encode and write to disk, creating parent directories as needed.
    pub fn save(&self, path: &Path, format: &str, quality: u8) -> Result<()> {
        let bytes = self.encode(format, quality)?;
        crate::config::write_file_atomic(path, &bytes)
    }

    pub fn to_rgba_image(&self) -> image::RgbaImage {
        image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone())
            .expect("frame buffer size already validated")
    }
}

/// Draw an RGBA frame into a Cairo context at the current transform (nearest
/// neighbour for crisp pixels).
pub fn paint_frame(ctx: &CairoContext, frame: &Frame) -> Result<()> {
    let surface = frame.to_cairo()?;
    ctx.save();
    ctx.set_source_surface(&surface, 0.0, 0.0)?;
    ctx.source().set_filter(cairo::Filter::Nearest);
    ctx.paint();
    ctx.restore();
    Ok(())
}

/// Encode a single pixel as `#RRGGBB`.
pub fn hex(p: [u8; 4]) -> String {
    format!("#{:02X}{:02X}{:02X}", p[0], p[1], p[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cairo_roundtrip() {
        let f = Frame::new(4, 2, vec![10, 20, 30, 255, 200, 100, 50, 128].repeat(4)).unwrap();
        let mut s = f.to_cairo().unwrap();
        let g = Frame::from_cairo(&mut s).unwrap();
        assert_eq!(g.width, 4);
        assert_eq!(&g.rgba[0..4], &[10, 20, 30, 255]);
        // alpha 128 roundtrip allows small rounding error
        assert!((g.rgba[4] as i32 - 200).abs() <= 2);
        assert_eq!(g.rgba[7], 128);
    }

    #[test]
    fn crop_and_pixel() {
        let f = Frame::new(3, 3, (0..36).map(|v| v as u8).collect()).unwrap();
        assert_eq!(f.pixel(1, 1), [16, 17, 18, 19]);
        let c = f.crop(1, 1, 2, 2);
        assert_eq!(c.width, 2);
        assert_eq!(c.pixel(0, 0), [16, 17, 18, 19]);
    }

    #[test]
    fn qimage_bgra() {
        // 1x1 Format_ARGB32_Premultiplied: B=50 G=100 R=150 A=255
        let f = Frame::from_qimage(6, 1, 1, 4, &[50, 100, 150, 255]).unwrap();
        assert_eq!(f.pixel(0, 0), [150, 100, 50, 255]);
    }

    #[test]
    fn gif_frames_decode_all_frames() {
        let mut out = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
            let red = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
            let blue = image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 0, 255, 255]));
            enc.encode_frame(image::Frame::new(red)).unwrap();
            enc.encode_frame(image::Frame::new(blue)).unwrap();
        }
        let frames = Frame::gif_frames(&out).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].0.width, 4);
        assert_eq!(frames[0].0.pixel(0, 0), [255, 0, 0, 255]);
        assert_eq!(frames[1].0.pixel(0, 0), [0, 0, 255, 255]);
        assert!(Frame::gif_frames(&[0u8; 16]).is_err());
    }

    #[test]
    fn png_roundtrip() {
        let f = Frame::new(2, 2, vec![255; 16]).unwrap();
        let png = f.to_png().unwrap();
        let g = Frame::from_encoded(&png).unwrap();
        assert_eq!(g.width, 2);
        assert_eq!(g.rgba, f.rgba);
    }
}
