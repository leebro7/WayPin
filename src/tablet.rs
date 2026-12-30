//! Graphics tablet support (`zwp_tablet_v2`): absolute pen input, pressure,
//! eraser tool and a client-side crosshair cursor. Tablet events are turned
//! into the same synthetic `PointerEvent`s the mouse uses, with the current
//! tip pressure stored in `App::input_pressure` for the annotation code.

use crate::app::{App, paint_buffer, BTN_LEFT};
use smithay_client_toolkit::globals::GlobalData;
use smithay_client_toolkit::reexports::client::globals::GlobalList;
use smithay_client_toolkit::reexports::client::protocol::{wl_seat, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, Proxy, QueueHandle};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2,
    zwp_tablet_pad_group_v2::ZwpTabletPadGroupV2,
    zwp_tablet_pad_ring_v2::ZwpTabletPadRingV2,
    zwp_tablet_pad_strip_v2::ZwpTabletPadStripV2,
    zwp_tablet_pad_v2::ZwpTabletPadV2,
    zwp_tablet_seat_v2::{Event as SeatEvent, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::{
        Capability, Event as ToolEvent, Type as ToolType, ZwpTabletToolV2,
    },
    zwp_tablet_v2::{Event as TabletEvent, ZwpTabletV2},
};

pub const TOOL_ERASER: u32 = 0x141;
const CURSOR_SIZE: u32 = 24;

/// One physical tablet tool tracked by the compositor.
pub struct TabletToolState {
    pub tool: ZwpTabletToolV2,
    pub kind: u32,
    pub has_pressure: bool,
    /// Surface the tool is currently in proximity of.
    pub surface: Option<wl_surface::WlSurface>,
    pub serial: u32,
    pub x: f64,
    pub y: f64,
    pub pressure: f64,
    pending_enter: bool,
    pending_motion: bool,
    pending_press: bool,
    pending_release: bool,
    pending_leave: bool,
    down: bool,
    removed: bool,
}

impl TabletToolState {
    fn new(tool: ZwpTabletToolV2) -> Self {
        Self {
            tool,
            kind: 0,
            has_pressure: false,
            surface: None,
            serial: 0,
            x: 0.0,
            y: 0.0,
            pressure: 1.0,
            pending_enter: false,
            pending_motion: false,
            pending_press: false,
            pending_release: false,
            pending_leave: false,
            down: false,
            removed: false,
        }
    }
}

#[derive(Default)]
pub struct TabletState {
    pub manager: Option<ZwpTabletManagerV2>,
    pub seat: Option<ZwpTabletSeatV2>,
    pub tablets: Vec<ZwpTabletV2>,
    pub tools: Vec<TabletToolState>,
    /// Client-side cursor surface shared by all tablet tools.
    pub cursor_surface: Option<wl_surface::WlSurface>,
}

/// Bind `zwp_tablet_manager_v2` and request the tablet seat for `seat`.
pub fn bind(
    globals: &GlobalList,
    qh: &QueueHandle<App>,
    seat: Option<&wl_seat::WlSeat>,
) -> TabletState {
    let mut state = TabletState::default();
    match globals.bind::<ZwpTabletManagerV2, _, _>(qh, 1..=2, GlobalData) {
        Ok(manager) => {
            if let Some(seat) = seat {
                state.seat = Some(manager.get_tablet_seat(seat, qh, GlobalData));
            }
            state.manager = Some(manager);
            log::info!("zwp_tablet_manager_v2 bound");
        }
        Err(e) => {
            log::info!("zwp_tablet_manager_v2 unavailable: {e:?}");
        }
    }
    state
}

impl TabletState {
    pub fn bind_seat(&mut self, seat: &wl_seat::WlSeat, qh: &QueueHandle<App>) {
        if self.seat.is_none() {
            if let Some(manager) = self.manager.as_ref() {
                self.seat = Some(manager.get_tablet_seat(seat, qh, GlobalData));
            }
        }
    }
}

/// Create (once) the crosshair cursor surface used for tablet tools.
pub fn ensure_cursor(app: &mut App, qh: &QueueHandle<App>) -> wl_surface::WlSurface {
    if let Some(s) = app.tablet.cursor_surface.as_ref() {
        return s.clone();
    }
    let wl = app.compositor.create_surface(qh);
    paint_buffer(&mut app.pool, &wl, CURSOR_SIZE, CURSOR_SIZE, |ctx| {
        let c = CURSOR_SIZE as f64 / 2.0;
        // Dark outline then white crosshair so it reads on any background.
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.75);
        ctx.set_line_width(3.2);
        ctx.move_to(c, 2.0);
        ctx.line_to(c, CURSOR_SIZE as f64 - 2.0);
        ctx.move_to(2.0, c);
        ctx.line_to(CURSOR_SIZE as f64 - 2.0, c);
        ctx.stroke().ok();
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.98);
        ctx.set_line_width(1.4);
        ctx.move_to(c, 2.0);
        ctx.line_to(c, CURSOR_SIZE as f64 - 2.0);
        ctx.move_to(2.0, c);
        ctx.line_to(CURSOR_SIZE as f64 - 2.0, c);
        ctx.stroke().ok();
    });
    wl.commit();
    app.tablet.cursor_surface = Some(wl.clone());
    wl
}

