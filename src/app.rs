//! Wayland application core: global state, protocol handlers, event loop and
//! command dispatch.

use crate::clipboard;
use crate::config::Config;
use crate::history_ui::HistoryUi;
use crate::notify;
use crate::overlay::Overlay;
use crate::pin::{Pin, PinMenu, PinToolbar};
use crate::settings_ui::SettingsUi;
use anyhow::{Context, Result};
use cairo::{Context as CairoContext, Format, ImageSurface};
use calloop::EventLoop;
use calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::data_device_manager::DataDeviceManagerState;
use smithay_client_toolkit::globals::GlobalData;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::globals::{GlobalList, registry_queue_init};
use smithay_client_toolkit::reexports::client::protocol::wl_shm;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_callback, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, Proxy, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3, zwp_text_input_v3::ZwpTextInputV3,
};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::registry_handlers;
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{
    CursorIcon, PointerData, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec,
    ThemedPointer,
};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::xdg::{
    window::{Window, WindowConfigure, WindowHandler, WindowDecorations},
    XdgShell,
};
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use std::os::fd::AsFd;
use std::time::Duration;

/// Message from an OCR worker thread: `(source label, recognition result)`.
pub type OcrJob = (String, std::result::Result<String, String>);

/// Payload sent back from the redaction worker through the command channel:
/// selection origin (image pixels) plus the found rectangles.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct RedactApply {
    pub ox: f64,
    pub oy: f64,
    /// Number of hits, or `-1` when the scan itself failed.
    pub count: i64,
    pub hits: Vec<crate::redact::RedactHit>,
    pub error: Option<String>,
}

/// Message from a PicGo upload worker thread: `(source label, upload result)`.
pub type UploadJob = (
    String,
    std::result::Result<crate::picgo::UploadResult, String>,
);

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    None,
    Overlay,
    Pin(usize),
    PinMenu,
    History,
    Settings,
}

pub struct App {
    pub conn: Connection,
    pub qh: QueueHandle<App>,
    pub registry_state: RegistryState,
    pub seat_state: SeatState,
    pub output_state: OutputState,
    pub compositor: CompositorState,
    pub layer_shell: LayerShell,
    pub shm: Shm,
    pub pool: SlotPool,
    #[allow(dead_code)]
    pub data_device_manager: Option<DataDeviceManagerState>,

    pub seat: Option<wl_seat::WlSeat>,
    pub themed_pointer: Option<ThemedPointer>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub modifiers: Modifiers,
    pub focus: Focus,
    pub focused_surface: Option<wl_surface::WlSurface>,
    pub cursor_pos: Option<(f64, f64)>,
    /// Graphics tablet protocol state (`zwp_tablet_v2`).
    pub tablet: crate::tablet::TabletState,
    /// Pen pressure (0..1) for the current synthetic pointer event; 1.0 for
    /// mouse input. Annotation code scales strokes/eraser by this value.
    pub input_pressure: f64,
    /// True while a tablet eraser tool is in contact (forces eraser action).
    pub input_eraser: bool,

    pub config: Config,
    /// Last color sampled on screen, kept in memory for the palette's
    /// temporary slot (not persisted across restarts).
    pub temp_color: Option<crate::annotate::Color>,
    pub cmd_tx: calloop::channel::Sender<String>,
    /// OCR worker results are delivered on their own channel so recognized
    /// text is never logged or interpreted as a command.
    pub ocr_tx: calloop::channel::Sender<OcrJob>,
    pub ocr_busy: bool,
    /// A privacy redaction scan is running (uses the OCR binary too).
    pub redact_busy: bool,
    /// PicGo upload worker results are delivered on their own channel so an
    /// uploaded URL is never interpreted as an IPC command.
    pub upload_tx: calloop::channel::Sender<UploadJob>,
    pub upload_busy: bool,
    pub signal: calloop::LoopSignal,

    pub overlays: Option<Overlay>,
    pub pins: Vec<Pin>,
    pub pin_menu: Option<PinMenu>,
    pub pin_toolbar: Option<PinToolbar>,
    pub history_ui: Option<HistoryUi>,
    pub settings_ui: Option<SettingsUi>,
    /// xdg-shell for the settings window (compositor-managed move/resize).
    pub xdg_shell: Option<XdgShell>,

    pub text_input_mgr: Option<ZwpTextInputManagerV3>,
    pub text_input: Option<ZwpTextInputV3>,
    pub text_input_available: bool,
    pub exit: bool,
    pub pin_cascade: i32,
    /// Monotonic id generator for pin groups (`Ctrl+G`).
    pub pin_group_seq: u32,
    /// Monotonic id generator for pin resize sync fences.
    pub pin_sync_seq: u64,
    /// Last animation timer tick (GIF playback + history replay).
    pub anim_last_tick: std::time::Instant,
    /// True while own windows (pins, toolbars, menus, popups) are temporarily
    /// unmapped so a workspace screenshot cannot capture our own UI.
    pub own_hidden: bool,
}

impl App {
    pub fn new(
        conn: Connection,
        qh: QueueHandle<App>,
        globals: &GlobalList,
        config: Config,
        cmd_tx: calloop::channel::Sender<String>,
        ocr_tx: calloop::channel::Sender<OcrJob>,
        upload_tx: calloop::channel::Sender<UploadJob>,
        signal: calloop::LoopSignal,
    ) -> Result<Self> {
        let compositor = CompositorState::bind(globals, &qh)
            .map_err(|e| anyhow::anyhow!("wl_compositor unavailable: {e}"))?;
        let layer_shell = LayerShell::bind(globals, &qh).map_err(|e| {
            anyhow::anyhow!("wlr_layer_shell_v1 unavailable (not KDE/Wayland?): {e}")
        })?;
        let shm =
            Shm::bind(globals, &qh).map_err(|e| anyhow::anyhow!("wl_shm unavailable: {e}"))?;
        let pool = SlotPool::new(1024 * 1024, &shm).context("creating SHM pool")?;
        let registry_state = RegistryState::new(globals);
        let seat_state = SeatState::new(globals, &qh);
        let initial_seat = seat_state.seats().next();
        let output_state = OutputState::new(globals, &qh);
        let data_device_manager = DataDeviceManagerState::bind(globals, &qh).ok();
        let xdg_shell = XdgShell::bind(globals, &qh).ok();
        let text_input_mgr: Option<ZwpTextInputManagerV3> =
            globals.bind(&qh, 1..=1, GlobalData).ok();
        let text_input_available = text_input_mgr.is_some();
        let tablet = crate::tablet::bind(globals, &qh, initial_seat.as_ref());

        Ok(App {
            conn,
            qh,
            registry_state,
            seat_state,
            output_state,
            compositor,
            layer_shell,
            shm,
            pool,
            data_device_manager,
            seat: initial_seat,
            themed_pointer: None,
            keyboard: None,
            modifiers: Modifiers::default(),
            focus: Focus::None,
            focused_surface: None,
            cursor_pos: None,
            tablet,
            input_pressure: 1.0,
            input_eraser: false,
            config,
            temp_color: None,
            cmd_tx,
            ocr_tx,
            ocr_busy: false,
            redact_busy: false,
            upload_tx,
            upload_busy: false,
            signal,
            overlays: None,
            pins: Vec::new(),
            pin_menu: None,
            pin_toolbar: None,
            history_ui: None,
            settings_ui: None,
            xdg_shell,
            text_input_mgr,
            text_input: None,
            text_input_available,
            exit: false,
            pin_cascade: 0,
            pin_group_seq: 0,
            pin_sync_seq: 0,
            anim_last_tick: std::time::Instant::now(),
            own_hidden: false,
        })
    }

