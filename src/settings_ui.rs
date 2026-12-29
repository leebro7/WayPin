//! WaySetting: the WayPin preferences window.
//!
//! A centered layer-shell panel with tabs for general options, capture /
//! annotation defaults and global shortcuts. Every change is applied and
//! written atomically to `~/.config/waypin/config.toml` immediately, so closing
//! the window (or the daemon crashing) never loses a setting.

use crate::app::{App, BTN_LEFT, paint_buffer};
use crate::config::{self, Config};
use crate::text::{draw_text, draw_text_centered, measure_text, rounded_rect_path};
use crate::ui;
use cairo::Context as CairoContext;
use smithay_client_toolkit::reexports::client::Proxy;
use smithay_client_toolkit::reexports::client::protocol::wl_surface;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{CursorIcon, PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::window::{Window, WindowDecorations};
use smithay_client_toolkit::reexports::protocols::xdg::shell::client::xdg_toplevel::ResizeEdge;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerSurface,
};

pub const SETTINGS_W: f64 = 720.0;
pub const SETTINGS_H: f64 = 660.0;
const HEADER_H: f64 = 66.0;
const TABS_H: f64 = 46.0;
const CONTENT_Y: f64 = HEADER_H + TABS_H;
const FOOTER_H: f64 = 58.0;
const PAD: f64 = 22.0;
const ROW_H: f64 = 42.0;
const TAB_W: f64 = 132.0;
const TAB_GAP: f64 = 8.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    General,
    Capture,
    Upload,
    Hotkeys,
}

pub const TABS: [Tab; 4] = [Tab::General, Tab::Capture, Tab::Upload, Tab::Hotkeys];

fn tab_label(tab: Tab) -> &'static str {
    match tab {
        Tab::General => "常规",
        Tab::Capture => "截图与标注",
        Tab::Upload => "上传",
        Tab::Hotkeys => "快捷键",
    }
}

fn tab_index(tab: Tab) -> usize {
    TABS.iter().position(|t| *t == tab).unwrap_or(0)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingId {
    SaveDir,
    FilenameTemplate,
    Format,
    Quality,
    SaveAlsoCopies,
    AutoSave,
    AutoCopy,
    HistoryLimit,
    Notifications,
    Autostart,
    Theme,
    EdgeSnap,
    Magnifier,
    DefaultWidth,
    DefaultColor,
    MosaicBlock,
    PinShadow,
    PinBorder,
    PinOpacity,
    PicgoBackend,
    PicgoServerUrl,
    PicgoConfig,
    PicgoCliPath,
    UploadCopyFormat,
    UploadTimeoutSecs,
    HotkeyCapture,
    HotkeyPickColor,
    HotkeyPinClipboard,
    HotkeyHistory,
    HotkeyRecord,
    QrOpenUrl,
    QrOpenCmd,
}

const ALL_SETTINGS: [SettingId; 32] = [
    SettingId::SaveDir,
    SettingId::FilenameTemplate,
    SettingId::Format,
    SettingId::Quality,
    SettingId::SaveAlsoCopies,
    SettingId::AutoSave,
    SettingId::AutoCopy,
    SettingId::HistoryLimit,
    SettingId::Notifications,
    SettingId::Autostart,
    SettingId::Theme,
    SettingId::EdgeSnap,
    SettingId::Magnifier,
    SettingId::DefaultWidth,
    SettingId::DefaultColor,
    SettingId::MosaicBlock,
    SettingId::PinShadow,
    SettingId::PinBorder,
    SettingId::PinOpacity,
    SettingId::PicgoBackend,
    SettingId::PicgoServerUrl,
    SettingId::PicgoConfig,
    SettingId::PicgoCliPath,
    SettingId::UploadCopyFormat,
    SettingId::UploadTimeoutSecs,
    SettingId::HotkeyCapture,
    SettingId::HotkeyPickColor,
    SettingId::HotkeyPinClipboard,
    SettingId::HotkeyHistory,
    SettingId::HotkeyRecord,
    SettingId::QrOpenUrl,
    SettingId::QrOpenCmd,
];

pub const GENERAL_ROWS: [SettingId; 11] = [
    SettingId::SaveDir,
    SettingId::FilenameTemplate,
    SettingId::Format,
    SettingId::Quality,
    SettingId::SaveAlsoCopies,
    SettingId::AutoSave,
    SettingId::AutoCopy,
    SettingId::HistoryLimit,
    SettingId::Notifications,
    SettingId::Autostart,
    SettingId::Theme,
];

pub const CAPTURE_ROWS: [SettingId; 10] = [
    SettingId::EdgeSnap,
    SettingId::Magnifier,
    SettingId::DefaultWidth,
    SettingId::DefaultColor,
    SettingId::MosaicBlock,
    SettingId::PinShadow,
    SettingId::PinBorder,
    SettingId::PinOpacity,
    SettingId::QrOpenUrl,
    SettingId::QrOpenCmd,
];

pub const UPLOAD_ROWS: [SettingId; 6] = [
    SettingId::PicgoBackend,
    SettingId::PicgoServerUrl,
    SettingId::PicgoConfig,
    SettingId::PicgoCliPath,
    SettingId::UploadCopyFormat,
    SettingId::UploadTimeoutSecs,
];

pub const HOTKEY_ROWS: [SettingId; 5] = [
    SettingId::HotkeyCapture,
    SettingId::HotkeyPickColor,
    SettingId::HotkeyPinClipboard,
    SettingId::HotkeyHistory,
    SettingId::HotkeyRecord,
];

pub fn rows_for(tab: Tab) -> &'static [SettingId] {
    match tab {
        Tab::General => &GENERAL_ROWS,
        Tab::Capture => &CAPTURE_ROWS,
        Tab::Upload => &UPLOAD_ROWS,
        Tab::Hotkeys => &HOTKEY_ROWS,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Main,
    Prev,
    Next,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SetHit {
    Tab(Tab),
    Row(SettingId, Part),
    Defaults,
    Done,
    /// Title-bar drag handle (move the window).
    Drag,
    /// Bottom-right corner grip (resize the window).
    Resize,
}

/// Size limits for interactive resize.
const SETTINGS_MIN_W: f64 = 620.0;
const SETTINGS_MIN_H: f64 = 540.0;
const GRIP: f64 = 18.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Toggle,
    Cycle,
    Stepper,
    Text,
    Hotkey,
}

fn kind(id: SettingId) -> Kind {
    match id {
        SettingId::SaveAlsoCopies
        | SettingId::AutoSave
        | SettingId::AutoCopy
        | SettingId::Notifications
        | SettingId::Autostart
        | SettingId::EdgeSnap
        | SettingId::Magnifier
        | SettingId::PinShadow
        | SettingId::PinBorder
        | SettingId::QrOpenUrl => Kind::Toggle,
        SettingId::Format
        | SettingId::Theme
        | SettingId::DefaultColor
        | SettingId::PicgoBackend
        | SettingId::UploadCopyFormat => Kind::Cycle,
        SettingId::Quality
        | SettingId::HistoryLimit
        | SettingId::DefaultWidth
        | SettingId::MosaicBlock
        | SettingId::PinOpacity
        | SettingId::UploadTimeoutSecs => Kind::Stepper,
        SettingId::SaveDir
        | SettingId::FilenameTemplate
        | SettingId::PicgoServerUrl
        | SettingId::PicgoConfig
        | SettingId::PicgoCliPath
        | SettingId::QrOpenCmd => Kind::Text,
        SettingId::HotkeyCapture
        | SettingId::HotkeyPickColor
        | SettingId::HotkeyPinClipboard
        | SettingId::HotkeyHistory
        | SettingId::HotkeyRecord => Kind::Hotkey,
    }
}

fn row_label(id: SettingId) -> &'static str {
    match id {
        SettingId::SaveDir => "保存目录",
        SettingId::FilenameTemplate => "文件名模板",
        SettingId::Format => "图片格式",
        SettingId::Quality => "图片质量（JPEG / WebP）",
        SettingId::SaveAlsoCopies => "快捷保存后复制到剪贴板",
        SettingId::AutoSave => "复制时自动保存文件",
        SettingId::AutoCopy => "按 Enter 自动复制并关闭",
        SettingId::HistoryLimit => "历史记录上限（0 = 关闭）",
        SettingId::Notifications => "显示桌面通知",
        SettingId::Autostart => "开机自动启动",
        SettingId::Theme => "界面主题（设置 / 历史）",
        SettingId::EdgeSnap => "框选时吸附屏幕边缘",
        SettingId::Magnifier => "框选时显示像素放大镜",
        SettingId::DefaultWidth => "默认标注线宽",
        SettingId::DefaultColor => "默认标注颜色",
        SettingId::MosaicBlock => "马赛克块大小（像素）",
        SettingId::PinShadow => "贴图默认带阴影",
        SettingId::PinBorder => "贴图默认带边框",
        SettingId::PinOpacity => "贴图默认不透明度",
        SettingId::PicgoBackend => "PicGo 上传后端",
        SettingId::PicgoServerUrl => "PicGo HTTP 地址",
        SettingId::PicgoConfig => "PicGo 配置文件",
        SettingId::PicgoCliPath => "PicGo CLI 路径",
        SettingId::UploadCopyFormat => "上传后复制格式",
        SettingId::UploadTimeoutSecs => "上传超时（秒）",
        SettingId::HotkeyCapture => "截图",
        SettingId::HotkeyPickColor => "取色",
        SettingId::HotkeyPinClipboard => "贴图（剪贴板）",
        SettingId::HotkeyHistory => "历史记录",
        SettingId::HotkeyRecord => "录制 GIF（开始/停止）",
        SettingId::QrOpenUrl => "识别二维码后打开链接（浏览器）",
        SettingId::QrOpenCmd => "打开链接命令（默认 xdg-open）",
    }
}

