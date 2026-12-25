//! Clipboard access through `wlr-data-control` / `ext-data-control`
//! (implemented by KWin on Plasma 6).

use anyhow::{Context, Result, anyhow};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;
use wl_clipboard_rs::copy::{MimeType as CopyMime, Options, Source};
use wl_clipboard_rs::paste::{self, ClipboardType, MimeType as PasteMime, Seat};

/// Put image bytes on the regular clipboard under the given MIME type
/// (e.g. `image/png`, `image/gif`).
pub fn copy_image(bytes: &[u8], mime: &str) -> Result<()> {
    Options::new()
        .copy(
            Source::Bytes(bytes.to_vec().into_boxed_slice()),
            CopyMime::Specific(mime.to_string().into()),
        )
        .with_context(|| format!("copying {mime} to clipboard"))
}

/// Put PNG bytes on the regular clipboard as `image/png`.
pub fn copy_png(png: &[u8]) -> Result<()> {
    copy_image(png, "image/png")
}

/// File extension for a clipboard image MIME type (defaults to png).
pub fn ext_for_mime(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/gif" => "gif",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        _ => "png",
    }
}

/// Put text on the clipboard (offers the usual UTF-8 text MIME types).
pub fn copy_text(text: &str) -> Result<()> {
    let mut opts = Options::new();
    opts.trim_newline(false);
    opts.copy(
        Source::Bytes(text.as_bytes().to_vec().into_boxed_slice()),
        CopyMime::Text,
    )
    .context("copying text to clipboard")
}

/// Put text on the clipboard and keep a detached helper process alive to
/// serve clipboard requests after a short-lived CLI process exits.
///
/// `wl-clipboard-rs` without `foreground(true)` serves requests on a thread
/// that dies with the calling process, so a `waypin upload` CLI invocation
/// would silently lose the copied link. The helper is the same binary running
/// the hidden `__clipboard-hold-text` command in its own session.
pub fn copy_text_detached(text: &str) -> Result<()> {
    let exe = crate::config::current_exe();
    let mut cmd = Command::new(&exe);
    cmd.arg("__clipboard-hold-text")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动剪贴板助手失败: {}", exe.display()))?;
    {
        let mut stdin = child.stdin.take().context("打开剪贴板助手输入失败")?;
        stdin
            .write_all(text.as_bytes())
            .context("写入剪贴板助手失败")?;
    }
    // Give the helper a moment to claim the selection before the CLI exits.
    std::thread::sleep(Duration::from_millis(80));
    Ok(())
}

/// Hidden helper process: read UTF-8 text from stdin and serve it as the
/// clipboard owner in the foreground until another client replaces it.
pub fn hold_text_from_stdin() -> Result<()> {
    let mut text = Vec::new();
    std::io::stdin()
        .read_to_end(&mut text)
        .context("读取剪贴板助手输入失败")?;
    let text = String::from_utf8_lossy(&text).into_owned();
    let mut opts = Options::new();
    opts.trim_newline(false);
    opts.foreground(true);
    opts.copy(
        Source::Bytes(text.into_bytes().into_boxed_slice()),
        CopyMime::Text,
    )
    .context("serving clipboard text")?;
    Ok(())
}

/// MIME types currently offered by the clipboard.
pub fn mime_types() -> Vec<String> {
    paste::get_mime_types_ordered(ClipboardType::Regular, Seat::Unspecified).unwrap_or_default()
}

fn read_offer(mime: PasteMime<'_>) -> Result<Vec<u8>> {
    let (mut pipe, _actual) = paste::get_contents(ClipboardType::Regular, Seat::Unspecified, mime)
        .context("reading clipboard")?;
    let mut buf = Vec::new();
    pipe.read_to_end(&mut buf)
        .context("draining clipboard pipe")?;
    Ok(buf)
}

/// Read UTF-8 text from the clipboard, if any.
pub fn paste_text() -> Result<String> {
    let bytes = read_offer(PasteMime::Text).context("no text on clipboard")?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Read `text/html` from the clipboard, if the owner offers it.
pub fn paste_html() -> Result<String> {
    let bytes = read_offer(PasteMime::Specific("text/html")).context("no HTML on clipboard")?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Read raw image bytes (and the MIME type they were read as) from the
/// clipboard: PNG, GIF, WebP, JPEG or any other advertised `image/*` type.
pub fn paste_image_raw() -> Result<(Vec<u8>, String)> {
    let types = mime_types();
    let candidates = [
        "image/gif",
        "image/png",
        "image/webp",
        "image/jpeg",
        "image/bmp",
        "image/tiff",
        "image/x-wayland-screenshot",
    ];
    let mime: &str = match candidates.iter().find(|c| types.iter().any(|t| t == *c)) {
        Some(m) => m,
        None => types
            .iter()
            .find(|t| t.starts_with("image/"))
            .map(|s| s.as_str())
            .ok_or_else(|| anyhow!("clipboard has no image (offered: {})", types.join(", ")))?,
    };
    let bytes = read_offer(PasteMime::Specific(mime))?;
    Ok((bytes, mime.to_string()))
}

/// Read an image from the clipboard (PNG or any decodable image MIME type).
/// Animated GIFs decode to their first frame here; `pin_from_clipboard`
/// uses `paste_image_raw` directly to keep every GIF frame.
pub fn paste_image_frame() -> Result<crate::frame::Frame> {
    let (bytes, mime) = paste_image_raw()?;
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        if let Ok(mut frames) = crate::frame::Frame::gif_frames(&bytes) {
            if let Some((frame, _)) = frames.drain(..).next() {
                return Ok(frame);
            }
        }
    }
    crate::frame::Frame::from_encoded(&bytes)
        .with_context(|| format!("decoding clipboard image ({mime})"))
}

/// Read an image from the clipboard (PNG or any decodable image MIME type).
pub fn paste_image() -> Result<crate::frame::Frame> {
    paste_image_frame()
}