impl App {
    fn tablet_tool_index(&self, tool: &ZwpTabletToolV2) -> Option<usize> {
        self.tablet
            .tools
            .iter()
            .position(|t| t.tool.id() == tool.id())
    }

    fn send_tablet_pointer(
        &mut self,
        surface: &wl_surface::WlSurface,
        position: (f64, f64),
        kind: PointerEventKind,
        pressure: f64,
        eraser: bool,
    ) {
        self.input_pressure = pressure.clamp(0.05, 1.0);
        self.input_eraser = eraser;
        let ev = PointerEvent {
            surface: surface.clone(),
            position,
            kind,
        };
        self.dispatch_pointer_event(surface, &ev);
    }

    fn flush_tablet_tool(&mut self, i: usize) {
        let Some(tool) = self.tablet.tools.get(i) else {
            return;
        };
        let enter = tool.pending_enter;
        let motion = tool.pending_motion;
        let press = tool.pending_press;
        let release = tool.pending_release;
        let leave = tool.pending_leave;
        if !(enter || motion || press || release || leave) {
            return;
        }
        let surface = tool.surface.clone();
        let pos = (tool.x, tool.y);
        let pressure = tool.pressure.clamp(0.05, 1.0);
        let serial = tool.serial;
        let eraser = tool.kind == TOOL_ERASER;
        if let Some(tool) = self.tablet.tools.get_mut(i) {
            tool.pending_enter = false;
            tool.pending_motion = false;
            tool.pending_press = false;
            tool.pending_release = false;
            tool.pending_leave = false;
        }
        let Some(surface) = surface else { return };
        if enter {
            self.send_tablet_pointer(
                &surface,
                pos,
                PointerEventKind::Enter { serial },
                pressure,
                eraser,
            );
        }
        if enter || motion {
            self.send_tablet_pointer(
                &surface,
                pos,
                PointerEventKind::Motion { time: 0 },
                pressure,
                eraser,
            );
        }
        if press {
            self.send_tablet_pointer(
                &surface,
                pos,
                PointerEventKind::Press {
                    time: 0,
                    button: BTN_LEFT,
                    serial,
                },
                pressure,
                eraser,
            );
        }
        if release {
            self.send_tablet_pointer(
                &surface,
                pos,
                PointerEventKind::Release {
                    time: 0,
                    button: BTN_LEFT,
                    serial,
                },
                pressure,
                eraser,
            );
        }
        if leave {
            self.send_tablet_pointer(
                &surface,
                pos,
                PointerEventKind::Leave { serial },
                pressure,
                eraser,
            );
        }
    }
}

