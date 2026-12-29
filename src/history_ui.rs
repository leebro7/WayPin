//! History browser: a centered layer-shell panel listing recent captures with
//! thumbnails. Supports copy, pin, delete and keyboard navigation.

use crate::app::{App, BTN_LEFT, paint_buffer};
use crate::clipboard;
use crate::history;
use crate::notify;
use crate::text::{draw_text, draw_text_centered, measure_text, rounded_rect_path};
use crate::ui;
use cairo::{Context as CairoContext, Filter, ImageSurface};
use smithay_client_toolkit::reexports::client::Proxy;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_surface};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerSurface,
};

pub const HISTORY_W: f64 = 860.0;
pub const HISTORY_H: f64 = 600.0;
const HEADER_H: f64 = 56.0;
const FOOTER_H: f64 = 56.0;
const PAD: f64 = 16.0;
const GAP: f64 = 12.0;
const COLS: usize = 4;
const CELL_H: f64 = 148.0;
const LABEL_H: f64 = 26.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HistBtn {
    Copy,
    Upload,
    Pin,
    Delete,
    Replay,
    Close,
}

/// Milliseconds each history entry stays selected while replaying.
pub const REPLAY_INTERVAL_MS: u32 = 1200;

pub struct HistoryUi {
    pub layer: LayerSurface,
    pub wl: wl_surface::WlSurface,
    pub ox: i32,
    pub oy: i32,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub configured: bool,
    pub dirty: bool,
    pub entries: Vec<history::Entry>,
    pub thumbs: Vec<Option<ImageSurface>>,
    pub selected: usize,
    pub hover: Option<usize>,
    pub hover_btn: Option<HistBtn>,
    pub page: usize,
    pub last_click: Option<(std::time::Instant, usize)>,
    /// Slideshow replay: cycles through history entries automatically.
    pub replay: bool,
    pub replay_accum_ms: u32,
}

fn cell_size() -> (f64, f64) {
    let cw = (HISTORY_W - 2.0 * PAD - (COLS as f64 - 1.0) * GAP) / COLS as f64;
    (cw, CELL_H)
}

fn per_page() -> usize {
    let rows = ((HISTORY_H - HEADER_H - FOOTER_H - 8.0) / (CELL_H + GAP)).floor() as usize;
    rows.max(1) * COLS
}

fn cell_rect(idx_in_page: usize) -> (f64, f64, f64, f64) {
    let (cw, ch) = cell_size();
    let col = idx_in_page % COLS;
    let row = idx_in_page / COLS;
    let x = PAD + col as f64 * (cw + GAP);
    let y = HEADER_H + 4.0 + row as f64 * (ch + GAP);
    (x, y, cw, ch)
}

pub fn buttons(w: f64, h: f64) -> Vec<(HistBtn, (f64, f64, f64, f64))> {
    let specs = [
        (HistBtn::Close, "关闭 (Esc)", false, 92.0),
        (HistBtn::Replay, "回放 (R)", false, 100.0),
        (HistBtn::Delete, "删除 (Del)", false, 96.0),
        (HistBtn::Pin, "贴图 (Ctrl+P)", false, 108.0),
        (HistBtn::Upload, "上传 (Ctrl+U)", false, 108.0),
        (HistBtn::Copy, "复制 (Enter)", true, 104.0),
    ];
    let bw_h = 32.0;
    let y = h - FOOTER_H + (FOOTER_H - bw_h) / 2.0;
    let mut x = w - PAD;
    let mut out = Vec::new();
    for (btn, label, primary, width) in specs {
        x -= width;
        out.push((btn, (x, y, width, bw_h)));
        x -= 8.0;
        let _ = (label, primary);
    }
    out
}

