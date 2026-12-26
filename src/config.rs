use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// Persistent user configuration, stored at `~/.config/waypin/config.toml`.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    /// Directory where quick-saved screenshots go. `~` is expanded.
    pub save_dir: String,
    /// strftime template (also supports `{width}` / `{height}`), without extension.
    pub filename_template: String,
    /// png | jpeg | webp
    pub format: String,
    /// 1-100, used by jpeg/webp
    pub quality: u8,
    /// Pressing Enter / double-click copies and closes.
    pub auto_copy: bool,
    /// Ctrl+S also copies to clipboard.
    pub save_also_copies: bool,
    /// Automatically save after confirming a capture.
    pub auto_save: bool,
    /// Snap selection edges to strong image edges / detected window bounds.
    pub edge_snap: bool,
    /// Show the pixel magnifier while selecting.
    pub magnifier: bool,
    /// Mosaic cell size in image pixels.
    pub mosaic_block: u32,
    /// Default stroke width in image pixels.
    pub default_width: f64,
    /// Default annotation color as RGBA hex (`#RRGGBB` or `#RRGGBBAA`).
    pub default_color: String,
    /// Pinned images get a drop shadow.
    pub pin_shadow: bool,
    /// Pinned images get a 1px border.
    pub pin_border: bool,
    /// Default pin opacity (0.1 - 1.0).
    pub pin_opacity: f64,
    /// How many captures to keep in history (0 disables history).
    pub history_limit: usize,
    /// Global shortcut names requested through the portal.
    pub hotkey_capture: String,
    pub hotkey_pin_clipboard: String,
    pub hotkey_pick_color: String,
    pub hotkey_history: String,
    /// Global shortcut toggling screen recording (start/stop).
    pub hotkey_record: String,
    /// Directory where screen recordings are saved. `~` is expanded.
    pub record_dir: String,
    /// Recording container: mp4 | webm | gif.
    pub record_format: String,
    /// Recording frame rate (1-120).
    pub record_fps: u32,
    /// Tesseract language list for OCR.
    pub ocr_lang: String,
    /// Reserved external OCR API endpoint; empty uses local Tesseract.
    pub ocr_api_url: String,
    /// Bearer token for the external OCR API (`WAYPIN_OCR_API_KEY` overrides).
    pub ocr_api_key: String,
    /// External OCR API timeout in seconds (1-120).
    pub ocr_api_timeout_secs: u64,
    /// PicGo backend: auto | server | cli | off.
    pub picgo_backend: String,
    /// PicGo HTTP server base URL; empty reads host/port from `picgo_config`.
    pub picgo_server_url: String,
    /// PicGo config file (`data.json`), shared with the PicGo GUI / CLI.
    pub picgo_config: String,
    /// Optional PicGo HTTP server secret (`WAYPIN_PICGO_SECRET` overrides).
    pub picgo_secret: String,
    /// Optional explicit PicGo-Core CLI path; empty auto-detects.
    pub picgo_cli_path: String,
    /// Link copied after upload: auto | url | markdown | html.
    pub upload_copy_format: String,
    /// Upload timeout in seconds (5-300).
    pub upload_timeout_secs: u64,
    /// Open http(s) links found in QR codes with the system browser.
    pub qr_open_url: bool,
    /// Browser opener command used when opening QR links (default xdg-open).
    pub qr_open_cmd: String,
    /// UI theme: dark | light.
    pub theme: String,
    /// Toast notifications via org.freedesktop.Notifications.
    pub notifications: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            save_dir: "~/Pictures/WayPin".into(),
            filename_template: "WayPin_%Y-%m-%d_%H-%M-%S".into(),
            format: "png".into(),
            quality: 92,
            auto_copy: true,
            save_also_copies: true,
            auto_save: false,
            edge_snap: true,
            magnifier: true,
            mosaic_block: 12,
            default_width: 4.0,
            default_color: "#FF3B30".into(),
            pin_shadow: true,
            pin_border: true,
            pin_opacity: 1.0,
            history_limit: 50,
            hotkey_capture: "CTRL+ALT+7".into(),
            hotkey_pin_clipboard: "CTRL+ALT+9".into(),
            hotkey_pick_color: "CTRL+ALT+8".into(),
            hotkey_history: "CTRL+ALT+0".into(),
            hotkey_record: "CTRL+SHIFT+1".into(),
            record_dir: "~/Videos/WayPin".into(),
            record_format: "mp4".into(),
            record_fps: 30,
            ocr_lang: "chi_sim+eng".into(),
            ocr_api_url: String::new(),
            ocr_api_key: String::new(),
            ocr_api_timeout_secs: 30,
            picgo_backend: "auto".into(),
            picgo_server_url: String::new(),
            picgo_config: "~/.config/picgo/data.json".into(),
            picgo_secret: String::new(),
            picgo_cli_path: String::new(),
            upload_copy_format: "auto".into(),
            upload_timeout_secs: 60,
            qr_open_url: false,
            qr_open_cmd: "xdg-open".into(),
            theme: "dark".into(),
            notifications: true,
        }
    }
}