fn toggle_value(cfg: &Config, id: SettingId) -> bool {
    match id {
        SettingId::SaveAlsoCopies => cfg.save_also_copies,
        SettingId::AutoSave => cfg.auto_save,
        SettingId::AutoCopy => cfg.auto_copy,
        SettingId::Notifications => cfg.notifications,
        SettingId::Autostart => config::autostart_enabled(),
        SettingId::EdgeSnap => cfg.edge_snap,
        SettingId::Magnifier => cfg.magnifier,
        SettingId::PinShadow => cfg.pin_shadow,
        SettingId::PinBorder => cfg.pin_border,
        SettingId::QrOpenUrl => cfg.qr_open_url,
        _ => false,
    }
}

fn set_toggle(cfg: &mut Config, id: SettingId, v: bool) {
    match id {
        SettingId::SaveAlsoCopies => cfg.save_also_copies = v,
        SettingId::AutoSave => cfg.auto_save = v,
        SettingId::AutoCopy => cfg.auto_copy = v,
        SettingId::Notifications => cfg.notifications = v,
        SettingId::EdgeSnap => cfg.edge_snap = v,
        SettingId::Magnifier => cfg.magnifier = v,
        SettingId::PinShadow => cfg.pin_shadow = v,
        SettingId::PinBorder => cfg.pin_border = v,
        SettingId::QrOpenUrl => cfg.qr_open_url = v,
        _ => {}
    }
}

fn format_label(cfg: &Config) -> &'static str {
    match cfg.format.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => "JPEG",
        "webp" => "WebP",
        "bmp" => "BMP",
        _ => "PNG",
    }
}

fn cycle_format(cfg: &mut Config) {
    cfg.format = match cfg.format.to_ascii_lowercase().as_str() {
        "png" => "jpeg".into(),
        "jpg" | "jpeg" => "webp".into(),
        "webp" => "bmp".into(),
        _ => "png".into(),
    };
}

fn theme_label(cfg: &Config) -> &'static str {
    if cfg.theme.eq_ignore_ascii_case("light") {
        "浅色"
    } else {
        "深色"
    }
}

fn cycle_theme(cfg: &mut Config) {
    cfg.theme = if cfg.theme.eq_ignore_ascii_case("light") {
        "dark".into()
    } else {
        "light".into()
    };
}

fn picgo_backend_label(cfg: &Config) -> &'static str {
    match cfg.picgo_backend.to_ascii_lowercase().as_str() {
        "server" => "HTTP 服务",
        "cli" => "PicGo CLI",
        "off" => "关闭",
        _ => "自动（HTTP → CLI）",
    }
}

fn cycle_picgo_backend(cfg: &mut Config) {
    cfg.picgo_backend = match cfg.picgo_backend.to_ascii_lowercase().as_str() {
        "auto" => "server".into(),
        "server" => "cli".into(),
        "cli" => "off".into(),
        _ => "auto".into(),
    };
}

fn upload_copy_format_label(cfg: &Config) -> &'static str {
    match cfg.upload_copy_format.to_ascii_lowercase().as_str() {
        "url" => "纯 URL",
        "markdown" => "Markdown",
        "html" => "HTML",
        _ => "跟随 PicGo",
    }
}

fn cycle_upload_copy_format(cfg: &mut Config) {
    cfg.upload_copy_format = match cfg.upload_copy_format.to_ascii_lowercase().as_str() {
        "auto" => "url".into(),
        "url" => "markdown".into(),
        "markdown" => "html".into(),
        _ => "auto".into(),
    };
}

/// Palette colours as `#RRGGBB`, matching the annotation toolbar.
fn palette_hexes() -> Vec<String> {
    ui::PALETTE
        .iter()
        .map(|(_, c)| {
            let r = (c[0] * 255.0).round().clamp(0.0, 255.0) as u8;
            let g = (c[1] * 255.0).round().clamp(0.0, 255.0) as u8;
            let b = (c[2] * 255.0).round().clamp(0.0, 255.0) as u8;
            format!("#{r:02X}{g:02X}{b:02X}")
        })
        .collect()
}

fn cycle_color(cfg: &mut Config) {
    let hexes = palette_hexes();
    let cur = cfg
        .default_color
        .trim_start_matches('#')
        .to_ascii_uppercase();
    let next = hexes
        .iter()
        .position(|h| h.trim_start_matches('#') == cur)
        .map(|i| (i + 1) % hexes.len())
        .unwrap_or(0);
    cfg.default_color = hexes[next].clone();
}

fn stepper_value(cfg: &Config, id: SettingId) -> String {
    match id {
        SettingId::Quality => format!("{}", cfg.quality.clamp(1, 100)),
        SettingId::HistoryLimit => format!("{}", cfg.history_limit),
        SettingId::PinOpacity => format!("{:.0}%", cfg.pin_opacity.clamp(0.1, 1.0) * 100.0),
        SettingId::DefaultWidth => format!("{:.0}", cfg.default_width),
        SettingId::MosaicBlock => format!("{}", cfg.mosaic_block),
        SettingId::UploadTimeoutSecs => format!("{} 秒", cfg.upload_timeout_secs.clamp(5, 300)),
        _ => String::new(),
    }
}

fn step_value(cfg: &mut Config, id: SettingId, dir: i32) {
    match id {
        SettingId::Quality => {
            let v = cfg.quality as i32 + dir * 5;
            cfg.quality = v.clamp(1, 100) as u8;
        }
        SettingId::HistoryLimit => {
            let v = cfg.history_limit as i32 + dir * 5;
            cfg.history_limit = v.clamp(0, 500) as usize;
        }
        SettingId::PinOpacity => {
            let v = (cfg.pin_opacity * 100.0).round() as i32 + dir * 10;
            cfg.pin_opacity = v.clamp(10, 100) as f64 / 100.0;
        }
        SettingId::DefaultWidth => {
            cfg.default_width = (cfg.default_width + dir as f64).clamp(1.0, 40.0);
        }
        SettingId::MosaicBlock => {
            let v = cfg.mosaic_block as i32 + dir * 2;
            cfg.mosaic_block = v.clamp(4, 64) as u32;
        }
        SettingId::UploadTimeoutSecs => {
            let v = cfg.upload_timeout_secs as i32 + dir * 5;
            cfg.upload_timeout_secs = v.clamp(5, 300) as u64;
        }
        _ => {}
    }
}

fn field_text(cfg: &Config, id: SettingId) -> &str {
    match id {
        SettingId::SaveDir => &cfg.save_dir,
        SettingId::FilenameTemplate => &cfg.filename_template,
        SettingId::PicgoServerUrl => &cfg.picgo_server_url,
        SettingId::PicgoConfig => &cfg.picgo_config,
        SettingId::PicgoCliPath => &cfg.picgo_cli_path,
        SettingId::QrOpenCmd => &cfg.qr_open_cmd,
        _ => "",
    }
}

fn field_text_mut(cfg: &mut Config, id: SettingId) -> Option<&mut String> {
    match id {
        SettingId::SaveDir => Some(&mut cfg.save_dir),
        SettingId::FilenameTemplate => Some(&mut cfg.filename_template),
        SettingId::PicgoServerUrl => Some(&mut cfg.picgo_server_url),
        SettingId::PicgoConfig => Some(&mut cfg.picgo_config),
        SettingId::PicgoCliPath => Some(&mut cfg.picgo_cli_path),
        SettingId::QrOpenCmd => Some(&mut cfg.qr_open_cmd),
        _ => None,
    }
}

fn hotkey_value(cfg: &Config, id: SettingId) -> &str {
    match id {
        SettingId::HotkeyCapture => &cfg.hotkey_capture,
        SettingId::HotkeyPickColor => &cfg.hotkey_pick_color,
        SettingId::HotkeyPinClipboard => &cfg.hotkey_pin_clipboard,
        SettingId::HotkeyHistory => &cfg.hotkey_history,
        SettingId::HotkeyRecord => &cfg.hotkey_record,
        _ => "",
    }
}

fn set_hotkey(cfg: &mut Config, id: SettingId, value: String) {
    match id {
        SettingId::HotkeyCapture => cfg.hotkey_capture = value,
        SettingId::HotkeyPickColor => cfg.hotkey_pick_color = value,
        SettingId::HotkeyPinClipboard => cfg.hotkey_pin_clipboard = value,
        SettingId::HotkeyHistory => cfg.hotkey_history = value,
        SettingId::HotkeyRecord => cfg.hotkey_record = value,
        _ => {}
    }
}

