//! Save helpers shared by the capture overlay and pinned images.
//!
//! * Quick save writes straight to `save_dir` using the configured name
//!   template.
//! * Save-as asks for a destination with the native KDE dialog (`kdialog`),
//!   falling back to `zenity`, then saves with the format implied by the
//!   picked file extension (matching Snipaste's "保存到文件" behaviour).

use crate::config::{self, Config};
use crate::frame::Frame;
use crate::notify;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Pick a destination path with kdialog (KDE), falling back to zenity.
pub fn choose_save_path(default_path: &Path, title: &str) -> Option<PathBuf> {
    let default_str = default_path.to_string_lossy().to_string();
    let output = Command::new("kdialog")
        .arg("--getsavefilename")
        .arg(&default_str)
        .arg("图片 (*.png *.jpg *.jpeg *.webp *.bmp)")
        .arg("--title")
        .arg(title)
        .output();
    match output {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                None
            } else {
                Some(PathBuf::from(s))
            }
        }
        Ok(_) => None,
        Err(_) => {
            let out = Command::new("zenity")
                .arg("--file-selection")
                .arg("--save")
                .arg("--confirm-overwrite")
                .arg(format!("--filename={default_str}"))
                .arg(format!("--title={title}"))
                .output()
                .ok()?;
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if s.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(s))
                }
            } else {
                None
            }
        }
    }
}

/// Choose the encoder format from a picked file's extension.
pub fn format_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "jpg",
        "webp" => "webp",
        "bmp" => "bmp",
        _ => "png",
    }
}

/// Save `frame` to an explicit path, inferring the format from its extension.
pub fn save_to_path(frame: &Frame, cfg: &Config, path: &Path) -> anyhow::Result<()> {
    let fmt = format_for_path(path);
    frame.save(path, fmt, cfg.quality)
}

/// Ask the user for a location (on a worker thread so the Wayland event loop
/// stays responsive) and save the image there. Notifications report the final
/// path or the error.
pub fn spawn_save_as(frame: Frame, cfg: Config, title: &'static str) {
    let mut default_path = cfg.next_save_path(frame.width, frame.height);
    // The dialog starts in the configured save directory; fall back to its
    // parent (or home) when that directory does not exist yet.
    let dir = cfg.save_dir_path();
    if !dir.is_dir() {
        if let Some(parent) = dir.parent().filter(|p| p.is_dir()) {
            if let Some(name) = default_path.file_name() {
                default_path = parent.join(name);
            }
        } else if let Some(home) = dirs::home_dir() {
            if let Some(name) = default_path.file_name() {
                default_path = home.join(name);
            }
        }
    }
    std::thread::spawn(move || {
        let Some(mut path) = choose_save_path(&default_path, title) else {
            log::info!("save-as cancelled");
            return;
        };
        if path.extension().is_none() {
            path.set_extension(config::format_ext(&cfg.format));
        }
        match save_to_path(&frame, &cfg, &path) {
            Ok(()) => {
                log::info!("saved to {}", path.display());
                if cfg.notifications {
                    notify::notify("图片已保存", &path.to_string_lossy());
                }
            }
            Err(e) => {
                log::error!("save-as failed: {e:#}");
                notify::notify("WayPin 保存失败", &format!("{e:#}"));
            }
        }
    });
}
