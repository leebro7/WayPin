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
    choose_save_path_filtered(default_path, title, "图片 (*.png *.jpg *.jpeg *.webp *.bmp)")
}

fn choose_save_path_filtered(default_path: &Path, title: &str, filter: &str) -> Option<PathBuf> {
    let default_str = default_path.to_string_lossy().to_string();
    let output = Command::new("kdialog")
        .arg("--getsavefilename")
        .arg(&default_str)
        .arg(filter)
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

/// Ask for a location and save an animated GIF verbatim. If the user picks a
/// non-`.gif` extension, fall back to saving the current rendered frame in
/// that format (animation cannot be preserved in PNG/JPEG/WebP here).
pub fn spawn_save_as_gif(gif: Vec<u8>, fallback: Frame, cfg: Config, title: &'static str) {
    let mut default_path = cfg.next_save_path(fallback.width, fallback.height);
    default_path.set_extension("gif");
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
        let Some(mut path) =
            choose_save_path_filtered(&default_path, title, "GIF 动图 (*.gif);;图片 (*.png *.jpg *.jpeg *.webp *.bmp)")
        else {
            log::info!("save-as cancelled");
            return;
        };
        let is_gif = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("gif"))
            .unwrap_or(false);
        let res = if is_gif {
            std::fs::write(&path, &gif)
                .map_err(anyhow::Error::from)
                .context_log("写入 GIF 失败")
        } else {
            if path.extension().is_none() {
                path.set_extension(config::format_ext(&cfg.format));
            }
            save_to_path(&fallback, &cfg, &path)
        };
        match res {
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

trait ContextLog<T> {
    fn context_log(self, msg: &'static str) -> anyhow::Result<T>;
}

impl<T, E: std::fmt::Display> ContextLog<T> for std::result::Result<T, E> {
    fn context_log(self, msg: &'static str) -> anyhow::Result<T> {
        self.map_err(|e| anyhow::anyhow!("{msg}: {e}"))
    }
}