fn byte_at_char(s: &str, ci: usize) -> usize {
    s.char_indices().nth(ci).map(|(i, _)| i).unwrap_or(s.len())
}

fn edit_insert(s: &mut String, cursor: &mut usize, text: &str) {
    let b = byte_at_char(s, *cursor);
    s.insert_str(b, text);
    *cursor += text.chars().count();
}

fn edit_backspace(s: &mut String, cursor: &mut usize) {
    if *cursor == 0 {
        return;
    }
    let end = byte_at_char(s, *cursor);
    let start = byte_at_char(s, *cursor - 1);
    s.replace_range(start..end, "");
    *cursor -= 1;
}

fn edit_delete(s: &mut String, cursor: &mut usize) {
    let len = s.chars().count();
    if *cursor >= len {
        return;
    }
    let start = byte_at_char(s, *cursor);
    let end = byte_at_char(s, *cursor + 1);
    s.replace_range(start..end, "");
}

/// Convert a non-modifier keysym into the key name used by the portal's
/// `preferred_trigger` syntax.
fn hotkey_key_name(sym: Keysym) -> Option<String> {
    if let Some(ch) = sym.key_char() {
        if ch.is_ascii_alphanumeric() {
            return Some(ch.to_ascii_uppercase().to_string());
        }
        let mapped = match ch {
            ' ' => "space",
            '-' => "minus",
            '=' => "equal",
            ',' => "comma",
            '.' => "period",
            '/' => "slash",
            '\\' => "backslash",
            ';' => "semicolon",
            '\'' => "apostrophe",
            '`' => "grave",
            '[' => "bracketleft",
            ']' => "bracketright",
            _ => return None,
        };
        return Some(mapped.into());
    }
    let name = sym.name()?;
    let mapped = match name {
        "Return" | "KP_Enter" => "Return",
        "BackSpace" => "BackSpace",
        "Tab" | "KP_Tab" => "Tab",
        "Escape" => "Escape",
        "Delete" => "Delete",
        "Home" => "Home",
        "End" => "End",
        "Page_Up" => "Page_Up",
        "Page_Down" => "Page_Down",
        "Insert" => "Insert",
        "Print" => "Print",
        "Pause" => "Pause",
        _ if sym.is_function_key() => name,
        _ => return None,
    };
    Some(mapped.to_string())
}

/// Returns `(row_y, main_x, main_y, main_w, main_h, prev_x, next_x)`.
fn control_rects(w: f64, row: usize, id: SettingId) -> (f64, f64, f64, f64, f64, f64, f64) {
    let y = CONTENT_Y + row as f64 * ROW_H;
    let cy = y + (ROW_H - 30.0) / 2.0;
    match kind(id) {
        Kind::Toggle => {
            let s = 22.0;
            let x = w - PAD - s - 6.0;
            (y, x, y + (ROW_H - s) / 2.0, s, s, 0.0, 0.0)
        }
        Kind::Cycle => {
            let bw = 170.0;
            let x = w - PAD - bw - 4.0;
            (y, x, cy, bw, 30.0, 0.0, 0.0)
        }
        Kind::Stepper => {
            let bw = 32.0;
            let vw = 88.0;
            let total = bw * 2.0 + vw;
            let x = w - PAD - total - 4.0;
            (y, x + bw, cy, vw, 30.0, x, x + bw + vw)
        }
        Kind::Text => {
            let fw = 380.0;
            let x = (w - PAD - fw - 4.0).max(260.0);
            (y, x, cy, fw, 30.0, 0.0, 0.0)
        }
        Kind::Hotkey => {
            let bw = 210.0;
            let x = w - PAD - bw - 4.0;
            (y, x, cy, bw, 30.0, 0.0, 0.0)
        }
    }
}

pub struct TextEdit {
    pub id: SettingId,
    pub cursor: usize,
    pub original: String,
}

pub struct SettingsUi {
    /// Layer-shell fallback surface (None when running under xdg-shell).
    pub layer: Option<LayerSurface>,
    /// xdg-shell toplevel — compositor-managed move/resize, no ghosting.
    pub window: Option<Window>,
    pub wl: wl_surface::WlSurface,
    pub ox: i32,
    pub oy: i32,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub configured: bool,
    pub dirty: bool,
    /// Output geometry (workspace coords) for clamping during move/resize.
    pub ow: f64,
    pub oh: f64,
    /// Title-bar drag state: (press lx, press ly, window x0, window y0).
    /// Pointer coords are surface-local, so the window origin at press is
    /// needed to compute the workspace delta correctly.
    pub drag: Option<(f64, f64, i32, i32)>,
    /// Corner resize state: (w, h, grab x, grab y).
    pub resize: Option<(f64, f64, f64, f64)>,
    pub config: Config,
    pub tab: Tab,
    pub hover: Option<SetHit>,
    pub edit: Option<TextEdit>,
    pub capturing_hotkey: Option<SettingId>,
    pub status: String,
    pub status_error: bool,
    pub saved_at: Option<String>,
}

impl App {
    pub fn open_settings(&mut self) {
        self.settings_ui = None;
        let outs = self.outputs();
        if outs.is_empty() {
            log::warn!("no outputs for settings window");
            return;
        }
        let target = self
            .cursor_pos
            .and_then(|(px, py)| {
                outs.iter().find(|o| {
                    px >= o.1 as f64
                        && px < (o.1 + o.3) as f64
                        && py >= o.2 as f64
                        && py < (o.2 + o.4) as f64
                })
            })
            .unwrap_or(&outs[0])
            .clone();
        let (out_wl, ox, oy, ow, oh, _scale, _name) = target;
        let w = SETTINGS_W.min(ow as f64 - 24.0).max(620.0);
        let h = SETTINGS_H.min(oh as f64 - 24.0).max(540.0);
        let x = ox + ((ow as f64 - w) / 2.0).round() as i32;
        let y = oy + ((oh as f64 - h) / 2.0).round() as i32;

        let wl = self.compositor.create_surface(&self.qh);
        // Prefer xdg-shell: the compositor drives interactive move/resize
        // (title-bar drag + corner grip), which repaints correctly — moving a
        // layer surface via margins leaves ghosting on KWin.
        let window = self.xdg_shell.as_ref().map(|shell| {
            let win = shell.create_window(
                wl.clone(),
                WindowDecorations::ClientOnly,
                &self.qh,
            );
            win.set_title("WaySetting");
            win.set_app_id("waypin");
            win.set_min_size(Some((SETTINGS_MIN_W as u32, SETTINGS_MIN_H as u32)));
            win
        });
        let layer = if window.is_none() {
            let layer = self.layer_shell.create_layer_surface(
                &self.qh,
                wl.clone(),
                Layer::Top,
                Some("waypin-settings"),
                Some(&out_wl),
            );
            layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            layer.set_size(w as u32, h as u32);
            layer.set_margin(y - oy, 0, 0, x - ox);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            layer.commit();
            Some(layer)
        } else {
            // Prime the xdg configure round-trip: commit an empty surface.
            wl.commit();
            None
        };

        self.settings_ui = Some(SettingsUi {
            layer,
            window,
            wl,
            ox,
            oy,
            x,
            y,
            w: w as u32,
            h: h as u32,
            configured: false,
            dirty: true,
            ow: ow as f64,
            oh: oh as f64,
            drag: None,
            resize: None,
            config: self.config.clone(),
            tab: Tab::General,
            hover: None,
            edit: None,
            capturing_hotkey: None,
            status: "所有更改自动保存".into(),
            status_error: false,
            saved_at: None,
        });
        self.focus = crate::app::Focus::Settings;
    }

    pub fn settings_configure(&mut self, w: u32, h: u32) {
        let Some(ui) = self.settings_ui.as_mut() else {
            return;
        };
        if ui.layer.is_none() && w == 0 && h == 0 {
            // First xdg configure without a suggested size: keep defaults.
        }
        if w > 0 {
            ui.w = w;
        }
        if h > 0 {
            ui.h = h;
        }
        ui.configured = true;
        ui.dirty = true;
        log::debug!("settings configured {w}x{h}");
    }

    pub fn settings_redraw(&mut self) {
        let Some(ui) = self.settings_ui.as_mut() else {
            return;
        };
        if !ui.configured || ui.w == 0 || ui.h == 0 {
            return;
        }
        ui.dirty = false;
        let ui = self.settings_ui.as_ref().unwrap();
        let wl = ui.wl.clone();
        paint_buffer(&mut self.pool, &wl, ui.w, ui.h, |ctx| {
            draw_settings(ctx, ui);
        });
        wl.commit();
    }

    pub fn close_settings(&mut self) {
        if self
            .settings_ui
            .as_ref()
            .map(|u| u.edit.is_some())
            .unwrap_or(false)
        {
            self.settings_commit_edit();
        }
        self.settings_ui = None;
        if self.focus == crate::app::Focus::Settings {
            self.focus = crate::app::Focus::None;
        }
    }

    fn settings_set_status(&mut self, msg: &str, error: bool) {
        if let Some(ui) = self.settings_ui.as_mut() {
            ui.status = msg.to_string();
            ui.status_error = error;
            ui.dirty = true;
        }
    }