impl Config {
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(s) => match toml::from_str::<Config>(&s) {
                Ok(mut c) => {
                    c.sanitize();
                    c
                }
                Err(e) => {
                    log::warn!(
                        "invalid config at {}: {e:#}; using defaults",
                        path.display()
                    );
                    Config::default()
                }
            },
            Err(_) => {
                let c = Config::default();
                let _ = c.save_to(path);
                c
            }
        }
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&config_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let s = toml::to_string_pretty(self)?;
        write_file_atomic(path, s.as_bytes())?;
        Ok(())
    }

    /// Clamp numeric ranges and repair invalid strings so a malformed config
    /// (or a hand-edited value) cannot break saving / rendering.
    pub fn sanitize(&mut self) {
        let fmt = self.format.to_ascii_lowercase();
        self.format = match fmt.as_str() {
            "jpg" | "jpeg" => "jpeg".into(),
            "webp" => "webp".into(),
            "bmp" => "bmp".into(),
            _ => "png".into(),
        };
        self.quality = self.quality.clamp(1, 100);
        self.pin_opacity = self.pin_opacity.clamp(0.1, 1.0);
        self.default_width = self.default_width.clamp(1.0, 40.0);
        self.mosaic_block = self.mosaic_block.clamp(4, 64);
        self.history_limit = self.history_limit.min(500);
        self.save_dir = self.save_dir.trim().to_string();
        if self.save_dir.is_empty() {
            self.save_dir = "~/Pictures/WayPin".into();
        }
        self.filename_template = self.filename_template.trim().to_string();
        if self.filename_template.is_empty() {
            self.filename_template = "WayPin_%Y-%m-%d_%H-%M-%S".into();
        }
        let color = self
            .default_color
            .trim()
            .trim_start_matches('#')
            .to_ascii_uppercase();
        if matches!(color.len(), 6 | 8) && color.chars().all(|c| c.is_ascii_hexdigit()) {
            self.default_color = format!("#{color}");
        } else {
            self.default_color = "#FF3B30".into();
        }
        self.theme = match self.theme.to_ascii_lowercase().as_str() {
            "light" => "light".into(),
            _ => "dark".into(),
        };
        self.hotkey_capture =
            normalize_hotkey(&self.hotkey_capture).unwrap_or_else(|| "CTRL+ALT+7".into());
        self.hotkey_pin_clipboard =
            normalize_hotkey(&self.hotkey_pin_clipboard).unwrap_or_else(|| "CTRL+ALT+9".into());
        self.hotkey_pick_color =
            normalize_hotkey(&self.hotkey_pick_color).unwrap_or_else(|| "CTRL+ALT+8".into());
        self.hotkey_history =
            normalize_hotkey(&self.hotkey_history).unwrap_or_else(|| "CTRL+ALT+0".into());
        self.hotkey_record =
            normalize_hotkey(&self.hotkey_record).unwrap_or_else(|| "CTRL+SHIFT+1".into());
        self.record_dir = self.record_dir.trim().to_string();
        if self.record_dir.is_empty() {
            self.record_dir = "~/Videos/WayPin".into();
        }
        self.record_format = match self.record_format.trim().to_ascii_lowercase().as_str() {
            "webm" => "webm".into(),
            "gif" => "gif".into(),
            "mp4" => "mp4".into(),
            _ => "mp4".into(),
        };
        self.record_fps = self.record_fps.clamp(1, 120);
        self.ocr_lang = self.ocr_lang.trim().to_string();
        if self.ocr_lang.is_empty() {
            self.ocr_lang = "chi_sim+eng".into();
        }
        self.ocr_api_url = self.ocr_api_url.trim().to_string();
        self.ocr_api_key = self.ocr_api_key.trim().to_string();
        self.ocr_api_timeout_secs = self.ocr_api_timeout_secs.clamp(1, 120);
        self.picgo_backend = match self.picgo_backend.trim().to_ascii_lowercase().as_str() {
            "server" => "server".into(),
            "cli" => "cli".into(),
            "off" => "off".into(),
            _ => "auto".into(),
        };
        self.picgo_server_url = self.picgo_server_url.trim().to_string();
        self.picgo_config = self.picgo_config.trim().to_string();
        if self.picgo_config.is_empty() {
            self.picgo_config = "~/.config/picgo/data.json".into();
        }
        self.picgo_secret = self.picgo_secret.trim().to_string();
        self.picgo_cli_path = self.picgo_cli_path.trim().to_string();
        self.upload_copy_format = match self.upload_copy_format.trim().to_ascii_lowercase().as_str()
        {
            "url" => "url".into(),
            "markdown" => "markdown".into(),
            "html" => "html".into(),
            _ => "auto".into(),
        };
        self.upload_timeout_secs = self.upload_timeout_secs.clamp(5, 300);
        self.qr_open_cmd = self.qr_open_cmd.trim().to_string();
        if self.qr_open_cmd.is_empty() {
            self.qr_open_cmd = "xdg-open".into();
        }
    }

    pub fn save_dir_path(&self) -> PathBuf {
        expand_tilde(&self.save_dir)
    }

    /// Pick a fresh output path for an image of the given size.
    pub fn next_save_path(&self, width: u32, height: u32) -> PathBuf {
        let now = chrono::Local::now();
        let stem = self
            .filename_template
            .replace("{width}", &width.to_string())
            .replace("{height}", &height.to_string());
        let stem = now.format(&stem).to_string();
        let ext = format_ext(&self.format);
        let dir = self.save_dir_path();
        let mut candidate = dir.join(format!("{stem}.{ext}"));
        let mut n = 1;
        while candidate.exists() {
            candidate = dir.join(format!("{stem}_{n}.{ext}"));
            n += 1;
        }
        candidate
    }

    pub fn record_dir_path(&self) -> PathBuf {
        expand_tilde(&self.record_dir)
    }

    /// Pick a fresh output path for a screen recording.
    pub fn next_record_path(&self) -> PathBuf {
        let now = chrono::Local::now();
        let stem = now.format(&self.filename_template).to_string();
        let ext = record_ext(&self.record_format);
        let dir = self.record_dir_path();
        let mut candidate = dir.join(format!("{stem}.{ext}"));
        let mut n = 1;
        while candidate.exists() {
            candidate = dir.join(format!("{stem}_{n}.{ext}"));
            n += 1;
        }
        candidate
    }
}