impl Dispatch<ZwpTabletManagerV2, GlobalData> for App {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTabletManagerV2,
        _event: <ZwpTabletManagerV2 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTabletSeatV2, GlobalData> for App {
    wayland_client::event_created_child!(App, ZwpTabletSeatV2, [
        0 => (ZwpTabletV2, GlobalData),
        1 => (ZwpTabletToolV2, GlobalData),
        2 => (ZwpTabletPadV2, GlobalData),
    ]);

    fn event(
        state: &mut Self,
        _proxy: &ZwpTabletSeatV2,
        event: SeatEvent,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            SeatEvent::TabletAdded { id } => {
                log::info!("tablet added");
                state.tablet.tablets.push(id);
            }
            SeatEvent::ToolAdded { id } => {
                log::info!("tablet tool added");
                state
                    .tablet
                    .tools
                    .push(TabletToolState::new(id));
            }
            SeatEvent::PadAdded { id } => {
                // Pads are not used yet; keep the object alive but ignore its
                // events (destroying it can race with queued description events).
                log::debug!("tablet pad added (ignored)");
                let _ = id;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTabletV2, GlobalData> for App {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTabletV2,
        event: TabletEvent,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let TabletEvent::Name { name } = event {
            log::debug!("tablet name: {name}");
        }
    }
}

impl Dispatch<ZwpTabletPadV2, GlobalData> for App {
    wayland_client::event_created_child!(App, ZwpTabletPadV2, [
        0 => (ZwpTabletPadGroupV2, GlobalData),
    ]);

    fn event(
        _state: &mut Self,
        _proxy: &ZwpTabletPadV2,
        _event: <ZwpTabletPadV2 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTabletToolV2, GlobalData> for App {
    fn event(
        state: &mut Self,
        proxy: &ZwpTabletToolV2,
        event: ToolEvent,
        _data: &GlobalData,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let Some(i) = state.tablet_tool_index(proxy) else {
            return;
        };
        match event {
            ToolEvent::Type { tool_type } => {
                if let wayland_client::WEnum::Value(t) = tool_type {
                    let kind = match t {
                        ToolType::Eraser => TOOL_ERASER,
                        ToolType::Pen => 0x140,
                        ToolType::Brush => 0x142,
                        ToolType::Pencil => 0x143,
                        ToolType::Airbrush => 0x144,
                        ToolType::Finger => 0x145,
                        ToolType::Mouse => 0x146,
                        ToolType::Lens => 0x147,
                        _ => 0,
                    };
                    if let Some(tool) = state.tablet.tools.get_mut(i) {
                        tool.kind = kind;
                    }
                }
            }
            ToolEvent::Capability { capability } => {
                if let wayland_client::WEnum::Value(Capability::Pressure) = capability {
                    if let Some(tool) = state.tablet.tools.get_mut(i) {
                        tool.has_pressure = true;
                    }
                }
            }
            ToolEvent::Done => {
                if let Some(tool) = state.tablet.tools.get(i) {
                    log::info!(
                        "tablet tool ready: type={:#x} pressure={}",
                        tool.kind,
                        tool.has_pressure
                    );
                }
            }
            ToolEvent::ProximityIn {
                serial,
                surface,
                ..
            } => {
                let cursor = ensure_cursor(state, qh);
                proxy.set_cursor(serial, Some(&cursor), (CURSOR_SIZE / 2) as i32, (CURSOR_SIZE / 2) as i32);
                if let Some(tool) = state.tablet.tools.get_mut(i) {
                    tool.surface = Some(surface);
                    tool.serial = serial;
                    tool.pending_enter = true;
                    tool.pending_motion = true;
                }
            }
            ToolEvent::ProximityOut => {
                if let Some(tool) = state.tablet.tools.get_mut(i) {
                    if tool.down {
                        tool.pending_release = true;
                        tool.down = false;
                    }
                    tool.pending_leave = true;
                }
            }
            ToolEvent::Motion { x, y } => {
                if let Some(tool) = state.tablet.tools.get_mut(i) {
                    tool.x = x;
                    tool.y = y;
                    tool.pending_motion = true;
                }
            }
            ToolEvent::Pressure { pressure } => {
                if let Some(tool) = state.tablet.tools.get_mut(i) {
                    tool.pressure = (pressure as f64 / 65535.0).clamp(0.0, 1.0);
                    tool.pending_motion = true;
                }
            }
            ToolEvent::Down { serial } => {
                if let Some(tool) = state.tablet.tools.get_mut(i) {
                    tool.serial = serial;
                    if !tool.down {
                        tool.down = true;
                        tool.pending_press = true;
                    }
                }
            }
            ToolEvent::Up => {
                if let Some(tool) = state.tablet.tools.get_mut(i) {
                    if tool.down {
                        tool.down = false;
                        tool.pending_release = true;
                    }
                }
            }
            ToolEvent::Button { button, state: bstate, .. } => {
                // Barrel buttons: stylus button 1 emulates right-click cancel
                // only when not drawing; ignore here to avoid closing the overlay.
                let _ = (button, bstate);
            }
            ToolEvent::Frame { .. } => {
                state.flush_tablet_tool(i);
                if state
                    .tablet
                    .tools
                    .get(i)
                    .map(|t| t.removed)
                    .unwrap_or(false)
                {
                    let tool = state.tablet.tools.remove(i);
                    tool.tool.destroy();
                }
            }
            ToolEvent::Removed => {
                if let Some(tool) = state.tablet.tools.get_mut(i) {
                    if tool.down {
                        tool.pending_release = true;
                        tool.down = false;
                    }
                    tool.pending_leave = true;
                    tool.removed = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTabletPadGroupV2, GlobalData> for App {
    wayland_client::event_created_child!(App, ZwpTabletPadGroupV2, [
        1 => (ZwpTabletPadRingV2, GlobalData),
        2 => (ZwpTabletPadStripV2, GlobalData),
    ]);

    fn event(
        _state: &mut Self,
        _proxy: &ZwpTabletPadGroupV2,
        _event: <ZwpTabletPadGroupV2 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTabletPadRingV2, GlobalData> for App {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTabletPadRingV2,
        _event: <ZwpTabletPadRingV2 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTabletPadStripV2, GlobalData> for App {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpTabletPadStripV2,
        _event: <ZwpTabletPadStripV2 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}