    /// Draw into a fresh SHM buffer using Cairo and attach it to `wl_surface`.
    /// The caller is responsible for committing the surface.
    #[allow(dead_code)]
    pub fn paint(
        &mut self,
        wl_surface: &wl_surface::WlSurface,
        width: u32,
        height: u32,
        f: impl FnOnce(&CairoContext),
    ) {
        paint_buffer(&mut self.pool, wl_surface, width, height, f);
    }

    /// Drive timed animations (animated GIF pins and history replay). Wired
    /// to a repeating calloop timer in [`run_daemon`]; cheap when idle.
    pub fn tick_animations(&mut self) {
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(self.anim_last_tick).as_millis().min(500) as u32;
        self.anim_last_tick = now;
        if elapsed == 0 {
            return;
        }
        let gif = self.gif_tick(elapsed);
        let hist = self.history_tick(elapsed);
        // Retry wakeup for pins whose redraw was skipped while both SHM
        // buffers were still held by the compositor.
        let pins_pending = self.pins.iter().any(|p| p.dirty && p.frame_token.is_none());
        if gif || hist || pins_pending {
            self.flush_dirty();
        }
    }

    /// Flush all dirty surfaces to the compositor.
    pub fn flush_dirty(&mut self) {
        if self.exit {
            return;
        }
        if self
            .overlays
            .as_ref()
            .map(|o| o.any_dirty())
            .unwrap_or(false)
        {
            self.overlay_redraw_dirty();
        }
        if !self.own_hidden {
            let pin_count = self.pins.len();
            for i in 0..pin_count {
                if self.pins[i].dirty {
                    self.pin_redraw(i);
                }
            }
            if self.pin_menu.as_ref().map(|m| m.dirty).unwrap_or(false) {
                self.pin_menu_redraw();
            }
            if self.pin_toolbar.as_ref().map(|t| t.dirty).unwrap_or(false) {
                self.pin_toolbar_redraw();
            }
            if self.history_ui.as_ref().map(|h| h.dirty).unwrap_or(false) {
                self.history_redraw();
            }
            if self.settings_ui.as_ref().map(|s| s.dirty).unwrap_or(false) {
                self.settings_redraw();
            }
        }
        let _ = self.conn.flush();
    }