pub fn record_ext(format: &str) -> &'static str {
    match format.to_ascii_lowercase().as_str() {
        "webm" => "webm",
        "gif" => "gif",
        _ => "mp4",
    }
}

pub fn format_ext(format: &str) -> &'static str {
    match format.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "jpg",
        "webp" => "webp",
        "bmp" => "bmp",
        _ => "png",
    }
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if p == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
    }
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(p)
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("~/.config"))
        .join("waypin")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("~/.local/share"))
        .join("waypin")
}

pub fn history_dir() -> PathBuf {
    data_dir().join("history")
}

pub fn runtime_dir() -> PathBuf {
    if let Ok(d) = std::env::var("XDG_RUNTIME_DIR") {
        PathBuf::from(d).join("waypin")
    } else {
        PathBuf::from(format!("/tmp/waypin-{}", unsafe { libc::getuid() }))
    }
}

pub fn ipc_socket_path() -> PathBuf {
    runtime_dir().join("ipc.sock")
}

pub fn daemon_log_path() -> PathBuf {
    runtime_dir().join("daemon.log")
}

pub fn autostart_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("~/.config"))
        .join("autostart")
        .join("waypin.desktop")
}

/// Absolute path of the currently running executable, with symlinks resolved.
pub fn current_exe() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| fs::canonicalize(&p).ok())
        .unwrap_or_else(|| PathBuf::from("waypin"))
}

