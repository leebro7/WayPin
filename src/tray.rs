//! System tray icon (StatusNotifierItem via ksni).

use crate::config;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
use std::sync::{Arc, Mutex};

static TRAY_HANDLE: Mutex<Option<Handle<WayPinTray>>> = Mutex::new(None);

pub struct WayPinTray {
    on_command: Arc<dyn Fn(&str) + Send + Sync>,
    autostart: bool,
    recording: bool,
}

impl ksni::Tray for WayPinTray {
    fn id(&self) -> String {
        "waypin".into()
    }

    fn title(&self) -> String {
        "WayPin 截图贴图".into()
    }

    fn icon_name(&self) -> String {
        "waypin".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![tray_icon(32)]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        (self.on_command)("capture");
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let cmd = |c: &'static str| -> Box<dyn Fn(&mut Self) + Send> {
            let on_command = self.on_command.clone();
            Box::new(move |_t: &mut Self| on_command(c))
        };
        vec![
            StandardItem {
                label: "截图".into(),
                shortcut: vec![vec!["F1".into()]],
                activate: cmd("capture"),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "贴图（剪贴板）".into(),
                shortcut: vec![vec!["F3".into()]],
                activate: cmd("pin-clipboard"),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "文字识别（剪贴板图片）".into(),
                activate: cmd("ocr-clipboard"),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "识别二维码（剪贴板图片）".into(),
                activate: cmd("qr-clipboard"),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "上传到图床（剪贴板图片）".into(),
                activate: cmd("upload-clipboard"),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "取色".into(),
                shortcut: vec![vec!["F2".into()]],
                activate: cmd("pick-color"),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "历史记录".into(),
                shortcut: vec![vec!["F4".into()]],
                activate: cmd("history"),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: if self.recording {
                    "停止录制 GIF".into()
                } else {
                    "录制 GIF".into()
                },
                activate: cmd(if self.recording {
                    "record-stop"
                } else {
                    "record"
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "取消贴图穿透".into(),
                activate: cmd("pins-unpass"),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "关闭所有贴图".into(),
                activate: cmd("pins-close-all"),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "WaySetting…".into(),
                activate: cmd("settings"),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "开机自启".into(),
                checked: self.autostart,
                activate: Box::new(|t: &mut Self| {
                    let target = !t.autostart;
                    match config::set_autostart(target) {
                        Ok(v) => t.autostart = v,
                        Err(e) => log::warn!("failed to toggle autostart: {e:#}"),
                    }
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "退出 WayPin".into(),
                activate: cmd("quit"),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Spawn the tray in the background. Returns a handle that can be used to
/// refresh the menu, or an error if no StatusNotifierWatcher is available.
pub fn spawn(
    on_command: Arc<dyn Fn(&str) + Send + Sync>,
) -> Result<Handle<WayPinTray>, ksni::Error> {
    let tray = WayPinTray {
        on_command,
        autostart: config::autostart_enabled(),
        recording: crate::record::is_recording(),
    };
    let handle = tray.assume_sni_available(true).spawn()?;
    if let Ok(mut slot) = TRAY_HANDLE.lock() {
        *slot = Some(handle.clone());
    }
    Ok(handle)
}

/// Rebuild the tray menu after the recording state changed (no-op in CLI
/// processes that never spawned a tray).
pub fn refresh() {
    let recording = crate::record::is_recording();
    let handle = match TRAY_HANDLE.lock() {
        Ok(slot) => slot.clone(),
        Err(e) => e.into_inner().clone(),
    };
    if let Some(handle) = handle {
        let _ = handle.update(move |tray: &mut WayPinTray| {
            tray.recording = recording;
        });
    }
}

/// Render a simple 32x32 icon: rounded accent square with a white viewfinder.
pub fn tray_icon(size: i32) -> ksni::Icon {
    let w = size.max(8);
    let h = w;
    let mut data = vec![0u8; (w * h * 4) as usize];
    let s = w as f64;
    let r = s * 0.22;
    let put = |data: &mut Vec<u8>, x: i32, y: i32, (a, rr, gg, bb): (u8, u8, u8, u8)| {
        if x < 0 || y < 0 || x >= w || y >= h {
            return;
        }
        let i = ((y * w + x) * 4) as usize;
        data[i] = a;
        data[i + 1] = rr;
        data[i + 2] = gg;
        data[i + 3] = bb;
    };
    // Rounded square background with vertical gradient.
    for y in 0..h {
        for x in 0..w {
            let px = x as f64 + 0.5;
            let py = y as f64 + 0.5;
            let dx = (px - r).max(0.0).max(px - (s - r));
            let dy = (py - r).max(0.0).max(py - (s - r));
            let inside = if dx > 0.0 && dy > 0.0 {
                dx * dx + dy * dy <= r * r
            } else {
                true
            };
            if inside {
                let t = py / s;
                let rr = (0.18 + 0.10 * t) * 255.0;
                let gg = (0.52 - 0.12 * t) * 255.0;
                let bb = (0.98 - 0.05 * t) * 255.0;
                put(&mut data, x, y, (255, rr as u8, gg as u8, bb as u8));
            }
        }
    }
    // White viewfinder corners.
    let m = s * 0.26; // margin
    let arm = s * 0.18; // arm length
    let th = (s * 0.075).max(1.5); // thickness
    let white = (255u8, 255u8, 255u8, 255u8);
    let x0 = m;
    let y0 = m;
    let x1 = s - m;
    let y1 = s - m;
    for y in 0..h {
        for x in 0..w {
            let px = x as f64 + 0.5;
            let py = y as f64 + 0.5;
            let near_x0 = (px - x0).abs() <= th && py >= y0 - th / 2.0 && py <= y0 + arm;
            let near_x1 = (px - x1).abs() <= th && py >= y0 - th / 2.0 && py <= y0 + arm;
            let near_y0l = (py - y0).abs() <= th && px >= x0 - th / 2.0 && px <= x0 + arm;
            let near_y0r = (py - y0).abs() <= th && px >= x1 - arm && px <= x1 + th / 2.0;
            let near_x0b = (px - x0).abs() <= th && py <= y1 + th / 2.0 && py >= y1 - arm;
            let near_x1b = (px - x1).abs() <= th && py <= y1 + th / 2.0 && py >= y1 - arm;
            let near_y1l = (py - y1).abs() <= th && px >= x0 - th / 2.0 && px <= x0 + arm;
            let near_y1r = (py - y1).abs() <= th && px >= x1 - arm && px <= x1 + th / 2.0;
            if near_x0
                || near_x1
                || near_y0l
                || near_y0r
                || near_x0b
                || near_x1b
                || near_y1l
                || near_y1r
            {
                put(&mut data, x, y, white);
            }
        }
    }
    // Center dot.
    let cx = s / 2.0;
    let cy = s / 2.0;
    let cr = s * 0.075;
    for y in 0..h {
        for x in 0..w {
            let px = x as f64 + 0.5 - cx;
            let py = y as f64 + 0.5 - cy;
            if px * px + py * py <= cr * cr {
                put(&mut data, x, y, white);
            }
        }
    }
    ksni::Icon {
        width: w,
        height: h,
        data,
    }
}