    fn settings_saved_status(&self) -> String {
        self.settings_ui
            .as_ref()
            .and_then(|u| u.saved_at.as_ref().map(|t| format!("已保存 {t}")))
            .unwrap_or_else(|| "所有更改自动保存".into())
    }

    /// Sanitize, apply to the running app and persist the working config.
    fn settings_apply_and_save(&mut self, status_override: Option<String>) {
        let Some(ui) = self.settings_ui.as_mut() else {
            return;
        };
        ui.config.sanitize();
        let cfg = ui.config.clone();
        match cfg.save() {
            Ok(()) => {
                self.config = cfg;
                let now = chrono::Local::now().format("%H:%M:%S").to_string();
                ui.saved_at = Some(now.clone());
                ui.status_error = false;
                ui.status = status_override.unwrap_or_else(|| format!("已保存 {now}"));
                if let Some(h) = self.history_ui.as_mut() {
                    h.dirty = true;
                }
            }
            Err(e) => {
                log::error!("saving config failed: {e:#}");
                ui.status = format!("保存失败：{e:#}");
                ui.status_error = true;
            }
        }
        ui.dirty = true;
    }

    pub fn settings_commit_edit(&mut self) {
        let has_edit = self
            .settings_ui
            .as_mut()
            .map(|ui| ui.edit.take().is_some())
            .unwrap_or(false);
        if has_edit {
            self.settings_apply_and_save(None);
        }
    }

    fn settings_cancel_edit(&mut self) {
        let Some(ui) = self.settings_ui.as_mut() else {
            return;
        };
        let Some(edit) = ui.edit.take() else { return };
        if let Some(field) = field_text_mut(&mut ui.config, edit.id) {
            *field = edit.original;
        }
        ui.status = ui
            .saved_at
            .as_ref()
            .map(|t| format!("已保存 {t}"))
            .unwrap_or_else(|| "所有更改自动保存".into());
        ui.status_error = false;
        ui.dirty = true;
    }

    fn settings_cancel_capture(&mut self) {
        let had = self
            .settings_ui
            .as_mut()
            .map(|ui| ui.capturing_hotkey.take().is_some())
            .unwrap_or(false);
        if had {
            let status = self.settings_saved_status();
            self.settings_set_status(&status, false);
        }
    }

    fn settings_with_edit(&mut self, f: impl FnOnce(&mut String, &mut usize)) {
        let Some(ui) = self.settings_ui.as_mut() else {
            return;
        };
        let Some(edit) = ui.edit.as_mut() else { return };
        let id = edit.id;
        let Some(field) = field_text_mut(&mut ui.config, id) else {
            return;
        };
        f(field, &mut edit.cursor);
        ui.dirty = true;
    }

    fn settings_move_cursor(&mut self, target: CursorMove) {
        let Some(ui) = self.settings_ui.as_mut() else {
            return;
        };
        let Some(edit) = ui.edit.as_mut() else { return };
        let len = field_text(&ui.config, edit.id).chars().count();
        edit.cursor = match target {
            CursorMove::Left => edit.cursor.saturating_sub(1),
            CursorMove::Right => (edit.cursor + 1).min(len),
            CursorMove::Home => 0,
            CursorMove::End => len,
        };
        ui.dirty = true;
    }

    fn settings_cycle_tab(&mut self, dir: i32) {
        let Some(ui) = self.settings_ui.as_mut() else {
            return;
        };
        let n = TABS.len() as i32;
        let next = ((tab_index(ui.tab) as i32 + dir) % n + n) % n;
        let tab = TABS[next as usize];
        if ui.tab != tab {
            ui.tab = tab;
            ui.hover = None;
            ui.dirty = true;
        }
    }

    fn settings_hit(&self, lx: f64, ly: f64) -> Option<SetHit> {
        let ui = self.settings_ui.as_ref()?;
        let w = ui.w as f64;
        let h = ui.h as f64;
        // Resize grip (bottom-right corner) wins over everything else.
        if lx >= w - GRIP && ly >= h - GRIP {
            return Some(SetHit::Resize);
        }
        // Title bar (header top strip) drags the window.
        if ly < HEADER_H - 26.0 && lx < w - 170.0 {
            return Some(SetHit::Drag);
        }
        let footer_y = h - FOOTER_H;
        if ly >= footer_y {
            let bh = 32.0;
            let by = footer_y + (FOOTER_H - bh) / 2.0;
            let done_x = w - PAD - 104.0;
            let def_x = done_x - 10.0 - 112.0;
            if lx >= done_x && lx <= done_x + 104.0 && ly >= by && ly <= by + bh {
                return Some(SetHit::Done);
            }
            if lx >= def_x && lx <= def_x + 112.0 && ly >= by && ly <= by + bh {
                return Some(SetHit::Defaults);
            }
            return None;
        }
        if ly >= HEADER_H && ly < CONTENT_Y {
            let mut x = PAD;
            for tab in TABS {
                if lx >= x && lx <= x + TAB_W {
                    return Some(SetHit::Tab(tab));
                }
                x += TAB_W + TAB_GAP;
            }
            return None;
        }
        if ly < CONTENT_Y {
            return None;
        }
        let rows = rows_for(ui.tab);
        let row = ((ly - CONTENT_Y) / ROW_H).floor() as usize;
        if row >= rows.len() {
            return None;
        }
        let id = rows[row];
        let (_y, mx, my, mw, mh, px, nx) = control_rects(w, row, id);
        match kind(id) {
            Kind::Toggle => {
                if lx >= w * 0.5 && lx <= w - 8.0 {
                    Some(SetHit::Row(id, Part::Main))
                } else {
                    None
                }
            }
            Kind::Cycle | Kind::Text | Kind::Hotkey => {
                if lx >= mx && lx <= mx + mw && ly >= my && ly <= my + mh {
                    Some(SetHit::Row(id, Part::Main))
                } else {
                    None
                }
            }
            Kind::Stepper => {
                if ly < my || ly > my + mh {
                    return None;
                }
                if lx >= px && lx <= px + 32.0 {
                    Some(SetHit::Row(id, Part::Prev))
                } else if lx >= nx && lx <= nx + 32.0 {
                    Some(SetHit::Row(id, Part::Next))
                } else if lx >= mx && lx <= mx + mw {
                    Some(SetHit::Row(id, Part::Main))
                } else {
                    None
                }
            }
        }
    }

    fn settings_apply_hit(&mut self, hit: SetHit) {
        match hit {
            // Interactive handles are consumed by the pointer handlers.
            SetHit::Drag | SetHit::Resize => {}
            SetHit::Done => {
                self.settings_commit_edit();
                self.close_settings();
            }
            SetHit::Defaults => {
                if let Some(ui) = self.settings_ui.as_mut() {
                    ui.edit = None;
                    ui.capturing_hotkey = None;
                    ui.config = Config::default();
                    ui.hover = None;
                    ui.dirty = true;
                }
                self.settings_apply_and_save(Some("已恢复默认设置并保存".into()));
            }
            SetHit::Tab(tab) => {
                self.settings_commit_edit();
                self.settings_cancel_capture();
                if let Some(ui) = self.settings_ui.as_mut() {
                    if ui.tab != tab {
                        ui.tab = tab;
                        ui.hover = None;
                        ui.dirty = true;
                    }
                }
            }
            SetHit::Row(id, part) => match kind(id) {
                Kind::Toggle => {
                    if id == SettingId::Autostart {
                        let target = !config::autostart_enabled();
                        match config::set_autostart(target) {
                            Ok(v) => {
                                let msg = if v {
                                    "开机自启已开启".to_string()
                                } else {
                                    "开机自启已关闭".to_string()
                                };
                                self.settings_apply_and_save(Some(msg));
                            }
                            Err(e) => {
                                log::warn!("autostart toggle failed: {e:#}");
                                self.settings_set_status(&format!("开机自启设置失败：{e:#}"), true);
                            }
                        }
                    } else {
                        let Some(ui) = self.settings_ui.as_mut() else {
                            return;
                        };
                        let cur = toggle_value(&ui.config, id);
                        set_toggle(&mut ui.config, id, !cur);
                        ui.dirty = true;
                        self.settings_apply_and_save(None);
                    }
                }
                Kind::Cycle => {
                    let Some(ui) = self.settings_ui.as_mut() else {
                        return;
                    };
                    match id {
                        SettingId::Format => cycle_format(&mut ui.config),
                        SettingId::Theme => cycle_theme(&mut ui.config),
                        SettingId::DefaultColor => cycle_color(&mut ui.config),
                        SettingId::PicgoBackend => cycle_picgo_backend(&mut ui.config),
                        SettingId::UploadCopyFormat => cycle_upload_copy_format(&mut ui.config),
                        _ => {}
                    }
                    ui.dirty = true;
                    self.settings_apply_and_save(None);
                }
                Kind::Stepper => {
                    if matches!(part, Part::Prev | Part::Next) {
                        let dir = if part == Part::Prev { -1 } else { 1 };
                        let Some(ui) = self.settings_ui.as_mut() else {
                            return;
                        };
                        step_value(&mut ui.config, id, dir);
                        ui.dirty = true;
                        self.settings_apply_and_save(None);
                    }
                }
                Kind::Text => {
                    let Some(ui) = self.settings_ui.as_mut() else {
                        return;
                    };
                    let value = field_text(&ui.config, id).to_string();
                    let cursor = value.chars().count();
                    ui.edit = Some(TextEdit {
                        id,
                        cursor,
                        original: value,
                    });
                    ui.capturing_hotkey = None;
                    ui.status = "编辑中 · Enter 确认，Esc 取消".into();
                    ui.status_error = false;
                    ui.dirty = true;
                }
                Kind::Hotkey => {
                    let Some(ui) = self.settings_ui.as_mut() else {
                        return;
                    };
                    if ui.capturing_hotkey == Some(id) {
                        return;
                    }
                    ui.edit = None;
                    ui.capturing_hotkey = Some(id);
                    ui.status = "请按下新的快捷键（Esc 取消）".into();
                    ui.status_error = false;
                    ui.dirty = true;
                }
            },
        }
    }