    /// Unmap every persistent WayPin surface before a workspace capture and
    /// wait until the compositor has processed the detach commits. Without
    /// this, a screenshot (especially through the portal fallback or when the
    /// compositor does not filter the caller's windows) can include pins and
    /// previous capture overlays, baking slices of our own UI into the frozen
    /// background frame. The surfaces stay alive and are redrawn by
    /// [`restore_own_windows`] once the overlay closes.
    pub fn hide_own_windows(&mut self) {
        if self.own_hidden {
            return;
        }
        self.own_hidden = true;
        // Attaching a null buffer unmaps a layer surface; per wlr-layer-shell
        // it then returns to its post-creation state and needs a fresh
        // configure before another buffer may be attached (KWin enforces
        // this with a protocol error).
        for pin in self.pins.iter_mut() {
            pin.wl.attach(None, 0, 0);
            pin.wl.commit();
            pin.configured = false;
            for c in pin.extra.iter_mut() {
                c.wl.attach(None, 0, 0);
                c.wl.commit();
                c.configured = false;
            }
            pin.dirty = false;
            pin.frame_token = None;
        }
        if let Some(tb) = self.pin_toolbar.as_mut() {
            tb.wl.attach(None, 0, 0);
            tb.wl.commit();
            tb.configured = false;
            tb.dirty = false;
        }
        if let Some(menu) = self.pin_menu.as_mut() {
            menu.wl.attach(None, 0, 0);
            menu.wl.commit();
            menu.configured = false;
            menu.dirty = false;
        }
        if let Some(ui) = self.history_ui.as_mut() {
            ui.wl.attach(None, 0, 0);
            ui.wl.commit();
            ui.configured = false;
            ui.dirty = false;
        }
        if let Some(ui) = self.settings_ui.as_mut() {
            ui.wl.attach(None, 0, 0);
            ui.wl.commit();
            ui.configured = false;
            ui.dirty = false;
        }
        // Flush the detach requests and roundtrip so the compositor has
        // actually removed the surfaces from its scene before we ask for the
        // screenshot. A short settle keeps KWin from grabbing a stale scene.
        let _ = self.conn.flush();
        let _ = self.conn.roundtrip();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    /// Remap own windows after a capture (marks them dirty; the normal
    /// `flush_dirty` pass repaints and commits them).
    pub fn restore_own_windows(&mut self) {
        if !self.own_hidden {
            return;
        }
        self.own_hidden = false;
        // Re-map every surface that was unmapped during the capture. Layer
        // surfaces reset to their post-creation state on unmap, so re-apply
        // geometry and issue a commit without a buffer; the compositor
        // answers with a configure event, after which the regular redraw
        // pass attaches the first buffer again.
        let mut wl_to_remap: Vec<wl_surface::WlSurface> = Vec::new();
        for pin in self.pins.iter_mut() {
            pin.configured = false;
            pin.layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            pin.layer
                .set_size(pin.out_w.max(1) as u32, pin.out_h.max(1) as u32);
            pin.layer.set_margin(0, 0, 0, 0);
            pin.layer.set_exclusive_zone(-1);
            pin.layer
                .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
            pin.wl.commit();
            for c in pin.extra.iter_mut() {
                c.configured = false;
                c.layer.set_anchor(Anchor::TOP | Anchor::LEFT);
                c.layer
                    .set_size(c.out_w.max(1) as u32, c.out_h.max(1) as u32);
                c.layer.set_margin(0, 0, 0, 0);
                c.layer.set_exclusive_zone(-1);
                c.layer
                    .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
                c.wl.commit();
            }
            pin.mark_buffers_stale();
            pin.dirty = true;
            pin.frame_token = None;
        }
        if let Some(tb) = self.pin_toolbar.as_mut() {
            tb.configured = false;
            tb.layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            tb.layer.set_size(tb.w.max(1), tb.h.max(1));
            tb.layer.set_margin(tb.y - tb.oy, 0, 0, tb.x - tb.ox);
            tb.layer.set_exclusive_zone(-1);
            tb.layer
                .set_keyboard_interactivity(KeyboardInteractivity::None);
            wl_to_remap.push(tb.wl.clone());
            tb.dirty = true;
        }
        if let Some(menu) = self.pin_menu.as_mut() {
            menu.configured = false;
            menu.layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            menu.layer.set_size(menu.w.max(1), menu.h.max(1));
            menu.layer
                .set_margin(menu.y - menu.oy, 0, 0, menu.x - menu.ox);
            menu.layer.set_exclusive_zone(-1);
            menu.layer
                .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
            wl_to_remap.push(menu.wl.clone());
            menu.dirty = true;
        }
        if let Some(ui) = self.history_ui.as_mut() {
            ui.configured = false;
            ui.layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            ui.layer.set_size(ui.w.max(1), ui.h.max(1));
            ui.layer
                .set_margin(ui.y - ui.oy, 0, 0, ui.x - ui.ox);
            ui.layer.set_exclusive_zone(-1);
            ui.layer
                .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            wl_to_remap.push(ui.wl.clone());
            ui.dirty = true;
        }
        if let Some(ui) = self.settings_ui.as_mut() {
            ui.configured = false;
            if let Some(layer) = ui.layer.as_ref() {
                layer.set_anchor(Anchor::TOP | Anchor::LEFT);
                layer.set_size(ui.w.max(1), ui.h.max(1));
                layer.set_margin(ui.y - ui.oy, 0, 0, ui.x - ui.ox);
                layer.set_exclusive_zone(-1);
                layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            }
            // Layer surfaces and xdg toplevels both need an empty commit to
            // request a new configure after unmapping.
            wl_to_remap.push(ui.wl.clone());
            ui.dirty = true;
        }
        for wl in wl_to_remap {
            wl.commit();
        }
    }

    /// Handle one command (from CLI via IPC, tray or global shortcuts).
    pub fn handle_command(&mut self, cmd: &str) {
        log::info!("command: {cmd}");
        let cmd = cmd.trim();
        if let Some(inner) = cmd.strip_prefix("hotkey:") {
            if self.settings_ui.is_some() {
                log::info!("ignoring global shortcut {inner} while WaySetting is open");
                return;
            }
            self.handle_command(inner);
            return;
        }
        match cmd {
            "capture" | "snip" => self.start_capture(),
            "pick-color" | "pick" => self.start_pick_color(),
            "pin-clipboard" => self.pin_from_clipboard(),
            "ocr-clipboard" => self.ocr_clipboard(),
            "qr-clipboard" => self.qr_clipboard(),
            "upload-clipboard" => self.upload_clipboard(),
            cmd if cmd.starts_with("redact-apply ") => {
                match serde_json::from_str::<RedactApply>(&cmd["redact-apply ".len()..]) {
                    Ok(apply) => self.apply_redact(apply),
                    Err(e) => log::warn!("redact-apply parse failed: {e}"),
                }
            }
            "pins-unpass" => self.pins_unpass(),
            "pins-close-all" => self.pins_close_all(),
            "history" => self.open_history(),
            "settings" => self.open_settings(),
            "record" => self.toggle_recording(),
            "record-stop" => {
                if crate::record::is_recording() {
                    log::info!("stopping GIF recording");
                    crate::record::request_stop();
                } else {
                    log::info!("record-stop: no active GIF recording");
                }
            }
            "reload-config" => {
                self.config = Config::load();
                if let Some(ui) = self.settings_ui.as_mut() {
                    ui.config = self.config.clone();
                }
                self.mark_all_dirty();
            }
            "close-popups" => {
                self.close_overlay();
                self.pin_menu = None;
                self.pin_toolbar = None;
                self.history_ui = None;
                self.settings_ui = None;
                self.pins.clear();
            }
            "quit" => {
                if crate::record::is_recording() {
                    crate::record::request_stop();
                }
                self.exit = true;
                self.close_overlay();
                self.pin_menu = None;
                self.pin_toolbar = None;
                self.history_ui = None;
                self.settings_ui = None;
                self.pins.clear();
                self.signal.stop();
            }
            other => {
                if let Some(rest) = other.strip_prefix("pin-file-at ") {
                    let mut it = rest.splitn(3, ' ');
                    match (it.next(), it.next(), it.next()) {
                        (Some(xs), Some(ys), Some(path)) => {
                            match (xs.parse::<f64>(), ys.parse::<f64>()) {
                                (Ok(x), Ok(y)) => self.pin_from_file(
                                    std::path::Path::new(path.trim()),
                                    Some((x, y)),
                                ),
                                _ => log::warn!("pin-file-at bad coordinates: {xs} {ys}"),
                            }
                        }
                        _ => log::warn!("pin-file-at expects: x y path"),
                    }
                } else if let Some(rest) = other.strip_prefix("pin-file ") {
                    let path = rest.trim();
                    self.pin_from_file(std::path::Path::new(path), None);
                } else if let Some(rest) = other.strip_prefix("debug ") {
                    let parts: Vec<&str> = rest.split_whitespace().collect();
                    if parts.first().map(|p| p.starts_with("ov-")).unwrap_or(false) {
                        self.debug_overlay(&parts);
                    } else if parts.first().map(|p| p.starts_with("history-")).unwrap_or(false) {
                        self.debug_history(&parts);
                    } else {
                        self.debug_pin(&parts);
                    }
                } else {
                    log::warn!("unknown command: {other}");
                }
            }
        }
    }

    /// Start GIF recording (full workspace/monitor, or a selection from the
    /// overlay), or stop it when one is already running (global shortcut /
    /// tray toggle).
    fn toggle_recording(&mut self) {
        if crate::record::is_recording() {
            log::info!("stopping GIF recording");
            crate::record::request_stop();
            return;
        }
        self.start_gif_recording(None);
    }

    /// Start a GIF recording of the whole captured screen/workspace or of a
    /// logical workspace region. Never touches screenshot state other than
    /// the caller closing the overlay first.
    pub fn start_gif_recording(&mut self, region: Option<(i32, i32, i32, i32)>) {
        let cfg = self.config.clone();
        let output = cfg.next_record_path();
        let mut opts = crate::record::RecordOptions::new(output, crate::record::RecordFormat::Gif);
        opts.fps = cfg.record_fps.clamp(1, crate::record::MAX_FPS);
        opts.region = region;
        if let Err(e) = crate::record::spawn_daemon_recording(&cfg, opts) {
            log::warn!("record: {e:#}");
            if cfg.notifications {
                crate::notify::notify("GIF 录制失败", &format!("{e:#}"));
            }
        }
    }

    /// Debug helper: feed a named keysym into the history browser
    /// (`debug history-key comma` etc.) for keyboard-less e2e tests.
    fn debug_history(&mut self, parts: &[&str]) {
        if let ["history-key", name] = parts {
            let sym = match *name {
                "comma" => Some(smithay_client_toolkit::seat::keyboard::Keysym::comma),
                "period" => Some(smithay_client_toolkit::seat::keyboard::Keysym::period),
                "left" => Some(smithay_client_toolkit::seat::keyboard::Keysym::Left),
                "right" => Some(smithay_client_toolkit::seat::keyboard::Keysym::Right),
                "escape" => Some(smithay_client_toolkit::seat::keyboard::Keysym::Escape),
                _ => None,
            };
            let Some(sym) = sym else {
                log::warn!("unknown history debug keysym: {name}");
                return;
            };
            if self.history_ui.is_none() {
                log::warn!("history not open");
                return;
            }
            let mods = crate::app::Modifiers::default();
            self.history_key(
                smithay_client_toolkit::seat::keyboard::KeyEvent {
                    time: 0,
                    raw_code: 0,
                    keysym: sym,
                    utf8: None,
                },
                mods,
            );
            if let Some(ui) = self.history_ui.as_ref() {
                log::info!("history selected: {} / {}", ui.selected + 1, ui.entries.len());
            }
        } else {
            log::warn!("unknown history debug command: {parts:?}");
        }
    }

    // -- OCR (text recognition) --------------------------------------------

    /// Recognize text in the clipboard image (tray / IPC `ocr-clipboard`).
    pub fn ocr_clipboard(&mut self) {
        match clipboard::paste_image_frame() {
            Ok(frame) => self.start_ocr_frame(frame, "剪贴板图片"),
            Err(e) => {
                log::warn!("ocr clipboard: {e:#}");
                notify::notify("WayPin 文字识别", "剪贴板里没有可识别的图片");
            }
        }
    }

    /// Recognize QR codes in the clipboard image and copy payloads (IPC `qr-clipboard`).
    pub fn qr_clipboard(&mut self) {
        match clipboard::paste_image_frame() {
            Ok(frame) => self.qr_frame(frame, "剪贴板图片"),
            Err(e) => {
                log::warn!("qr clipboard: {e:#}");
                notify::notify("WayPin 二维码识别", "剪贴板里没有可识别的图片");
            }
        }
    }

    /// Decode QR codes in `frame` synchronously, copy the payload(s) and notify.
    pub fn qr_frame(&mut self, frame: crate::frame::Frame, source: &str) {
        let hits = crate::qr::scan_frame(&frame);
        if hits.is_empty() {
            log::info!("qr ({source}): no QR code found");
            notify::notify("WayPin 二维码识别", &format!("{source}中未识别到二维码"));
            return;
        }
        let text = hits
            .iter()
            .map(|h| h.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        match clipboard::copy_text(&text) {
            Ok(()) => {
                log::info!("qr ({source}): {} code(s), {} chars copied", hits.len(), text.chars().count());
                let prev = crate::ocr::preview(&text, 72);
                let mut body = if hits.len() > 1 {
                    format!("{} 个二维码 · {prev}", hits.len())
                } else {
                    prev
                };
                if self.config.qr_open_url {
                    let (opened, errors) = crate::qr::open_hits(&hits, &self.config.qr_open_cmd);
                    if !opened.is_empty() {
                        log::info!("qr open ({}): {}", self.config.qr_open_cmd, opened.join(" "));
                        body.push_str(&format!(" · 已用浏览器打开 {}", opened.len()));
                    }
                    for e in errors {
                        log::warn!("qr open failed: {e}");
                    }
                }
                notify::notify("已识别二维码并复制", &body);
            }
            Err(e) => {
                log::warn!("qr copy failed: {e:#}");
                notify::notify(
                    "WayPin 二维码识别",
                    &format!("已识别二维码，但复制到剪贴板失败：{e:#}"),
                );
            }
        }
    }

    /// Spawn a background Tesseract run for `frame`. The result comes back on
    /// the OCR channel and is copied to the clipboard with a notification.
    pub fn start_ocr_frame(&mut self, frame: crate::frame::Frame, source: &str) {
        if self.ocr_busy {
            notify::notify("WayPin OCR", "正在识别文字，请稍候…");
            return;
        }
        self.ocr_busy = true;
        let tx = self.ocr_tx.clone();
        let src = source.to_string();
        // Encode on the worker too: a full-workspace crop can take hundreds
        // of milliseconds to PNG-encode and must not stall the Wayland loop.
        let spawned = std::thread::Builder::new()
            .name("waypin-ocr".into())
            .spawn(move || {
                let res = frame
                    .to_png()
                    .map_err(|e| format!("编码图片失败：{e:#}"))
                    .and_then(|png| crate::ocr::recognize_png(&png).map_err(|e| format!("{e:#}")));
                if tx.send((src, res)).is_err() {
                    log::debug!("ocr result dropped: event loop closed");
                }
            });
        if let Err(e) = spawned {
            self.ocr_busy = false;
            log::warn!("ocr thread spawn failed: {e}");
            notify::notify("WayPin 文字识别失败", &format!("无法启动识别线程：{e}"));
        }
    }

    pub fn finish_ocr(&mut self, source: &str, result: std::result::Result<String, String>) {
        self.ocr_busy = false;
        match result {
            Ok(text) => {
                let chars = text.chars().filter(|c| !c.is_whitespace()).count();
                match clipboard::copy_text(&text) {
                    Ok(()) => {
                        log::info!("ocr ({source}): {chars} chars copied to clipboard");
                        let prev = crate::ocr::preview(&text, 72);
                        let body = if prev.is_empty() {
                            format!("{chars} 字")
                        } else {
                            format!("{chars} 字 · {prev}")
                        };
                        notify::notify(&format!("已识别{source}文字并复制"), &body);
                    }
                    Err(e) => {
                        log::warn!("ocr copy failed: {e:#}");
                        notify::notify(
                            "WayPin 文字识别",
                            &format!("已识别 {chars} 字，但复制到剪贴板失败：{e:#}"),
                        );
                    }
                }
            }
            Err(e) => {
                log::warn!("ocr ({source}) failed: {e}");
                notify::notify("WayPin 文字识别失败", &e);
            }
        }
    }

    // -- Privacy redaction ---------------------------------------------------

    /// Spawn a background redaction scan for `frame` (selection crop). The
    /// result is applied back through the command channel as
    /// `redact-apply {json}` so overlay shapes stay on the UI thread.
    pub fn start_redact_frame(&mut self, frame: crate::frame::Frame, ox: f64, oy: f64) {
        if self.redact_busy {
            notify::notify("WayPin 自动打码", "正在扫描，请稍候…");
            return;
        }
        self.redact_busy = true;
        let tx = self.cmd_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("waypin-redact".into())
            .spawn(move || {
                let result = frame
                    .to_png()
                    .map_err(|e| format!("编码图片失败：{e:#}"))
                    .and_then(|png| crate::redact::scan_png(&png).map_err(|e| format!("{e:#}")));
                let payload = match result {
                    Ok(hits) => RedactApply {
                        ox,
                        oy,
                        count: hits.len() as i64,
                        hits,
                        error: None,
                    },
                    Err(e) => RedactApply {
                        ox,
                        oy,
                        count: -1,
                        hits: Vec::new(),
                        error: Some(e),
                    },
                };
                if tx.send(format!("redact-apply {}", serde_json::to_string(&payload).unwrap_or_default())).is_err() {
                    log::debug!("redact result dropped: event loop closed");
                }
            });
        if let Err(e) = spawned {
            self.redact_busy = false;
            log::warn!("redact thread spawn failed: {e}");
            notify::notify("WayPin 自动打码失败", &format!("无法启动扫描线程：{e}"));
        }
    }

    /// Apply redaction rectangles to the open overlay as opaque filled
    /// rectangles; notify if the overlay is already gone.
    pub fn apply_redact(&mut self, apply: RedactApply) {
        self.redact_busy = false;
        if apply.count < 0 {
            notify::notify("WayPin 自动打码失败", &apply.error.unwrap_or_default());
            return;
        }
        log::info!("redact scan: {} hit(s) at ({}, {})", apply.count, apply.ox, apply.oy);
        let Some(o) = self.overlays.as_mut() else {
            notify::notify(
                "WayPin 自动打码",
                &format!("扫描到 {} 处敏感信息，但截图已关闭", apply.count),
            );
            return;
        };
        let color: crate::annotate::Color = [0.07, 0.07, 0.08, 1.0];
        let mut added = 0;
        for hit in &apply.hits {
            let id = o.doc.new_id();
            let mut shape = crate::annotate::Shape::new(
                id,
                crate::annotate::Tool::Rect,
                color,
                1.0,
                true,
                apply.ox + hit.x,
                apply.oy + hit.y,
            );
            shape.x1 = apply.ox + hit.x + hit.w;
            shape.y1 = apply.oy + hit.y + hit.h;
            o.doc.push(shape);
            added += 1;
        }
        self.mark_all_dirty();
        let body: &str = if added > 0 {
            "已遮挡敏感信息，可继续调整或复制"
        } else {
            "未发现敏感信息"
        };
        notify::notify("WayPin 自动打码", body);
    }

    // -- PicGo upload -------------------------------------------------------

    /// Upload the clipboard image to the configured PicGo backend (tray / IPC
    /// `upload-clipboard`). Raw bytes are uploaded verbatim so animated GIFs
    /// (and original PNG/JPEG/WebP encodings) keep their format and animation.
    pub fn upload_clipboard(&mut self) {
        match clipboard::paste_image_raw() {
            Ok((bytes, mime)) => {
                let ext = clipboard::ext_for_mime(&mime);
                self.start_upload_bytes(bytes, ext, "剪贴板图片");
            }
            Err(e) => {
                log::warn!("upload clipboard: {e:#}");
                notify::notify("WayPin 上传", "剪贴板里没有可上传的图片");
            }
        }
    }

    /// Upload raw encoded image bytes on the upload worker (preserves GIF
    /// animation and original encoding instead of re-encoding to PNG).
    pub fn start_upload_bytes(&mut self, bytes: Vec<u8>, ext: &'static str, source: &str) {
        if self.upload_busy {
            notify::notify("WayPin 上传", "正在上传图片，请稍候…");
            return;
        }
        self.upload_busy = true;
        let tx = self.upload_tx.clone();
        let src = source.to_string();
        let cfg = self.config.clone();
        let spawned = std::thread::Builder::new()
            .name("waypin-picgo".into())
            .spawn(move || {
                let res = crate::picgo::upload_bytes(&cfg, &bytes, ext)
                    .map_err(|e| format!("{e:#}"));
                if tx.send((src, res)).is_err() {
                    log::debug!("upload result dropped: event loop closed");
                }
            });
        if let Err(e) = spawned {
            self.upload_busy = false;
            log::warn!("upload thread spawn failed: {e}");
            notify::notify("WayPin 上传失败", &format!("无法启动上传线程：{e}"));
        }
    }

    /// Spawn a background PicGo upload for `frame`. PNG encoding and network
    /// I/O happen on the worker so the Wayland event loop stays responsive.
    pub fn start_upload_frame(&mut self, frame: crate::frame::Frame, source: &str) {
        if self.upload_busy {
            notify::notify("WayPin 上传", "正在上传图片，请稍候…");
            return;
        }
        self.upload_busy = true;
        let tx = self.upload_tx.clone();
        let src = source.to_string();
        let cfg = self.config.clone();
        let spawned = std::thread::Builder::new()
            .name("waypin-picgo".into())
            .spawn(move || {
                let res = crate::picgo::upload_frame(&cfg, &frame).map_err(|e| format!("{e:#}"));
                if tx.send((src, res)).is_err() {
                    log::debug!("upload result dropped: event loop closed");
                }
            });
        if let Err(e) = spawned {
            self.upload_busy = false;
            log::warn!("upload thread spawn failed: {e}");
            notify::notify("WayPin 上传失败", &format!("无法启动上传线程：{e}"));
        }
    }

    pub fn finish_upload(
        &mut self,
        source: &str,
        result: std::result::Result<crate::picgo::UploadResult, String>,
    ) {
        self.upload_busy = false;
        match result {
            Ok(res) => {
                let copy_text = crate::picgo::copy_text_for_config(&self.config, &res);
                let copy_format = crate::picgo::resolve_copy_format(
                    &crate::picgo::PicgoSettings::from_config(&self.config),
                );
                let url = res.primary_url().to_string();
                log::info!(
                    "upload ({source}) ok via {} in {} ms: {}",
                    res.backend,
                    res.elapsed_ms,
                    res.urls.join(" ")
                );
                match clipboard::copy_text(&copy_text) {
                    Ok(()) => {
                        if self.config.notifications {
                            let body = if res.urls.len() > 1 {
                                format!(
                                    "{} 张图片已上传（{}，{} ms）\n{} 已复制：{}",
                                    res.urls.len(),
                                    res.backend,
                                    res.elapsed_ms,
                                    copy_format.label(),
                                    url
                                )
                            } else {
                                format!(
                                    "{} 已复制：{} · {} · {} ms",
                                    copy_format.label(),
                                    copy_text,
                                    res.backend,
                                    res.elapsed_ms
                                )
                            };
                            notify::notify("WayPin 上传成功", &body);
                        }
                    }
                    Err(e) => {
                        log::warn!("uploaded but clipboard copy failed: {e:#}");
                        notify::notify(
                            "WayPin 已上传但复制失败",
                            &format!("{url}\n复制到剪贴板失败：{e:#}"),
                        );
                    }
                }
            }
            Err(e) => {
                log::warn!("upload ({source}) failed: {e}");
                notify::notify("WayPin 上传失败", &e);
            }
        }
    }

    pub fn mark_all_dirty(&mut self) {
        if let Some(o) = self.overlays.as_mut() {
            o.mark_all();
        }
        for p in self.pins.iter_mut() {
            p.dirty = true;
        }
        if let Some(m) = self.pin_menu.as_mut() {
            m.dirty = true;
        }
        if let Some(t) = self.pin_toolbar.as_mut() {
            t.dirty = true;
        }
        if let Some(h) = self.history_ui.as_mut() {
            h.dirty = true;
        }
        if let Some(s) = self.settings_ui.as_mut() {
            s.dirty = true;
        }
    }

    pub fn output_rect(&self, output: &wl_output::WlOutput) -> Option<(i32, i32, i32, i32, i32)> {
        let info = self.output_state.info(output)?;
        let (x, y) = info.logical_position.unwrap_or(info.location);
        let (w, h) = info.logical_size?;
        Some((x, y, w, h, info.scale_factor.max(1)))
    }

    /// Outputs in logical compositor coordinates: (wl_output, x, y, w, h, scale, name).
    pub fn outputs(&self) -> Vec<(wl_output::WlOutput, i32, i32, i32, i32, i32, String)> {
        let mut v = Vec::new();
        for out in self.output_state.outputs() {
            if let Some(info) = self.output_state.info(&out) {
                let Some((w, h)) = info.logical_size else {
                    continue;
                };
                let (x, y) = info.logical_position.unwrap_or(info.location);
                v.push((
                    out.clone(),
                    x,
                    y,
                    w,
                    h,
                    info.scale_factor.max(1),
                    info.name.clone().unwrap_or_default(),
                ));
            }
        }
        v
    }

    /// Bounding box of all outputs: (min_x, min_y, width, height).
    pub fn workspace_bounds(&self) -> (i32, i32, i32, i32) {
        let outs = self.outputs();
        if outs.is_empty() {
            return (0, 0, 1920, 1080);
        }
        let min_x = outs.iter().map(|o| o.1).min().unwrap_or(0);
        let min_y = outs.iter().map(|o| o.2).min().unwrap_or(0);
        let max_x = outs.iter().map(|o| o.1 + o.3).max().unwrap_or(1920);
        let max_y = outs.iter().map(|o| o.2 + o.4).max().unwrap_or(1080);
        (min_x, min_y, max_x - min_x, max_y - min_y)
    }

    /// Output under a workspace-coordinate point.
    pub fn output_at(&self, x: f64, y: f64) -> Option<wl_output::WlOutput> {
        let outs = self.outputs();
        outs.iter()
            .find(|o| {
                x >= o.1 as f64
                    && x < (o.1 + o.3) as f64
                    && y >= o.2 as f64
                    && y < (o.2 + o.4) as f64
            })
            .map(|o| o.0.clone())
            .or_else(|| outs.first().map(|o| o.0.clone()))
    }

    /// Ensure the text input object exists.
    pub fn ensure_text_input(&mut self) {
        if self.text_input.is_some() {
            return;
        }
        let (Some(mgr), Some(seat)) = (self.text_input_mgr.as_ref(), self.seat.as_ref()) else {
            return;
        };
        let ti = mgr.get_text_input(seat, &self.qh, ());
        self.text_input = Some(ti);
    }

    pub fn text_input_event(&mut self, event: <ZwpTextInputV3 as Proxy>::Event) {
        use smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::zwp_text_input_v3::Event as Ev;
        match event {
            Ev::CommitString { text } => {
                if let Some(t) = text {
                    self.text_commit(&t);
                }
            }
            Ev::PreeditString { text, .. } => {
                self.text_preedit(text.as_deref().unwrap_or(""));
            }
            Ev::DeleteSurroundingText { before_length, .. } => {
                self.text_delete_before(before_length as usize);
            }
            Ev::Done { .. } => {
                if let Some(o) = self.overlays.as_mut() {
                    o.mark_all();
                }
                for p in self.pins.iter_mut() {
                    if p.text.is_some() {
                        p.dirty = true;
                    }
                }
            }
            Ev::Enter { .. } | Ev::Leave { .. } => {}
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Shared painting helper
// ---------------------------------------------------------------------------

/// Render with Cairo into an ARGB8888 SHM buffer of `width` x `height` pixels
/// and attach it to `wl_surface`. The caller commits the surface.
/// Convert a Wayland axis event into scroll steps (handles high-resolution
/// `value120`, legacy `discrete`, and continuous `absolute` scrolling).
pub fn axis_steps(a: &smithay_client_toolkit::seat::pointer::AxisScroll) -> f64 {
    if a.value120 != 0 {
        a.value120 as f64 / 120.0
    } else if a.discrete != 0 {
        a.discrete as f64
    } else {
        a.absolute / 15.0
    }
}

pub fn paint_buffer(
    pool: &mut SlotPool,
    wl_surface: &wl_surface::WlSurface,
    width: u32,
    height: u32,
    f: impl FnOnce(&CairoContext),
) {
    let w = width.max(1);
    let h = height.max(1);
    let stride = (w * 4) as i32;
    let Ok((buffer, canvas)) =
        pool.create_buffer(w as i32, h as i32, stride, wl_shm::Format::Argb8888)
    else {
        log::warn!("failed to create shm buffer {w}x{h}");
        return;
    };
    let Ok(mut surface) = ImageSurface::create(Format::ARgb32, w as i32, h as i32) else {
        return;
    };
    {
        let ctx = CairoContext::new(&surface).expect("cairo context");
        f(&ctx);
    }
    surface.flush();
    let src_stride = surface.stride() as usize;
    if let Ok(data) = surface.data() {
        let row = w as usize * 4;
        for y in 0..h as usize {
            let s = y * src_stride;
            let d = y * row;
            canvas[d..d + row].copy_from_slice(&data[s..s + row]);
        }
    }
    drop(surface);
    wl_surface.damage_buffer(0, 0, w as i32, h as i32);
    let _ = buffer.attach_to(wl_surface);
}

// ---------------------------------------------------------------------------
// Protocol handlers
// ---------------------------------------------------------------------------

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        self.tablet.bind_seat(&seat, qh);
        self.seat = Some(seat);
    }

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seat_state.get_keyboard(qh, &seat, None) {
                Ok(kb) => self.keyboard = Some(kb),
                Err(e) => log::warn!("keyboard unavailable: {e:?}"),
            }
        }
        if capability == Capability::Pointer && self.themed_pointer.is_none() {
            let cursor_surface = self.compositor.create_surface(qh);
            let shm = self.shm.wl_shm().clone();
            match self.seat_state.get_pointer_with_theme::<App, ()>(
                qh,
                &seat,
                &shm,
                cursor_surface,
                ThemeSpec::System,
            ) {
                Ok(p) => self.themed_pointer = Some(p),
                Err(e) => log::warn!("pointer unavailable: {e:?}"),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            self.themed_pointer.take();
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {
    }
}

impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        self.focused_surface = Some(surface.clone());
        self.focus = self.focus_for_surface(surface);
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        self.focused_surface = None;
        self.focus = Focus::None;
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let mods = self.modifiers;
        match self.focus {
            Focus::Overlay => self.overlay_key(event, mods),
            Focus::Pin(i) => self.pin_key(i, event, mods),
            Focus::PinMenu => {
                if event.keysym == Keysym::Escape {
                    self.pin_menu = None;
                }
            }
            Focus::History => self.history_key(event, mods),
            Focus::Settings => self.settings_key(event, mods),
            Focus::None => {
                // Layer surfaces with Exclusive interactivity might report keys
                // before focus is tracked; fall back to whichever UI is open.
                if self.overlays.is_some() {
                    self.overlay_key(event, mods);
                }
            }
        }
    }

    fn repeat_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if self.focus == Focus::Overlay {
            self.overlay_repeat_key(event, self.modifiers);
        } else if self.focus == Focus::Settings
            && self
                .settings_ui
                .as_ref()
                .map(|ui| ui.edit.is_some())
                .unwrap_or(false)
        {
            self.settings_key(event, self.modifiers);
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw: RawModifiers,
        _layout: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl App {
    /// Route one pointer-like event (mouse or synthetic tablet event) to the
    /// surface handler that owns `surface`.
    pub(crate) fn dispatch_pointer_event(
        &mut self,
        surface: &wl_surface::WlSurface,
        event: &PointerEvent,
    ) {
        if let Some(idx) = self.overlay_surface_index(surface) {
            self.overlay_pointer(idx, event);
            return;
        }
        if let Some(idx) = self.pins.iter().position(|p| {
            p.wl.id() == surface.id() || p.extra.iter().any(|c| c.wl.id() == surface.id())
        }) {
            self.pin_pointer(idx, event);
            return;
        }
        if self
            .pin_menu
            .as_ref()
            .map(|m| m.wl.id() == surface.id())
            .unwrap_or(false)
        {
            self.pin_menu_pointer(event);
            return;
        }
        if self
            .pin_toolbar
            .as_ref()
            .map(|t| t.wl.id() == surface.id())
            .unwrap_or(false)
        {
            self.pin_toolbar_pointer(event);
            return;
        }
        if self
            .history_ui
            .as_ref()
            .map(|h| h.wl.id() == surface.id())
            .unwrap_or(false)
        {
            self.history_pointer(event);
            return;
        }
        if self
            .settings_ui
            .as_ref()
            .map(|s| s.wl.id() == surface.id())
            .unwrap_or(false)
        {
            self.settings_pointer(event);
        }
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        // Mouse input has no pressure and no eraser tip.
        self.input_pressure = 1.0;
        self.input_eraser = false;
        for event in events {
            let surface = event.surface.clone();
            self.dispatch_pointer_event(&surface, event);
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(o) = self.overlays.as_mut() {
            if let Some(pos) = o.surfaces.iter().position(|s| &s.layer == layer) {
                o.surfaces[pos].closed = true;
                o.mark_all();
            }
        }
        if let Some(i) = self.pins.iter().position(|p| &p.layer == layer) {
            // Compositor closed the surface (output unplugged / session lock).
            self.pins.remove(i);
            self.pin_removed(i);
        } else if let Some(pin) = self
            .pins
            .iter_mut()
            .find(|p| p.extra.iter().any(|c| &c.layer == layer))
        {
            pin.extra.retain(|c| &c.layer != layer);
        }
        if self
            .pin_menu
            .as_ref()
            .map(|m| &m.layer == layer)
            .unwrap_or(false)
        {
            self.pin_menu = None;
        }
        if self
            .pin_toolbar
            .as_ref()
            .map(|t| &t.layer == layer)
            .unwrap_or(false)
        {
            if let Some(i) = self.pin_toolbar.as_ref().map(|t| t.pin_index) {
                self.pin_exit_edit(i);
            }
            self.pin_toolbar = None;
        }
        if self
            .history_ui
            .as_ref()
            .map(|h| &h.layer == layer)
            .unwrap_or(false)
        {
            self.history_ui = None;
            if self.focus == Focus::History {
                self.focus = Focus::None;
            }
        }
        if self
            .settings_ui
            .as_ref()
            .map(|s| s.layer.as_ref() == Some(layer))
            .unwrap_or(false)
        {
            // Commit an in-progress text edit before the surface goes away so
            // closing the window never loses a typed path or filename template.
            self.settings_commit_edit();
            self.settings_ui = None;
            if self.focus == Focus::Settings {
                self.focus = Focus::None;
            }
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        let (w, h) = configure.new_size;
        if self
            .overlays
            .as_ref()
            .map(|o| o.surfaces.iter().any(|s| &s.layer == layer))
            .unwrap_or(false)
        {
            self.overlay_configure(layer, w, h);
            return;
        }
        if self.pin_configure_canvas(layer, w, h) {
            return;
        }
        if self
            .pin_menu
            .as_ref()
            .map(|m| &m.layer == layer)
            .unwrap_or(false)
        {
            self.pin_menu_configure(w, h);
            return;
        }
        if self
            .pin_toolbar
            .as_ref()
            .map(|t| &t.layer == layer)
            .unwrap_or(false)
        {
            self.pin_toolbar_configure(w, h);
            return;
        }
        if self
            .history_ui
            .as_ref()
            .map(|h| &h.layer == layer)
            .unwrap_or(false)
        {
            self.history_configure(w, h);
            return;
        }
        if self
            .settings_ui
            .as_ref()
            .map(|s| s.layer.as_ref() == Some(layer))
            .unwrap_or(false)
        {
            self.settings_configure(w, h);
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

impl WindowHandler for App {
    fn request_close(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
    ) {
        self.close_settings();
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        // new_size is None for the first configure: keep our chosen size.
        let w = configure.new_size.0.map(|v| v.get()).unwrap_or(0);
        let h = configure.new_size.1.map(|v| v.get()).unwrap_or(0);
        self.settings_configure(w, h);
        // Applying the new size needs a repaint.
        self.settings_redraw();
    }
}

impl Dispatch<wl_callback::WlCallback, u64> for App {
    fn event(
        state: &mut Self,
        _proxy: &wl_callback::WlCallback,
        event: <wl_callback::WlCallback as Proxy>::Event,
        token: &u64,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.pin_callback_done(*token);
        }
    }
}

impl Dispatch<ZwpTextInputManagerV3, GlobalData> for App {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTextInputManagerV3,
        _event: <ZwpTextInputManagerV3 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, ()> for App {
    fn event(
        state: &mut Self,
        _proxy: &ZwpTextInputV3,
        event: <ZwpTextInputV3 as Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        state.text_input_event(event);
    }
}

smithay_client_toolkit::delegate_dispatch2!(App);
smithay_client_toolkit::delegate_registry!(App);

impl App {
    fn focus_for_surface(&self, surface: &wl_surface::WlSurface) -> Focus {
        if let Some(o) = self.overlays.as_ref() {
            if o.surfaces.iter().any(|s| s.wl.id() == surface.id()) {
                return Focus::Overlay;
            }
        }
        if let Some(i) = self.pins.iter().position(|p| {
            p.wl.id() == surface.id() || p.extra.iter().any(|c| c.wl.id() == surface.id())
        }) {
            return Focus::Pin(i);
        }
        if self
            .pin_menu
            .as_ref()
            .map(|m| m.wl.id() == surface.id())
            .unwrap_or(false)
        {
            return Focus::PinMenu;
        }
        if self
            .history_ui
            .as_ref()
            .map(|h| h.wl.id() == surface.id())
            .unwrap_or(false)
        {
            return Focus::History;
        }
        if self
            .settings_ui
            .as_ref()
            .map(|s| s.wl.id() == surface.id())
            .unwrap_or(false)
        {
            return Focus::Settings;
        }
        Focus::None
    }
}

// ---------------------------------------------------------------------------
// Event loop
// ---------------------------------------------------------------------------

/// Connect to the compositor and run the daemon event loop until quit.
/// `ready` is invoked once the event loop is wired up; the sender it receives
/// pushes command lines (e.g. `capture`) into the app's command channel.
pub fn run_daemon(
    config: Config,
    ready: impl FnOnce(calloop::channel::Sender<String>),
) -> Result<()> {
    let conn = Connection::connect_to_env().context("connecting to Wayland compositor")?;
    let (globals, mut event_queue) =
        registry_queue_init::<App>(&conn).context("initializing Wayland registry")?;
    let qh: QueueHandle<App> = event_queue.handle();

    let mut event_loop: EventLoop<App> = EventLoop::try_new().context("creating event loop")?;
    let signal = event_loop.get_signal();
    let loop_handle = event_loop.handle();

    let (tx, channel) = calloop::channel::channel::<String>();
    let (ocr_tx, ocr_channel) = calloop::channel::channel::<OcrJob>();
    let (upload_tx, upload_channel) = calloop::channel::channel::<UploadJob>();
    let mut app = App::new(
        conn.clone(),
        qh.clone(),
        &globals,
        config,
        tx.clone(),
        ocr_tx,
        upload_tx,
        signal,
    )?;

    // Initial roundtrip so outputs/seats are populated before any command runs.
    event_queue
        .roundtrip(&mut app)
        .context("initial wayland roundtrip")?;
    log::info!(
        "wayland ready: {} output(s), seat={}, pointer={}",
        app.outputs().len(),
        app.seat.is_some(),
        app.themed_pointer.is_some()
    );

    // Channel for commands coming from IPC/tray/hotkeys.
    loop_handle
        .insert_source(channel, |event, _meta, app: &mut App| {
            if let calloop::channel::Event::Msg(cmd) = event {
                app.handle_command(&cmd);
                app.flush_dirty();
            }
        })
        .map_err(|e| anyhow::anyhow!("inserting command channel: {e}"))?;

    // OCR results from worker threads: copy text + notify, never logged.
    loop_handle
        .insert_source(ocr_channel, |event, _meta, app: &mut App| {
            if let calloop::channel::Event::Msg((source, result)) = event {
                app.finish_ocr(&source, result);
                app.flush_dirty();
            }
        })
        .map_err(|e| anyhow::anyhow!("inserting OCR channel: {e}"))?;

    // PicGo upload results: copy the chosen link format + notify.
    loop_handle
        .insert_source(upload_channel, |event, _meta, app: &mut App| {
            if let calloop::channel::Event::Msg((source, result)) = event {
                app.finish_upload(&source, result);
                app.flush_dirty();
            }
        })
        .map_err(|e| anyhow::anyhow!("inserting upload channel: {e}"))?;

    // Wayland event source.
    let source = WaylandSource::new(conn.clone(), event_queue);
    loop_handle
        .insert_source(source, |_event, queue, app: &mut App| {
            let res = queue.dispatch_pending(app);
            app.flush_dirty();
            res
        })
        .map_err(|e| anyhow::anyhow!("inserting wayland source: {e}"))?;

    // Animation timer: GIF frame playback and history slideshow replay.
    let anim_timer = calloop::timer::Timer::from_duration(Duration::from_millis(80));
    loop_handle
        .insert_source(anim_timer, |_deadline, _meta, app: &mut App| {
            app.tick_animations();
            calloop::timer::TimeoutAction::ToDuration(Duration::from_millis(80))
        })
        .map_err(|e| anyhow::anyhow!("inserting animation timer: {e}"))?;

    // Everything is wired up: let the caller spawn IPC / tray / hotkey threads.
    ready(tx.clone());
    app.flush_dirty();

    while !app.exit {
        if let Err(e) = event_loop.dispatch(None, &mut app) {
            log::error!("event loop error: {e}");
            break;
        }
        app.flush_dirty();
    }
    Ok(())
}