/// Write (or remove) the XDG autostart entry. Returns the new state.
pub fn set_autostart(enable: bool) -> Result<bool> {
    let path = autostart_path();
    if enable {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let exe = current_exe();
        let content = format!(
            "[Desktop Entry]\nType=Application\nName=WayPin\nName[zh_CN]=WayPin 截图贴图\nComment=Wayland-native screenshot and pin tool\nExec=\"{}\" daemon\nIcon=waypin\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\nX-KDE-autostart-after=panel\n",
            exe.display()
        );
        fs::write(&path, content)?;
    } else if path.exists() {
        fs::remove_file(&path)?;
    }
    Ok(enable)
}

pub fn autostart_enabled() -> bool {
    autostart_path().exists()
}

/// Normalize a shortcut string into the canonical `MOD+MOD+Key` form used by
/// the GlobalShortcuts portal (e.g. `ctrl + alt + 7` -> `CTRL+ALT+7`).
/// Returns `None` for malformed strings, duplicate keys or a bare printable
/// key without a modifier (which would hijack normal typing globally).
pub fn normalize_hotkey(s: &str) -> Option<String> {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut logo = false;
    let mut key: Option<String> = None;
    for part in s.split('+') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" => alt = true,
            "shift" => shift = true,
            "super" | "meta" | "logo" | "win" => logo = true,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = normalize_hotkey_key(p);
                key.as_ref()?;
            }
        }
    }
    let key = key?;
    let is_function =
        key.starts_with('F') && key.len() >= 2 && key[1..].chars().all(|c| c.is_ascii_digit());
    if !(ctrl || alt || shift || logo || is_function) {
        return None;
    }
    let mut parts = Vec::with_capacity(5);
    if ctrl {
        parts.push("CTRL");
    }
    if alt {
        parts.push("ALT");
    }
    if shift {
        parts.push("SHIFT");
    }
    if logo {
        parts.push("LOGO");
    }
    parts.push(&key);
    Some(parts.join("+"))
}