    fn settings_finish_capture(&mut self, chord: String) {
        let Some(ui) = self.settings_ui.as_mut() else {
            return;
        };
        let Some(id) = ui.capturing_hotkey else {
            return;
        };
        let dup = HOTKEY_ROWS.iter().any(|&other| {
            other != id && hotkey_value(&ui.config, other).eq_ignore_ascii_case(&chord)
        });
        if dup {
            ui.status = "该快捷键已被其他功能占用".into();
            ui.status_error = true;
            ui.dirty = true;
            return;
        }
        ui.capturing_hotkey = None;
        set_hotkey(&mut ui.config, id, chord);
        ui.dirty = true;
        self.settings_apply_and_save(Some(
            "快捷键已保存 · 重启后生效；若无效请在系统设置中确认".into(),
        ));
    }

    pub fn settings_save(&mut self) {
        self.settings_commit_edit();
        self.settings_apply_and_save(None);
        self.close_settings();
    }

    pub fn settings_pointer(&mut self, event: &PointerEvent) {
        let (lx, ly) = event.position;
        match event.kind {
            PointerEventKind::Motion { .. } => {
                // Active move / resize follows the pointer regardless of hits.
                let (mut moved, mut resized) = (false, false);
                if let Some(ui) = self.settings_ui.as_mut() {
                    if ui.window.is_some() {
                        // xdg-shell: the compositor drives move/resize from
                        // the press event; motion needs no work here.
                        moved = ui.drag.is_some();
                        resized = ui.resize.is_some();
                        if moved || resized {
                            return;
                        }
                    }
                    if let Some((lx0, ly0, x0, y0)) = ui.drag {
                        // The window origin at press plus the workspace delta
                        // of the pointer. Using surface-local deltas directly
                        // would run away: moving the surface changes lx/ly.
                        let ws_x = ui.x as f64 + lx;
                        let ws_y = ui.y as f64 + ly;
                        let x0f = x0 as f64;
                        let y0f = y0 as f64;
                        let nx = (x0f + ws_x - (x0f + lx0))
                            .round()
                            .clamp(ui.ox as f64, ui.ox as f64 + ui.ow - 100.0) as i32;
                        let ny = (y0f + ws_y - (y0f + ly0))
                            .round()
                            .clamp(ui.oy as f64, ui.oy as f64 + ui.oh - 80.0) as i32;
                        if nx != ui.x || ny != ui.y {
                            ui.x = nx;
                            ui.y = ny;
                            if let Some(layer) = &ui.layer {
                                layer.set_margin(ui.y - ui.oy, 0, 0, ui.x - ui.ox);
                            }
                            ui.wl.commit();
                        }
                        moved = true;
                    } else if let Some((w0, h0, gx, gy)) = ui.resize {
                        let max_w = (ui.ow - 24.0).max(SETTINGS_MIN_W);
                        let max_h = (ui.oh - 24.0).max(SETTINGS_MIN_H);
                        let nw = ((w0 + (lx - gx).round()) as f64)
                            .clamp(SETTINGS_MIN_W, max_w) as u32;
                        let nh = ((h0 + (ly - gy).round()) as f64)
                            .clamp(SETTINGS_MIN_H, max_h) as u32;
                        if nw != ui.w || nh != ui.h {
                            if let Some(layer) = &ui.layer {
                                layer.set_size(nw, nh);
                            }
                            ui.w = nw;
                            ui.h = nh;
                            ui.wl.commit();
                            ui.dirty = true;
                        }
                        resized = true;
                    }
                    if moved || resized {
                        return;
                    }
                }
                let hit = self.settings_hit(lx, ly);
                if let Some(ui) = self.settings_ui.as_mut() {
                    if ui.hover != hit {
                        ui.hover = hit;
                        ui.dirty = true;
                    }
                }
                // Cursor feedback for the drag / resize handles.
                if let Some(ptr) = self.themed_pointer.as_ref() {
                    let icon = match hit {
                        Some(SetHit::Drag) => Some(CursorIcon::Move),
                        Some(SetHit::Resize) => Some(CursorIcon::NwseResize),
                        _ => Some(CursorIcon::Default),
                    };
                    if let Some(icon) = icon {
                        let _ = ptr.set_cursor(&self.conn, icon);
                    }
                }
            }
            PointerEventKind::Leave { .. } => {
                if let Some(ui) = self.settings_ui.as_mut() {
                    if ui.hover.is_some() {
                        ui.hover = None;
                        ui.dirty = true;
                    }
                }
            }
            PointerEventKind::Press { button, serial, .. } => {
                if button != BTN_LEFT {
                    return;
                }
                // Begin interactive move / resize.
                let handle = self.settings_ui.as_ref().and_then(|ui| {
                    self.settings_hit(lx, ly).map(|hit| (hit, ui.w as f64, ui.h as f64))
                });
                if let Some((hit, w, h)) = handle {
                    match hit {
                        SetHit::Drag => {
                            if let Some(ui) = self.settings_ui.as_mut() {
                                ui.drag = Some((lx, ly, ui.x, ui.y));
                            }
                            // xdg-shell: let the compositor run an interactive
                            // move (no ghosting — it repaints under the window).
                            if let (Some(window), Some(seat)) =
                                (self.settings_ui.as_ref().unwrap().window.as_ref(), self.seat.as_ref())
                            {
                                window.move_(seat, serial);
                            }
                            return;
                        }
                        SetHit::Resize => {
                            if let Some(ui) = self.settings_ui.as_mut() {
                                ui.resize = Some((w, h, lx, ly));
                            }
                            if let (Some(window), Some(seat)) =
                                (self.settings_ui.as_ref().unwrap().window.as_ref(), self.seat.as_ref())
                            {
                                window.resize(seat, serial, ResizeEdge::BottomRight);
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                let hit = self.settings_hit(lx, ly);
                // Clicking anywhere else cancels an in-progress shortcut capture.
                let same_hotkey = match (
                    hit,
                    self.settings_ui.as_ref().and_then(|u| u.capturing_hotkey),
                ) {
                    (Some(SetHit::Row(id, _)), Some(active)) => id == active,
                    _ => false,
                };
                if !same_hotkey {
                    self.settings_cancel_capture();
                }
                // Clicking outside an active text field commits it first.
                let editing_id = self
                    .settings_ui
                    .as_ref()
                    .and_then(|u| u.edit.as_ref().map(|e| e.id));
                if let Some(eid) = editing_id {
                    let same_field = matches!(hit, Some(SetHit::Row(id, _)) if id == eid);
                    if !same_field {
                        self.settings_commit_edit();
                    }
                }
                if let Some(hit) = self.settings_hit(lx, ly) {
                    self.settings_apply_hit(hit);
                }
            }
            PointerEventKind::Release { button, .. } => {
                if button != BTN_LEFT {
                    return;
                }
                if let Some(ui) = self.settings_ui.as_mut() {
                    if ui.drag.take().is_some() || ui.resize.take().is_some() {
                        // Recommit once so a pending size change settles.
                        ui.wl.commit();
                        ui.dirty = true;
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                let delta = crate::app::axis_steps(&vertical);
                if delta != 0.0 {
                    let Some(ui) = self.settings_ui.as_ref() else {
                        return;
                    };
                    let rows = rows_for(ui.tab);
                    let row = ((ly - CONTENT_Y) / ROW_H).floor() as i32;
                    if row >= 0 && (row as usize) < rows.len() {
                        let id = rows[row as usize];
                        if kind(id) == Kind::Stepper {
                            if let Some(ui) = self.settings_ui.as_mut() {
                                step_value(&mut ui.config, id, if delta > 0.0 { -1 } else { 1 });
                                ui.dirty = true;
                            }
                            self.settings_apply_and_save(None);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn settings_key(&mut self, event: KeyEvent, mods: Modifiers) {
        let sym = event.keysym;

        // --- inline text field editing ------------------------------------
        if self
            .settings_ui
            .as_ref()
            .and_then(|u| u.edit.as_ref())
            .is_some()
        {
            match sym {
                Keysym::Escape => self.settings_cancel_edit(),
                Keysym::Return | Keysym::KP_Enter => self.settings_commit_edit(),
                Keysym::BackSpace => self.settings_with_edit(|s, c| edit_backspace(s, c)),
                Keysym::Delete => self.settings_with_edit(|s, c| edit_delete(s, c)),
                Keysym::Left => self.settings_move_cursor(CursorMove::Left),
                Keysym::Right => self.settings_move_cursor(CursorMove::Right),
                Keysym::Home => self.settings_move_cursor(CursorMove::Home),
                Keysym::End => self.settings_move_cursor(CursorMove::End),
                Keysym::u | Keysym::U if mods.ctrl => {
                    self.settings_with_edit(|s, c| {
                        s.clear();
                        *c = 0;
                    });
                }
                _ => {
                    if !mods.ctrl && !mods.alt && !mods.logo {
                        if let Some(text) = event.utf8.as_deref() {
                            if !text.is_empty() && !text.chars().any(|c| c.is_control()) {
                                let text = text.to_string();
                                self.settings_with_edit(|s, c| edit_insert(s, c, &text));
                            }
                        }
                    }
                }
            }
            return;
        }

        // --- shortcut capture ---------------------------------------------
        if self
            .settings_ui
            .as_ref()
            .and_then(|u| u.capturing_hotkey)
            .is_some()
        {
            if sym == Keysym::Escape {
                self.settings_cancel_capture();
                return;
            }
            if sym.is_modifier_key() {
                return;
            }
            let Some(key) = hotkey_key_name(sym) else {
                self.settings_set_status("不支持的按键，请换一个组合键", true);
                return;
            };
            let mut parts: Vec<&str> = Vec::with_capacity(5);
            if mods.ctrl {
                parts.push("CTRL");
            }
            if mods.alt {
                parts.push("ALT");
            }
            if mods.shift {
                parts.push("SHIFT");
            }
            if mods.logo {
                parts.push("LOGO");
            }
            let is_fn = key.starts_with('F')
                && key.len() >= 2
                && key[1..].chars().all(|c| c.is_ascii_digit());
            if parts.is_empty() && !is_fn {
                self.settings_set_status(
                    "快捷键需包含 Ctrl / Alt / Shift / Logo，或使用 F1–F12",
                    true,
                );
                return;
            }
            parts.push(&key);
            let chord = parts.join("+");
            let Some(chord) = config::normalize_hotkey(&chord) else {
                self.settings_set_status("无效的快捷键组合", true);
                return;
            };
            self.settings_finish_capture(chord);
            return;
        }

        // --- normal navigation --------------------------------------------
        match sym {
            Keysym::Escape => self.close_settings(),
            Keysym::Return | Keysym::KP_Enter => {
                self.settings_commit_edit();
                self.close_settings();
            }
            Keysym::Tab => self.settings_cycle_tab(if mods.shift { -1 } else { 1 }),
            Keysym::Left => self.settings_cycle_tab(-1),
            Keysym::Right => self.settings_cycle_tab(1),
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
enum CursorMove {
    Left,
    Right,
    Home,
    End,
}

struct Palette {
    dark: bool,
    panel: [f64; 4],
    border: [f64; 4],
    row_alt: [f64; 4],
    row_hover: [f64; 4],
    separator: [f64; 4],
    text: [f32; 4],
    dim: [f32; 4],
    control_bg: [f64; 4],
    control_border: [f64; 4],
    field_bg: [f64; 4],
    field_border: [f64; 4],
    hover: [f64; 4],
    accent: [f64; 4],
    accent_soft: [f64; 4],
    ok: [f32; 4],
    error: [f32; 4],
}

impl Palette {
    fn new(dark: bool) -> Self {
        if dark {
            Palette {
                dark,
                panel: [0.085, 0.09, 0.105, 0.985],
                border: [1.0, 1.0, 1.0, 0.10],
                row_alt: [1.0, 1.0, 1.0, 0.022],
                row_hover: [1.0, 1.0, 1.0, 0.055],
                separator: [1.0, 1.0, 1.0, 0.045],
                text: [0.93, 0.94, 0.97, 1.0],
                dim: [0.58, 0.61, 0.68, 1.0],
                control_bg: [1.0, 1.0, 1.0, 0.08],
                control_border: [1.0, 1.0, 1.0, 0.10],
                field_bg: [0.0, 0.0, 0.0, 0.22],
                field_border: [1.0, 1.0, 1.0, 0.12],
                hover: [0.24, 0.52, 1.0, 0.90],
                accent: [0.24, 0.52, 1.0, 0.95],
                accent_soft: [0.24, 0.52, 1.0, 0.18],
                ok: [0.36, 0.84, 0.52, 1.0],
                error: [1.0, 0.45, 0.42, 1.0],
            }
        } else {
            Palette {
                dark,
                panel: [0.965, 0.97, 0.98, 0.99],
                border: [0.0, 0.0, 0.0, 0.12],
                row_alt: [0.0, 0.0, 0.0, 0.025],
                row_hover: [0.0, 0.0, 0.0, 0.055],
                separator: [0.0, 0.0, 0.0, 0.06],
                text: [0.11, 0.12, 0.16, 1.0],
                dim: [0.40, 0.43, 0.50, 1.0],
                control_bg: [0.0, 0.0, 0.0, 0.055],
                control_border: [0.0, 0.0, 0.0, 0.10],
                field_bg: [1.0, 1.0, 1.0, 0.72],
                field_border: [0.0, 0.0, 0.0, 0.14],
                hover: [0.16, 0.46, 1.0, 0.92],
                accent: [0.12, 0.42, 1.0, 0.95],
                accent_soft: [0.16, 0.46, 1.0, 0.14],
                ok: [0.10, 0.58, 0.30, 1.0],
                error: [0.82, 0.18, 0.16, 1.0],
            }
        }
    }
}

fn draw_clipped_text(
    ctx: &CairoContext,
    text: &str,
    x: f64,
    y: f64,
    max_w: f64,
    size: f64,
    color: [f32; 4],
    bold: bool,
) {
    ctx.save();
    ctx.rectangle(x, y - 2.0, max_w.max(1.0), size + 8.0);
    ctx.clip();
    draw_text(ctx, text, x, y, size, color, bold);
    ctx.restore();
}

fn draw_settings(ctx: &CairoContext, ui: &SettingsUi) {
    let w = ui.w as f64;
    let h = ui.h as f64;
    let t = Palette::new(ui.config.theme != "light");

    // Panel background.
    rounded_rect_path(ctx, 0.0, 0.0, w, h, 16.0);
    ctx.set_source_rgba(t.panel[0], t.panel[1], t.panel[2], t.panel[3]);
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(t.border[0], t.border[1], t.border[2], t.border[3]);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();

    // Resize grip (bottom-right corner).
    for i in 0..3 {
        let off = 6.0 + i as f64 * 5.0;
        ctx.move_to(w - off, h - 5.0);
        ctx.line_to(w - 5.0, h - off);
        ctx.set_source_rgba(
            t.dim[0] as f64,
            t.dim[1] as f64,
            t.dim[2] as f64,
            t.dim[3] as f64,
        );
        ctx.set_line_width(1.6);
        let _ = ctx.stroke();
    }

    // Header.
    draw_text(ctx, "WaySetting", PAD, 13.0, 22.0, t.text, true);
    draw_text(ctx, "WayPin 偏好设置", PAD, 42.0, 12.0, t.dim, false);
    let status_color = if ui.status_error { t.error } else { t.ok };
    let (sw, _) = measure_text(&ui.status, 12.5, false);
    let sx = (w - PAD - sw - 14.0).max(PAD + 180.0);
    ctx.arc(sx, 24.0, 3.5, 0.0, std::f64::consts::TAU);
    ctx.set_source_rgba(
        status_color[0] as f64,
        status_color[1] as f64,
        status_color[2] as f64,
        1.0,
    );
    let _ = ctx.fill();
    draw_text(ctx, &ui.status, sx + 10.0, 16.0, 12.5, status_color, false);

    // Tabs.
    let tab_y = HEADER_H + (TABS_H - 32.0) / 2.0;
    let mut x = PAD;
    for tab in TABS {
        let rect = (x, tab_y, TAB_W, 32.0);
        let active = tab == ui.tab;
        let hover = ui.hover == Some(SetHit::Tab(tab));
        rounded_rect_path(ctx, rect.0, rect.1, rect.2, rect.3, 8.0);
        if active {
            ctx.set_source_rgba(
                t.accent_soft[0],
                t.accent_soft[1],
                t.accent_soft[2],
                t.accent_soft[3],
            );
        } else if hover {
            ctx.set_source_rgba(
                t.control_bg[0],
                t.control_bg[1],
                t.control_bg[2],
                t.control_bg[3] + 0.04,
            );
        } else {
            ctx.set_source_rgba(0.0, 0.0, 0.0, 0.0);
        }
        let _ = ctx.fill();
        let label_color = if active {
            if t.dark {
                [0.62, 0.80, 1.0, 1.0]
            } else {
                [0.10, 0.36, 0.86, 1.0]
            }
        } else {
            t.dim
        };
        draw_text_centered(ctx, tab_label(tab), rect, 13.5, label_color, active);
        if active {
            rounded_rect_path(ctx, x + 26.0, tab_y + 32.0 - 2.0, TAB_W - 52.0, 2.0, 1.0);
            ctx.set_source_rgba(t.accent[0], t.accent[1], t.accent[2], 1.0);
            let _ = ctx.fill();
        }
        x += TAB_W + TAB_GAP;
    }
    ctx.set_source_rgba(
        t.separator[0],
        t.separator[1],
        t.separator[2],
        t.separator[3],
    );
    ctx.set_line_width(1.0);
    ctx.move_to(PAD, CONTENT_Y - 1.0);
    ctx.line_to(w - PAD, CONTENT_Y - 1.0);
    let _ = ctx.stroke();

    // Rows.
    let rows = rows_for(ui.tab);
    for (row, id) in rows.iter().copied().enumerate() {
        let (y, mx, my, mw, mh, px, nx) = control_rects(w, row, id);
        if row % 2 == 1 {
            rounded_rect_path(
                ctx,
                PAD - 8.0,
                y + 1.0,
                w - 2.0 * (PAD - 8.0),
                ROW_H - 2.0,
                7.0,
            );
            ctx.set_source_rgba(t.row_alt[0], t.row_alt[1], t.row_alt[2], t.row_alt[3]);
            let _ = ctx.fill();
        }
        let hover_row = matches!(ui.hover, Some(SetHit::Row(hid, _)) if hid == id);
        if hover_row && kind(id) != Kind::Toggle {
            rounded_rect_path(
                ctx,
                PAD - 8.0,
                y + 1.0,
                w - 2.0 * (PAD - 8.0),
                ROW_H - 2.0,
                7.0,
            );
            ctx.set_source_rgba(
                t.row_hover[0],
                t.row_hover[1],
                t.row_hover[2],
                t.row_hover[3],
            );
            let _ = ctx.fill();
        }
        draw_text(
            ctx,
            row_label(id),
            PAD + 2.0,
            y + 11.5,
            14.0,
            t.text,
            hover_row,
        );

        match kind(id) {
            Kind::Toggle => {
                let checked = toggle_value(&ui.config, id);
                ui::draw_checkbox(ctx, mx, my, mw, checked, t.dark);
            }
            Kind::Cycle => {
                let hover = ui.hover == Some(SetHit::Row(id, Part::Main));
                rounded_rect_path(ctx, mx, my, mw, mh, 7.0);
                if hover {
                    ctx.set_source_rgba(t.hover[0], t.hover[1], t.hover[2], t.hover[3]);
                } else {
                    ctx.set_source_rgba(
                        t.control_bg[0],
                        t.control_bg[1],
                        t.control_bg[2],
                        t.control_bg[3],
                    );
                }
                let _ = ctx.fill_preserve();
                ctx.set_source_rgba(
                    t.control_border[0],
                    t.control_border[1],
                    t.control_border[2],
                    t.control_border[3],
                );
                ctx.set_line_width(1.0);
                let _ = ctx.stroke();
                let fg = if hover { [1.0, 1.0, 1.0, 1.0] } else { t.text };
                if id == SettingId::DefaultColor {
                    let color = config::parse_hex_color(&ui.config.default_color)
                        .unwrap_or([1.0, 0.231, 0.188, 1.0]);
                    rounded_rect_path(ctx, mx + 12.0, my + 7.0, 16.0, 16.0, 4.0);
                    ctx.set_source_rgba(
                        color[0] as f64,
                        color[1] as f64,
                        color[2] as f64,
                        color[3] as f64,
                    );
                    let _ = ctx.fill_preserve();
                    ctx.set_source_rgba(1.0, 1.0, 1.0, 0.55);
                    ctx.set_line_width(1.0);
                    let _ = ctx.stroke();
                    draw_text(
                        ctx,
                        &ui.config.default_color,
                        mx + 38.0,
                        my + 6.0,
                        13.5,
                        fg,
                        false,
                    );
                } else {
                    let label = match id {
                        SettingId::Format => format_label(&ui.config),
                        SettingId::Theme => theme_label(&ui.config),
                        SettingId::PicgoBackend => picgo_backend_label(&ui.config),
                        SettingId::UploadCopyFormat => upload_copy_format_label(&ui.config),
                        _ => "",
                    };
                    draw_text_centered(ctx, label, (mx, my, mw - 14.0, mh), 13.5, fg, false);
                }
                // Chevron hint.
                ctx.set_source_rgba(fg[0] as f64, fg[1] as f64, fg[2] as f64, 0.75);
                ctx.set_line_width(1.6);
                ctx.set_line_cap(cairo::LineCap::Round);
                ctx.move_to(mx + mw - 20.0, my + 10.5);
                ctx.line_to(mx + mw - 16.0, my + 15.0);
                ctx.line_to(mx + mw - 20.0, my + 19.5);
                let _ = ctx.stroke();
            }
            Kind::Stepper => {
                let prev_hover = ui.hover == Some(SetHit::Row(id, Part::Prev));
                let next_hover = ui.hover == Some(SetHit::Row(id, Part::Next));
                for (bx, is_plus, hover) in [(px, false, prev_hover), (nx, true, next_hover)] {
                    rounded_rect_path(ctx, bx, my, 32.0, mh, 7.0);
                    if hover {
                        ctx.set_source_rgba(t.hover[0], t.hover[1], t.hover[2], t.hover[3]);
                    } else {
                        ctx.set_source_rgba(
                            t.control_bg[0],
                            t.control_bg[1],
                            t.control_bg[2],
                            t.control_bg[3],
                        );
                    }
                    let _ = ctx.fill_preserve();
                    ctx.set_source_rgba(
                        t.control_border[0],
                        t.control_border[1],
                        t.control_border[2],
                        t.control_border[3],
                    );
                    ctx.set_line_width(1.0);
                    let _ = ctx.stroke();
                    let cx = bx + 16.0;
                    let cy = my + mh / 2.0;
                    let icon = if hover {
                        [1.0, 1.0, 1.0, 1.0]
                    } else if t.dark {
                        [1.0, 1.0, 1.0, 0.92]
                    } else {
                        [0.12, 0.13, 0.18, 0.92]
                    };
                    ctx.set_source_rgba(icon[0], icon[1], icon[2], icon[3]);
                    ctx.set_line_width(1.8);
                    ctx.set_line_cap(cairo::LineCap::Round);
                    ctx.move_to(cx - 5.0, cy);
                    ctx.line_to(cx + 5.0, cy);
                    if is_plus {
                        ctx.move_to(cx, cy - 5.0);
                        ctx.line_to(cx, cy + 5.0);
                    }
                    let _ = ctx.stroke();
                }
                let val = stepper_value(&ui.config, id);
                draw_text_centered(ctx, &val, (mx, my, mw, mh), 13.5, t.text, false);
            }
            Kind::Text => {
                let editing = ui.edit.as_ref().filter(|e| e.id == id);
                let hover = ui.hover == Some(SetHit::Row(id, Part::Main));
                rounded_rect_path(ctx, mx, my, mw, mh, 7.0);
                ctx.set_source_rgba(t.field_bg[0], t.field_bg[1], t.field_bg[2], t.field_bg[3]);
                let _ = ctx.fill_preserve();
                if editing.is_some() {
                    ctx.set_source_rgba(t.accent[0], t.accent[1], t.accent[2], 1.0);
                    ctx.set_line_width(1.6);
                } else {
                    ctx.set_source_rgba(
                        t.field_border[0],
                        t.field_border[1],
                        t.field_border[2],
                        if hover { 0.28 } else { t.field_border[3] },
                    );
                    ctx.set_line_width(1.0);
                }
                let _ = ctx.stroke();
                let text = field_text(&ui.config, id);
                let inner_w = mw - 20.0;
                let (tw, _) = measure_text(text, 14.0, false);
                let scroll = if editing.is_some() {
                    (tw - inner_w + 14.0).max(0.0)
                } else {
                    0.0
                };
                ctx.save();
                rounded_rect_path(ctx, mx + 2.0, my + 2.0, mw - 4.0, mh - 4.0, 5.0);
                ctx.clip();
                draw_text(
                    ctx,
                    text,
                    mx + 10.0 - scroll,
                    my + 6.0,
                    14.0,
                    if text.is_empty() { t.dim } else { t.text },
                    false,
                );
                if let Some(edit) = editing {
                    let prefix: String = text.chars().take(edit.cursor).collect();
                    let cx = mx + 10.0 + measure_text(&prefix, 14.0, false).0 - scroll;
                    ctx.set_source_rgba(t.accent[0], t.accent[1], t.accent[2], 1.0);
                    ctx.set_line_width(1.5);
                    ctx.move_to(cx, my + 6.0);
                    ctx.line_to(cx, my + mh - 6.0);
                    let _ = ctx.stroke();
                }
                ctx.restore();
            }
            Kind::Hotkey => {
                let capturing = ui.capturing_hotkey == Some(id);
                let hover = ui.hover == Some(SetHit::Row(id, Part::Main));
                rounded_rect_path(ctx, mx, my, mw, mh, 7.0);
                if capturing {
                    ctx.set_source_rgba(t.accent_soft[0], t.accent_soft[1], t.accent_soft[2], 0.30);
                } else if hover {
                    ctx.set_source_rgba(t.hover[0], t.hover[1], t.hover[2], t.hover[3]);
                } else {
                    ctx.set_source_rgba(
                        t.control_bg[0],
                        t.control_bg[1],
                        t.control_bg[2],
                        t.control_bg[3],
                    );
                }
                let _ = ctx.fill_preserve();
                if capturing {
                    ctx.set_source_rgba(t.accent[0], t.accent[1], t.accent[2], 1.0);
                    ctx.set_line_width(1.6);
                } else {
                    ctx.set_source_rgba(
                        t.control_border[0],
                        t.control_border[1],
                        t.control_border[2],
                        t.control_border[3],
                    );
                    ctx.set_line_width(1.0);
                }
                let _ = ctx.stroke();
                let (label, color) = if capturing {
                    ("按下快捷键…".to_string(), {
                        if t.dark {
                            [0.68, 0.84, 1.0, 1.0]
                        } else {
                            [0.10, 0.36, 0.86, 1.0]
                        }
                    })
                } else {
                    let hk = hotkey_value(&ui.config, id).to_string();
                    let c = if hover { [1.0, 1.0, 1.0, 1.0] } else { t.text };
                    (hk, c)
                };
                draw_text_centered(ctx, &label, (mx, my, mw, mh), 13.5, color, false);
            }
        }
        // Row separator.
        ctx.set_source_rgba(
            t.separator[0],
            t.separator[1],
            t.separator[2],
            t.separator[3],
        );
        ctx.set_line_width(1.0);
        ctx.move_to(PAD, y + ROW_H - 0.5);
        ctx.line_to(w - PAD, y + ROW_H - 0.5);
        let _ = ctx.stroke();
    }

    // Hotkey help text.
    if ui.tab == Tab::Hotkeys {
        let hy = CONTENT_Y + HOTKEY_ROWS.len() as f64 * ROW_H + 26.0;
        rounded_rect_path(
            ctx,
            PAD - 8.0,
            hy - 14.0,
            w - 2.0 * (PAD - 8.0),
            256.0,
            10.0,
        );
        ctx.set_source_rgba(
            t.row_alt[0],
            t.row_alt[1],
            t.row_alt[2],
            t.row_alt[3] + 0.015,
        );
        let _ = ctx.fill();
        let lines = [
            "点击右侧按钮，然后按下新的组合键；Esc 取消。",
            "快捷键需包含 Ctrl / Alt / Shift / Logo，或使用 F1–F12。",
            "保存后需重启 WayPin；若 KDE 仍保留旧组合键，请在系统设置 → 快捷键 → WayPin 中调整：",
            "systemctl --user restart app-waypin",
            "标注 / 贴图编辑：1 / 2 线宽 · [ ] 或滚轮同效 · G 填充 / 矩形填充 / 文字背景",
            "标注 / 贴图编辑：Ctrl+1…6 固定色 · Ctrl+7 临时色 · Ctrl+8 色盘取色",
            "标注 / 贴图编辑：Ctrl+Z 撤销 · Ctrl+Y 重做 · Ctrl+Shift+Z 移除所有标注",
            "截图：拖动框选 · 单击选中元素/整屏 · Ctrl+O 识别选区文字 · Ctrl+Q 识别二维码 · Enter 复制",
            "贴图浏览：空格修补 · Ctrl+O 识别文字 · Ctrl+Q 识别二维码 · Ctrl+G 分组 · , / . 切 GIF 帧 · Ctrl+Space 播放",
            "贴图浏览：左/右键菜单 · 1/2 旋转 · 3/4 翻转",
            "GIF 录制：快捷键开始 / 停止；overlay 内 Ctrl+G 或 GIF 按钮录选区；首次在弹窗选屏",
            "历史：方向键选择 · Enter 复制 · Ctrl+P 贴图 · R 回放 · Del 删除",
        ];
        for (i, line) in lines.iter().enumerate() {
            draw_text(
                ctx,
                line,
                PAD + 4.0,
                hy + i as f64 * 20.0,
                12.5,
                t.dim,
                false,
            );
        }
    }

    // Footer.
    let footer_y = h - FOOTER_H;
    ctx.set_source_rgba(
        t.separator[0],
        t.separator[1],
        t.separator[2],
        t.separator[3],
    );
    ctx.set_line_width(1.0);
    ctx.move_to(PAD, footer_y + 1.0);
    ctx.line_to(w - PAD, footer_y + 1.0);
    let _ = ctx.stroke();
    let bh = 32.0;
    let by = footer_y + (FOOTER_H - bh) / 2.0;
    let done_x = w - PAD - 104.0;
    let def_x = done_x - 10.0 - 112.0;
    let path = format!("自动保存至 {}", config::config_path().display());
    draw_clipped_text(
        ctx,
        &path,
        PAD,
        footer_y + 22.0,
        (def_x - PAD - 16.0).max(60.0),
        12.5,
        t.dim,
        false,
    );
    ui::draw_button(
        ctx,
        (def_x, by, 112.0, bh),
        "恢复默认",
        false,
        ui.hover == Some(SetHit::Defaults),
        true,
        t.dark,
    );
    ui::draw_button(
        ctx,
        (done_x, by, 104.0, bh),
        "完成",
        true,
        ui.hover == Some(SetHit::Done),
        true,
        t.dark,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_cover_all_settings_once() {
        let mut seen: Vec<SettingId> = Vec::new();
        for tab in TABS {
            for id in rows_for(tab) {
                assert!(!seen.contains(id), "duplicate setting row {id:?}");
                seen.push(*id);
            }
        }
        for id in ALL_SETTINGS {
            assert!(
                seen.contains(&id),
                "setting {id:?} is not exposed in the UI"
            );
        }
        assert_eq!(seen.len(), ALL_SETTINGS.len());
    }

    #[test]
    fn steppers_clamp_and_persist_values() {
        let mut c = Config::default();
        for _ in 0..100 {
            step_value(&mut c, SettingId::Quality, 1);
            step_value(&mut c, SettingId::PinOpacity, 1);
            step_value(&mut c, SettingId::DefaultWidth, 1);
            step_value(&mut c, SettingId::MosaicBlock, 1);
            step_value(&mut c, SettingId::HistoryLimit, 1);
        }
        assert_eq!(c.quality, 100);
        assert_eq!(c.pin_opacity, 1.0);
        assert_eq!(c.default_width, 40.0);
        assert_eq!(c.mosaic_block, 64);
        assert_eq!(c.history_limit, 500);
        for _ in 0..100 {
            step_value(&mut c, SettingId::Quality, -1);
            step_value(&mut c, SettingId::PinOpacity, -1);
            step_value(&mut c, SettingId::DefaultWidth, -1);
            step_value(&mut c, SettingId::MosaicBlock, -1);
            step_value(&mut c, SettingId::HistoryLimit, -1);
        }
        assert_eq!(c.quality, 1);
        assert_eq!(c.pin_opacity, 0.1);
        assert_eq!(c.default_width, 1.0);
        assert_eq!(c.mosaic_block, 4);
        assert_eq!(c.history_limit, 0);
    }

    #[test]
    fn text_edit_helpers_handle_unicode() {
        let mut s = String::from("截图/中文");
        let mut cursor = s.chars().count();
        edit_backspace(&mut s, &mut cursor);
        assert_eq!(s, "截图/中");
        assert_eq!(cursor, 4);
        edit_insert(&mut s, &mut cursor, "目录");
        assert_eq!(s, "截图/中目录");
        cursor = 0;
        edit_delete(&mut s, &mut cursor);
        assert_eq!(s, "图/中目录");
        cursor = 1;
        edit_backspace(&mut s, &mut cursor);
        assert_eq!(s, "/中目录");
        assert_eq!(cursor, 0);
    }

    #[test]
    fn color_cycle_uses_palette() {
        let mut c = Config::default();
        let start = c.default_color.clone();
        let hexes = palette_hexes();
        assert!(hexes.contains(&start));
        cycle_color(&mut c);
        let next = hexes.iter().position(|h| *h == c.default_color).unwrap();
        let prev = hexes.iter().position(|h| *h == start).unwrap();
        assert_eq!(next, (prev + 1) % hexes.len());
        for _ in 0..hexes.len() - 1 {
            cycle_color(&mut c);
        }
        assert_eq!(c.default_color, start);
    }

    #[test]
    fn format_and_theme_cycle() {
        let mut c = Config::default();
        cycle_format(&mut c);
        assert_eq!(c.format, "jpeg");
        cycle_format(&mut c);
        assert_eq!(c.format, "webp");
        cycle_format(&mut c);
        assert_eq!(c.format, "bmp");
        cycle_format(&mut c);
        assert_eq!(c.format, "png");
        assert_eq!(theme_label(&c), "深色");
        cycle_theme(&mut c);
        assert_eq!(c.theme, "light");
        assert_eq!(theme_label(&c), "浅色");
        cycle_theme(&mut c);
        assert_eq!(c.theme, "dark");
    }
}