fn make_thumb(entry: &history::Entry, tw: u32, th: u32) -> Option<ImageSurface> {
    let frame = history::load(entry).ok()?;
    let scale = (tw as f64 / frame.width as f64)
        .min(th as f64 / frame.height as f64)
        .min(1.0);
    let nw = (frame.width as f64 * scale).round().max(1.0) as u32;
    let nh = (frame.height as f64 * scale).round().max(1.0) as u32;
    let small = if nw < frame.width || nh < frame.height {
        frame.resize(nw, nh)
    } else {
        frame
    };
    small.to_cairo().ok()
}

impl App {
    pub fn open_history(&mut self) {
        self.history_ui = None;
        let outs = self.outputs();
        if outs.is_empty() {
            log::warn!("no outputs for history window");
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
        let w = HISTORY_W.min(ow as f64 - 24.0).max(320.0);
        let h = HISTORY_H.min(oh as f64 - 24.0).max(240.0);
        let x = ox + ((ow as f64 - w) / 2.0).round() as i32;
        let y = oy + ((oh as f64 - h) / 2.0).round() as i32;

        let entries = history::list();
        let mut thumbs = Vec::with_capacity(entries.len());
        let (cw, ch) = cell_size();
        let tw = (cw - 12.0).max(16.0) as u32;
        let th = (ch - LABEL_H - 12.0).max(16.0) as u32;
        for (i, e) in entries.iter().enumerate() {
            if i < per_page() {
                thumbs.push(make_thumb(e, tw, th));
            } else {
                thumbs.push(None);
            }
        }

        let wl = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            wl.clone(),
            Layer::Overlay,
            Some("waypin-history"),
            Some(&out_wl),
        );
        layer.set_anchor(Anchor::TOP | Anchor::LEFT);
        layer.set_size(w as u32, h as u32);
        layer.set_margin(y - oy, 0, 0, x - ox);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();

        self.history_ui = Some(HistoryUi {
            layer,
            wl,
            ox,
            oy,
            x,
            y,
            w: w as u32,
            h: h as u32,
            configured: false,
            dirty: true,
            entries,
            thumbs,
            selected: 0,
            hover: None,
            hover_btn: None,
            page: 0,
            last_click: None,
            replay: false,
            replay_accum_ms: 0,
        });
        self.focus = crate::app::Focus::History;
    }

    pub fn history_configure(&mut self, w: u32, h: u32) {
        let Some(ui) = self.history_ui.as_mut() else {
            return;
        };
        if w > 0 {
            ui.w = w;
        }
        if h > 0 {
            ui.h = h;
        }
        ui.configured = true;
        ui.dirty = true;
        log::debug!("history configured {w}x{h}");
    }

    pub fn history_redraw(&mut self) {
        let Some(ui) = self.history_ui.as_mut() else {
            return;
        };
        if !ui.configured || ui.w == 0 || ui.h == 0 {
            return;
        }
        ui.dirty = false;
        let dark = self.config.theme != "light";
        let ui = self.history_ui.as_ref().unwrap();
        let wl = ui.wl.clone();
        paint_buffer(&mut self.pool, &wl, ui.w, ui.h, |ctx| {
            draw_history(ctx, ui, dark);
        });
        wl.commit();
    }