fn normalize_hotkey_key(token: &str) -> Option<String> {
    let t = token.trim();
    if t.is_empty() {
        return None;
    }
    if t.chars().count() == 1 {
        return Some(t.to_ascii_uppercase());
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with('f') && lower.len() >= 2 && lower[1..].chars().all(|c| c.is_ascii_digit())
    {
        return Some(lower.to_ascii_uppercase());
    }
    let mapped = match lower.as_str() {
        "space" => "space",
        "tab" => "Tab",
        "enter" | "return" => "Return",
        "backspace" => "BackSpace",
        "delete" | "del" => "Delete",
        "esc" | "escape" => "Escape",
        "home" => "Home",
        "end" => "End",
        "pageup" | "page_up" => "Page_Up",
        "pagedown" | "page_down" => "Page_Down",
        "insert" | "ins" => "Insert",
        "minus" => "minus",
        "equal" => "equal",
        "comma" => "comma",
        "period" => "period",
        "slash" => "slash",
        "backslash" => "backslash",
        "semicolon" => "semicolon",
        "apostrophe" => "apostrophe",
        "grave" => "grave",
        "bracketleft" => "bracketleft",
        "bracketright" => "bracketright",
        "print" => "Print",
        _ => return None,
    };
    Some(mapped.into())
}

/// Parse `#RRGGBB` or `#RRGGBBAA` into normalized RGBA components.
pub fn parse_hex_color(s: &str) -> Option<[f32; 4]> {
    let s = s.trim().trim_start_matches('#');
    let (r, g, b, a) = match s.len() {
        6 => (
            u8::from_str_radix(&s[0..2], 16).ok()?,
            u8::from_str_radix(&s[2..4], 16).ok()?,
            u8::from_str_radix(&s[4..6], 16).ok()?,
            255,
        ),
        8 => (
            u8::from_str_radix(&s[0..2], 16).ok()?,
            u8::from_str_radix(&s[2..4], 16).ok()?,
            u8::from_str_radix(&s[4..6], 16).ok()?,
            u8::from_str_radix(&s[6..8], 16).ok()?,
        ),
        _ => return None,
    };
    Some([
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    ])
}

pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("waypin");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".{name}.tmp-{}-{nonce}", std::process::id()));
    let result = (|| -> Result<()> {
        let mut f =
            fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(bytes)
            .with_context(|| format!("writing {}", tmp.display()))?;
        f.sync_all()
            .with_context(|| format!("syncing {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_parsing() {
        assert_eq!(parse_hex_color("#ff0000"), Some([1.0, 0.0, 0.0, 1.0]));
        assert_eq!(
            parse_hex_color("#11223344"),
            Some([17.0 / 255.0, 34.0 / 255.0, 51.0 / 255.0, 68.0 / 255.0])
        );
        assert!(parse_hex_color("nope").is_none());
    }

    #[test]
    fn sanitize_preserves_rgba_default_color() {
        let mut c = Config::default();
        c.default_color = "#11223344".into();
        c.sanitize();
        assert_eq!(c.default_color, "#11223344");
        c.default_color = "#gggggg".into();
        c.sanitize();
        assert_eq!(c.default_color, "#FF3B30");
    }

    #[test]
    fn template_expansion() {
        let c = Config {
            save_dir: "/tmp/waypin-test-save".into(),
            filename_template: "shot_{width}x{height}".into(),
            ..Config::default()
        };
        let p = c.next_save_path(800, 600);
        assert!(p.to_string_lossy().ends_with("shot_800x600.png"));
    }

    #[test]
    fn config_roundtrip_persists_all_options() {
        let mut c = Config::default();
        c.save_dir = "/tmp/waypin-settings-test".into();
        c.filename_template = "shot_{width}x{height}".into();
        c.format = "webp".into();
        c.quality = 77;
        c.auto_save = true;
        c.save_also_copies = false;
        c.edge_snap = false;
        c.magnifier = false;
        c.mosaic_block = 20;
        c.default_width = 7.0;
        c.default_color = "#12AB34".into();
        c.pin_shadow = false;
        c.pin_border = false;
        c.pin_opacity = 0.6;
        c.history_limit = 12;
        c.notifications = false;
        c.ocr_api_url = "http://127.0.0.1:9000/ocr".into();
        c.ocr_api_key = "test-key".into();
        c.ocr_api_timeout_secs = 12;
        c.picgo_backend = "cli".into();
        c.picgo_server_url = "http://127.0.0.1:36677".into();
        c.picgo_config = "/tmp/picgo-data.json".into();
        c.picgo_secret = "sec".into();
        c.picgo_cli_path = "/tmp/picgo".into();
        c.upload_copy_format = "html".into();
        c.upload_timeout_secs = 45;
        c.hotkey_record = "CTRL+F8".into();
        c.record_dir = "/tmp/waypin-rec".into();
        c.record_format = "webm".into();
        c.record_fps = 24;
        let path =
            std::env::temp_dir().join(format!("waypin-config-test-{}.toml", std::process::id()));
        c.save_to(&path).expect("save config");
        let loaded = Config::load_from(&path);
        let _ = fs::remove_file(&path);
        assert_eq!(loaded.save_dir, c.save_dir);
        assert_eq!(loaded.filename_template, c.filename_template);
        assert_eq!(loaded.format, "webp");
        assert_eq!(loaded.quality, 77);
        assert!(loaded.auto_save);
        assert!(!loaded.save_also_copies);
        assert!(!loaded.edge_snap);
        assert!(!loaded.magnifier);
        assert_eq!(loaded.mosaic_block, 20);
        assert_eq!(loaded.default_width, 7.0);
        assert_eq!(loaded.default_color, "#12AB34");
        assert!(!loaded.pin_shadow);
        assert!(!loaded.pin_border);
        assert_eq!(loaded.pin_opacity, 0.6);
        assert_eq!(loaded.history_limit, 12);
        assert!(!loaded.notifications);
        assert_eq!(loaded.ocr_api_url, "http://127.0.0.1:9000/ocr");
        assert_eq!(loaded.ocr_api_key, "test-key");
        assert_eq!(loaded.ocr_api_timeout_secs, 12);
        assert_eq!(loaded.picgo_backend, "cli");
        assert_eq!(loaded.picgo_server_url, "http://127.0.0.1:36677");
        assert_eq!(loaded.picgo_config, "/tmp/picgo-data.json");
        assert_eq!(loaded.picgo_secret, "sec");
        assert_eq!(loaded.picgo_cli_path, "/tmp/picgo");
        assert_eq!(loaded.upload_copy_format, "html");
        assert_eq!(loaded.upload_timeout_secs, 45);
        assert_eq!(loaded.hotkey_record, "CTRL+F8");
        assert_eq!(loaded.record_dir, "/tmp/waypin-rec");
        assert_eq!(loaded.record_format, "webm");
        assert_eq!(loaded.record_fps, 24);
    }

    #[test]
    fn picgo_fields_sanitize_and_legacy_defaults() {
        let mut c = Config::default();
        assert_eq!(c.picgo_backend, "auto");
        assert_eq!(c.picgo_server_url, "");
        assert_eq!(c.picgo_config, "~/.config/picgo/data.json");
        assert_eq!(c.picgo_secret, "");
        assert_eq!(c.picgo_cli_path, "");
        assert_eq!(c.upload_copy_format, "auto");
        assert_eq!(c.upload_timeout_secs, 60);
        c.picgo_backend = " SERVER ".into();
        c.picgo_server_url = " http://127.0.0.1:36677/ ".into();
        c.picgo_config = "  ".into();
        c.picgo_secret = " s ".into();
        c.picgo_cli_path = " /tmp/picgo ".into();
        c.upload_copy_format = "MARKDOWN".into();
        c.upload_timeout_secs = 1;
        c.sanitize();
        assert_eq!(c.picgo_backend, "server");
        assert_eq!(c.picgo_server_url, "http://127.0.0.1:36677/");
        assert_eq!(c.picgo_config, "~/.config/picgo/data.json");
        assert_eq!(c.picgo_secret, "s");
        assert_eq!(c.picgo_cli_path, "/tmp/picgo");
        assert_eq!(c.upload_copy_format, "markdown");
        assert_eq!(c.upload_timeout_secs, 5);
        c.picgo_backend = "bogus".into();
        c.upload_copy_format = "bogus".into();
        c.upload_timeout_secs = 999;
        c.sanitize();
        assert_eq!(c.picgo_backend, "auto");
        assert_eq!(c.upload_copy_format, "auto");
        assert_eq!(c.upload_timeout_secs, 300);
        c.picgo_backend = "off".into();
        c.upload_copy_format = "url".into();
        c.sanitize();
        assert_eq!(c.picgo_backend, "off");
        assert_eq!(c.upload_copy_format, "url");
        // Legacy TOML without PicGo keys still loads with defaults.
        let legacy = r#"format = "png""#;
        let loaded: Config = toml::from_str(legacy).unwrap();
        assert_eq!(loaded.picgo_backend, "auto");
        assert_eq!(loaded.upload_timeout_secs, 60);
    }

    #[test]
    fn ocr_api_fields_sanitize_and_legacy_defaults() {
        let mut c = Config::default();
        assert_eq!(c.ocr_api_url, "");
        assert_eq!(c.ocr_api_key, "");
        assert_eq!(c.ocr_api_timeout_secs, 30);
        c.ocr_api_url = "  http://127.0.0.1:9000/ocr ".into();
        c.ocr_api_key = " k ".into();
        c.ocr_api_timeout_secs = 0;
        c.sanitize();
        assert_eq!(c.ocr_api_url, "http://127.0.0.1:9000/ocr");
        assert_eq!(c.ocr_api_key, "k");
        assert_eq!(c.ocr_api_timeout_secs, 1);
        c.ocr_api_timeout_secs = 999;
        c.sanitize();
        assert_eq!(c.ocr_api_timeout_secs, 120);

        // Older config files without the reserved OCR API fields still load.
        let legacy: Config = toml::from_str("ocr_lang = \"eng\"\ntheme = \"dark\"").unwrap();
        assert_eq!(legacy.ocr_lang, "eng");
        assert_eq!(legacy.ocr_api_url, "");
        assert_eq!(legacy.ocr_api_key, "");
        assert_eq!(legacy.ocr_api_timeout_secs, 30);
    }

    #[test]
    fn sanitize_repairs_invalid_values() {
        let mut c = Config::default();
        c.format = "JPG".into();
        c.quality = 0;
        c.pin_opacity = 5.0;
        c.default_width = 0.0;
        c.mosaic_block = 1;
        c.default_color = "not-a-color".into();
        c.save_dir = "  ".into();
        c.filename_template = "".into();
        c.sanitize();
        assert_eq!(c.format, "jpeg");
        assert_eq!(c.quality, 1);
        assert_eq!(c.pin_opacity, 1.0);
        assert_eq!(c.default_width, 1.0);
        assert_eq!(c.mosaic_block, 4);
        assert_eq!(c.default_color, "#FF3B30");
        assert!(!c.save_dir.is_empty());
        assert!(!c.filename_template.is_empty());
    }

    #[test]
    fn hotkey_normalization() {
        assert_eq!(
            normalize_hotkey("ctrl + alt + 7").as_deref(),
            Some("CTRL+ALT+7")
        );
        assert_eq!(
            normalize_hotkey("Shift+Ctrl+f1").as_deref(),
            Some("CTRL+SHIFT+F1")
        );
        assert_eq!(normalize_hotkey("F9").as_deref(), Some("F9"));
        assert_eq!(
            normalize_hotkey("super+print").as_deref(),
            Some("LOGO+Print")
        );
        assert_eq!(normalize_hotkey("ctrl+alt"), None);
        assert_eq!(normalize_hotkey("ctrl+a+b"), None);
        assert_eq!(normalize_hotkey("a"), None);
        assert_eq!(
            normalize_hotkey("ctrl + shift + 1").as_deref(),
            Some("CTRL+SHIFT+1")
        );
        assert_eq!(
            normalize_hotkey("ctrl+f8").as_deref(),
            Some("CTRL+F8")
        );
    }

    #[test]
    fn record_defaults_and_sanitize() {
        let mut c = Config::default();
        assert_eq!(c.hotkey_record, "CTRL+SHIFT+1");
        assert_eq!(c.record_dir, "~/Videos/WayPin");
        assert_eq!(c.record_format, "mp4");
        assert_eq!(c.record_fps, 30);
        // Legacy config (no recording keys) loads defaults.
        let legacy: Config = toml::from_str("theme = \"dark\"").unwrap();
        assert_eq!(legacy.hotkey_record, "CTRL+SHIFT+1");
        assert_eq!(legacy.record_format, "mp4");
        assert_eq!(legacy.record_fps, 30);

        c.hotkey_record = "ctrl + f8".into();
        c.record_dir = "  ".into();
        c.record_format = "WEBM".into();
        c.record_fps = 0;
        c.sanitize();
        assert_eq!(c.hotkey_record, "CTRL+F8");
        assert_eq!(c.record_dir, "~/Videos/WayPin");
        assert_eq!(c.record_format, "webm");
        assert_eq!(c.record_fps, 1);

        c.hotkey_record = "bogus".into();
        c.record_format = "mkv".into();
        c.record_fps = 999;
        c.sanitize();
        assert_eq!(c.hotkey_record, "CTRL+SHIFT+1");
        assert_eq!(c.record_format, "mp4");
        assert_eq!(c.record_fps, 120);
        assert_eq!(record_ext("gif"), "gif");
    }

    #[test]
    fn sanitize_repairs_hotkeys() {
        let mut c = Config::default();
        c.hotkey_capture = "ctrl + alt + 7".into();
        c.hotkey_pick_color = "bogus".into();
        c.hotkey_pin_clipboard = "".into();
        c.hotkey_history = "ctrl+shift+h".into();
        c.sanitize();
        assert_eq!(c.hotkey_capture, "CTRL+ALT+7");
        assert_eq!(c.hotkey_pick_color, "CTRL+ALT+8");
        assert_eq!(c.hotkey_pin_clipboard, "CTRL+ALT+9");
        assert_eq!(c.hotkey_history, "CTRL+SHIFT+H");
    }

    #[test]
    fn atomic_save_leaves_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("waypin-atomic-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("config.toml");
        write_file_atomic(&path, b"hello = 1\n").expect("write");
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello = 1\n");
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