    fn history_reload(&mut self) {
        let Some(ui) = self.history_ui.as_mut() else {
            return;
        };
        ui.entries = history::list();
        let (cw, ch) = cell_size();
        let tw = (cw - 12.0).max(16.0) as u32;
        let th = (ch - LABEL_H - 12.0).max(16.0) as u32;
        ui.thumbs = ui
            .entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                if i < per_page() * (ui.page + 1) {
                    make_thumb(e, tw, th)
                } else {
                    None
                }
            })
            .collect();
        if ui.selected >= ui.entries.len() {
            ui.selected = ui.entries.len().saturating_sub(1);
        }
        ui.dirty = true;
    }

    fn history_copy_selected(&mut self) {
        let Some(ui) = self.history_ui.as_ref() else {
            return;
        };
        let Some(e) = ui.entries.get(ui.selected).cloned() else {
            return;
        };
        match history::load(&e)
            .and_then(|f| f.to_png())
            .and_then(|png| clipboard::copy_png(&png).map_err(|err| anyhow::anyhow!("{err:#}")))
        {
            Ok(()) => {
                if self.config.notifications {
                    notify::notify(
                        "已复制历史图片",
                        &format!("{} × {} 像素", e.width, e.height),
                    );
                }
                self.close_history();
            }
            Err(err) => {
                log::error!("history copy failed: {err:#}");
                notify::notify("WayPin 复制失败", &format!("{err:#}"));
            }
        }
    }

    fn history_upload_selected(&mut self) {
        let Some(ui) = self.history_ui.as_ref() else {
            return;
        };
        let Some(e) = ui.entries.get(ui.selected).cloned() else {
            return;
        };
        match history::load(&e) {
            Ok(frame) => {
                self.close_history();
                self.start_upload_frame(frame, "历史截图");
            }
            Err(err) => {
                log::error!("history upload load failed: {err:#}");
                notify::notify("WayPin 上传失败", &format!("读取历史截图失败：{err:#}"));
            }
        }
    }

    fn history_pin_selected(&mut self) {
        let Some(ui) = self.history_ui.as_ref() else {
            return;
        };
        let Some(e) = ui.entries.get(ui.selected).cloned() else {
            return;
        };
        match history::load(&e) {
            Ok(frame) => {
                self.close_history();
                self.pin_frame(frame, None);
            }
            Err(err) => {
                log::error!("history load failed: {err:#}");
            }
        }
    }

    fn history_delete_selected(&mut self) {
        let Some(ui) = self.history_ui.as_ref() else {
            return;
        };
        let Some(e) = ui.entries.get(ui.selected).cloned() else {
            return;
        };
        if let Err(err) = history::remove(&e.id) {
            log::warn!("history remove failed: {err:#}");
        }
        self.history_reload();
    }

    pub fn close_history(&mut self) {
        self.history_ui = None;
        if self.focus == crate::app::Focus::History {
            self.focus = crate::app::Focus::None;
        }
    }

    fn history_hit_cell(&self, lx: f64, ly: f64) -> Option<usize> {
        let ui = self.history_ui.as_ref()?;
        let pp = per_page();
        let start = ui.page * pp;
        for i in 0..pp {
            if start + i >= ui.entries.len() {
                break;
            }
            let (x, y, w, h) = cell_rect(i);
            if lx >= x && lx <= x + w && ly >= y && ly <= y + h {
                return Some(start + i);
            }
        }
        None
    }

    fn history_hit_button(&self, lx: f64, ly: f64) -> Option<HistBtn> {
        let ui = self.history_ui.as_ref()?;
        for (btn, (x, y, w, h)) in buttons(ui.w as f64, ui.h as f64) {
            if lx >= x && lx <= x + w && ly >= y && ly <= y + h {
                return Some(btn);
            }
        }
        None
    }

    fn history_set_page(&mut self, page: usize) {
        let Some(ui) = self.history_ui.as_mut() else {
            return;
        };
        let pp = per_page();
        let max_page = ui.entries.len().saturating_sub(1) / pp;
        let np = page.min(max_page);
        if np != ui.page {
            ui.page = np;
            ui.selected = (np * pp).min(ui.entries.len().saturating_sub(1));
        }
        self.history_reload();
    }

    fn history_ensure_visible(&mut self) {
        let Some(ui) = self.history_ui.as_mut() else {
            return;
        };
        let pp = per_page();
        let page = ui.selected / pp;
        if page != ui.page {
            ui.page = page;
        }
    }

    fn history_toggle_replay(&mut self) {
        let Some(ui) = self.history_ui.as_mut() else {
            return;
        };
        if ui.entries.len() < 2 {
            return;
        }
        ui.replay = !ui.replay;
        ui.replay_accum_ms = 0;
        ui.dirty = true;
    }

    /// Advance history replay. Called from the daemon animation timer.
    pub fn history_tick(&mut self, elapsed_ms: u32) -> bool {
        let Some(ui) = self.history_ui.as_mut() else {
            return false;
        };
        if !ui.replay || ui.entries.len() < 2 {
            return false;
        }
        ui.replay_accum_ms = ui.replay_accum_ms.saturating_add(elapsed_ms);
        if ui.replay_accum_ms < REPLAY_INTERVAL_MS {
            return false;
        }
        ui.replay_accum_ms %= REPLAY_INTERVAL_MS;
        ui.selected = (ui.selected + 1) % ui.entries.len();
        ui.dirty = true;
        self.history_ensure_visible();
        true
    }

    pub fn history_pointer(&mut self, event: &PointerEvent) {
        let (lx, ly) = event.position;
        match event.kind {
            PointerEventKind::Motion { .. } => {
                let cell = self.history_hit_cell(lx, ly);
                let btn = self.history_hit_button(lx, ly);
                if let Some(ui) = self.history_ui.as_mut() {
                    if ui.hover != cell || ui.hover_btn != btn {
                        ui.hover = cell;
                        ui.hover_btn = btn;
                        ui.dirty = true;
                    }
                }
            }
            PointerEventKind::Leave { .. } => {
                if let Some(ui) = self.history_ui.as_mut() {
                    if ui.hover.is_some() || ui.hover_btn.is_some() {
                        ui.hover = None;
                        ui.hover_btn = None;
                        ui.dirty = true;
                    }
                }
            }
            PointerEventKind::Press { button, .. } => {
                if button != BTN_LEFT {
                    self.close_history();
                    return;
                }
                if let Some(btn) = self.history_hit_button(lx, ly) {
                    match btn {
                        HistBtn::Copy => self.history_copy_selected(),
                        HistBtn::Upload => self.history_upload_selected(),
                        HistBtn::Pin => self.history_pin_selected(),
                        HistBtn::Delete => self.history_delete_selected(),
                        HistBtn::Replay => self.history_toggle_replay(),
                        HistBtn::Close => self.close_history(),
                    }
                    return;
                }
                if let Some(idx) = self.history_hit_cell(lx, ly) {
                    let now = std::time::Instant::now();
                    let dbl = self
                        .history_ui
                        .as_ref()
                        .and_then(|u| u.last_click)
                        .map_or(false, |(t, i)| {
                            i == idx && now.duration_since(t).as_millis() < 420
                        });
                    if let Some(ui) = self.history_ui.as_mut() {
                        ui.selected = idx;
                        ui.last_click = Some((now, idx));
                        ui.dirty = true;
                    }
                    if dbl {
                        self.history_copy_selected();
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                let delta = crate::app::axis_steps(&vertical);
                if delta != 0.0 {
                    let cur = self.history_ui.as_ref().map(|u| u.page).unwrap_or(0);
                    if delta > 0.0 {
                        self.history_set_page(cur + 1);
                    } else {
                        self.history_set_page(cur.saturating_sub(1));
                    }
                }
            }
            _ => {}
        }
    }

    pub fn history_key(&mut self, event: KeyEvent, mods: Modifiers) {
        let Some(ui) = self.history_ui.as_ref() else {
            return;
        };
        let sym = event.keysym;
        let count = ui.entries.len();
        let pp = per_page();
        let cols = COLS;
        match sym {
            Keysym::Escape => self.close_history(),
            Keysym::Return | Keysym::KP_Enter => self.history_copy_selected(),
            Keysym::Delete | Keysym::BackSpace => self.history_delete_selected(),
            // 逗号 / 句号：上一张 / 下一张（与方向键等价）
            Keysym::comma if count > 0 => {
                if let Some(ui) = self.history_ui.as_mut() {
                    ui.selected = ui.selected.saturating_sub(1);
                    ui.dirty = true;
                }
                self.history_ensure_visible();
            }
            Keysym::period if count > 0 => {
                if let Some(ui) = self.history_ui.as_mut() {
                    ui.selected = (ui.selected + 1).min(count - 1);
                    ui.dirty = true;
                }
                self.history_ensure_visible();
            }
            Keysym::Left if count > 0 => {
                if let Some(ui) = self.history_ui.as_mut() {
                    ui.selected = ui.selected.saturating_sub(1);
                    ui.dirty = true;
                }
                self.history_ensure_visible();
            }
            Keysym::Right if count > 0 => {
                if let Some(ui) = self.history_ui.as_mut() {
                    ui.selected = (ui.selected + 1).min(count - 1);
                    ui.dirty = true;
                }
                self.history_ensure_visible();
            }
            Keysym::Up if count > 0 => {
                if let Some(ui) = self.history_ui.as_mut() {
                    ui.selected = ui.selected.saturating_sub(cols);
                    ui.dirty = true;
                }
                self.history_ensure_visible();
            }
            Keysym::Down if count > 0 => {
                if let Some(ui) = self.history_ui.as_mut() {
                    ui.selected = (ui.selected + cols).min(count - 1);
                    ui.dirty = true;
                }
                self.history_ensure_visible();
            }
            Keysym::Page_Down => {
                let cur = self.history_ui.as_ref().map(|u| u.page).unwrap_or(0);
                self.history_set_page(cur + 1);
            }
            Keysym::Page_Up => {
                let cur = self.history_ui.as_ref().map(|u| u.page).unwrap_or(0);
                self.history_set_page(cur.saturating_sub(1));
            }
            Keysym::Home if count > 0 => {
                if let Some(ui) = self.history_ui.as_mut() {
                    ui.selected = 0;
                    ui.dirty = true;
                }
                self.history_ensure_visible();
            }
            Keysym::End if count > 0 => {
                if let Some(ui) = self.history_ui.as_mut() {
                    ui.selected = count - 1;
                    ui.dirty = true;
                }
                self.history_ensure_visible();
            }
            Keysym::p | Keysym::P if mods.ctrl => self.history_pin_selected(),
            Keysym::u | Keysym::U if mods.ctrl => self.history_upload_selected(),
            Keysym::r | Keysym::R if !mods.ctrl && !mods.alt => {
                self.history_toggle_replay();
            }
            _ => {
                let _ = pp;
            }
        }
    }
}

fn draw_history(ctx: &CairoContext, ui: &HistoryUi, dark: bool) {
    let w = ui.w as f64;
    let h = ui.h as f64;
    let panel: [f64; 4] = if dark {
        [0.085, 0.09, 0.105, 0.985]
    } else {
        [0.965, 0.97, 0.98, 0.99]
    };
    let border: [f64; 4] = if dark {
        [1.0, 1.0, 1.0, 0.10]
    } else {
        [0.0, 0.0, 0.0, 0.12]
    };
    let sep: [f64; 4] = if dark {
        [1.0, 1.0, 1.0, 0.08]
    } else {
        [0.0, 0.0, 0.0, 0.09]
    };
    let title_col: [f32; 4] = if dark {
        [0.95, 0.96, 0.98, 1.0]
    } else {
        [0.10, 0.11, 0.14, 1.0]
    };
    let dim_col: [f32; 4] = if dark {
        [0.62, 0.65, 0.72, 1.0]
    } else {
        [0.40, 0.43, 0.50, 1.0]
    };
    let hint_col: [f32; 4] = if dark {
        [0.55, 0.58, 0.65, 1.0]
    } else {
        [0.44, 0.47, 0.54, 1.0]
    };
    let cell_bg: [f64; 4] = if dark {
        [1.0, 1.0, 1.0, 0.035]
    } else {
        [0.0, 0.0, 0.0, 0.03]
    };
    let cell_hover: [f64; 4] = if dark {
        [1.0, 1.0, 1.0, 0.07]
    } else {
        [0.0, 0.0, 0.0, 0.06]
    };
    let cell_sel: [f64; 4] = if dark {
        [0.24, 0.52, 1.0, 0.18]
    } else {
        [0.16, 0.46, 1.0, 0.12]
    };
    let sel_border: [f64; 4] = if dark {
        [0.24, 0.56, 1.0, 0.95]
    } else {
        [0.14, 0.44, 0.95, 0.95]
    };
    let cell_border: [f64; 4] = if dark {
        [1.0, 1.0, 1.0, 0.08]
    } else {
        [0.0, 0.0, 0.0, 0.10]
    };
    let thumb_bg: [f64; 4] = if dark {
        [0.0, 0.0, 0.0, 0.28]
    } else {
        [0.0, 0.0, 0.0, 0.06]
    };
    let label_col: [f32; 4] = if dark {
        [0.74, 0.76, 0.82, 1.0]
    } else {
        [0.28, 0.30, 0.36, 1.0]
    };
    let label_sel: [f32; 4] = if dark {
        [0.92, 0.95, 1.0, 1.0]
    } else {
        [0.08, 0.12, 0.22, 1.0]
    };
    let placeholder: [f32; 4] = if dark {
        [0.5, 0.52, 0.58, 1.0]
    } else {
        [0.45, 0.48, 0.55, 1.0]
    };

    // Background panel (full-bleed rounded window).
    rounded_rect_path(ctx, 0.0, 0.0, w, h, 14.0);
    ctx.set_source_rgba(panel[0], panel[1], panel[2], panel[3]);
    let _ = ctx.fill_preserve();
    ctx.set_source_rgba(border[0], border[1], border[2], border[3]);
    ctx.set_line_width(1.0);
    let _ = ctx.stroke();

    // Header.
    let title = "历史记录";
    draw_text(ctx, title, PAD, 16.0, 19.0, title_col, true);
    let (tw, _) = measure_text(title, 19.0, true);
    let count = format!("共 {} 张", ui.entries.len());
    draw_text(ctx, &count, PAD + tw + 12.0, 21.0, 13.0, dim_col, false);
    let pp = per_page();
    let pages = (ui.entries.len() + pp - 1) / pp;
    if pages > 1 {
        let page_label = format!("第 {} / {} 页", ui.page + 1, pages.max(1));
        let (pw, _) = measure_text(&page_label, 13.0, false);
        draw_text(ctx, &page_label, w - PAD - pw, 21.0, 13.0, dim_col, false);
    }
    // Separator under header.
    ctx.set_source_rgba(sep[0], sep[1], sep[2], sep[3]);
    ctx.set_line_width(1.0);
    ctx.move_to(PAD, HEADER_H - 2.0);
    ctx.line_to(w - PAD, HEADER_H - 2.0);
    let _ = ctx.stroke();

    if ui.entries.is_empty() {
        let msg = "还没有历史截图";
        let (mw, _) = measure_text(msg, 17.0, false);
        draw_text_centered(
            ctx,
            msg,
            (0.0, HEADER_H, w, h - HEADER_H - FOOTER_H),
            17.0,
            dim_col,
            false,
        );
        let _ = mw;
    } else {
        let start = ui.page * pp;
        for i in 0..pp {
            let idx = start + i;
            if idx >= ui.entries.len() {
                break;
            }
            let (x, y, cw, ch) = cell_rect(i);
            let selected = idx == ui.selected;
            let hover = ui.hover == Some(idx);
            // Cell background.
            rounded_rect_path(ctx, x, y, cw, ch, 9.0);
            if selected {
                ctx.set_source_rgba(cell_sel[0], cell_sel[1], cell_sel[2], cell_sel[3]);
            } else if hover {
                ctx.set_source_rgba(cell_hover[0], cell_hover[1], cell_hover[2], cell_hover[3]);
            } else {
                ctx.set_source_rgba(cell_bg[0], cell_bg[1], cell_bg[2], cell_bg[3]);
            }
            let _ = ctx.fill_preserve();
            if selected {
                ctx.set_source_rgba(sel_border[0], sel_border[1], sel_border[2], sel_border[3]);
                ctx.set_line_width(1.8);
            } else {
                ctx.set_source_rgba(
                    cell_border[0],
                    cell_border[1],
                    cell_border[2],
                    cell_border[3],
                );
                ctx.set_line_width(1.0);
            }
            let _ = ctx.stroke();

            // Thumbnail area.
            let area = (x + 6.0, y + 6.0, cw - 12.0, ch - LABEL_H - 12.0);
            rounded_rect_path(ctx, area.0, area.1, area.2, area.3, 5.0);
            ctx.set_source_rgba(thumb_bg[0], thumb_bg[1], thumb_bg[2], thumb_bg[3]);
            let _ = ctx.fill();
            if let Some(Some(thumb)) = ui.thumbs.get(idx) {
                let (sw, sh) = (thumb.width() as f64, thumb.height() as f64);
                let dx = area.0 + (area.2 - sw) / 2.0;
                let dy = area.1 + (area.3 - sh) / 2.0;
                ctx.save();
                rounded_rect_path(ctx, area.0, area.1, area.2, area.3, 5.0);
                ctx.clip();
                let _ = ctx.set_source_surface(thumb, dx.round(), dy.round());
                ctx.source().set_filter(Filter::Good);
                let _ = ctx.paint();
                ctx.restore();
            } else {
                draw_text_centered(ctx, "…", area, 18.0, placeholder, false);
            }

            // Label: timestamp + dimensions.
            let e = &ui.entries[idx];
            let when = e
                .created
                .get(11..16)
                .map(|s| s.to_string())
                .unwrap_or_else(|| e.created.clone());
            let label = format!("{when}  {}×{}", e.width, e.height);
            draw_text(
                ctx,
                &label,
                x + 8.0,
                y + ch - LABEL_H + 4.0,
                12.5,
                if selected { label_sel } else { label_col },
                false,
            );
        }
    }

    // Footer separator.
    ctx.set_source_rgba(sep[0], sep[1], sep[2], sep[3]);
    ctx.set_line_width(1.0);
    ctx.move_to(PAD, h - FOOTER_H + 2.0);
    ctx.line_to(w - PAD, h - FOOTER_H + 2.0);
    let _ = ctx.stroke();

    // Hint on the left.
    draw_text(
        ctx,
        "双击复制 · 方向键或逗号/句号选择",
        PAD,
        h - FOOTER_H + 20.0,
        12.5,
        hint_col,
        false,
    );

    // Buttons.
    for (btn, rect) in buttons(w, h) {
        let (label, primary) = match btn {
            HistBtn::Copy => ("复制 (Enter)", true),
            HistBtn::Upload => ("上传 (Ctrl+U)", false),
            HistBtn::Pin => ("贴图 (Ctrl+P)", false),
            HistBtn::Delete => ("删除 (Del)", false),
            HistBtn::Replay => {
                if ui.replay {
                    ("停止回放 (R)", true)
                } else {
                    ("回放 (R)", false)
                }
            }
            HistBtn::Close => ("关闭 (Esc)", false),
        };
        let enabled = if matches!(btn, HistBtn::Replay) {
            ui.entries.len() >= 2
        } else {
            !ui.entries.is_empty() || matches!(btn, HistBtn::Close)
        };
        ui::draw_button(
            ctx,
            rect,
            label,
            primary,
            ui.hover_btn == Some(btn) || (matches!(btn, HistBtn::Replay) && ui.replay),
            enabled,
            dark,
        );
    }
}
