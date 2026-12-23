//! Screenshot capture backends.
//!
//! Preferred: KDE's `org.kde.KWin.ScreenShot2` (fast, no portal round-trip, raw
//! pixels over a pipe). It requires the desktop entry of this binary to declare
//! `X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2`; see
//! `waypin install-desktop`.
//!
//! Fallback: `org.freedesktop.portal.Screenshot` with `interactive=false`.

use crate::frame::Frame;
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU8, Ordering};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{Fd, OwnedValue, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    KWin,
    Portal,
}

static LAST_BACKEND: AtomicU8 = AtomicU8::new(0);

pub fn last_backend() -> Backend {
    match LAST_BACKEND.load(Ordering::Relaxed) {
        1 => Backend::KWin,
        _ => Backend::Portal,
    }
}

fn set_backend(b: Backend) {
    LAST_BACKEND.store(
        match b {
            Backend::KWin => 1,
            Backend::Portal => 2,
        },
        Ordering::Relaxed,
    );
}

/// Probe the compositor's output layout and return the workspace bounding box
/// in logical compositor coordinates: `(min_x, min_y, width, height)`.
///
/// This opens a short-lived Wayland connection and does a single roundtrip.
/// Returns `None` when Wayland is unavailable or no output reports a logical
/// size (callers should then fall back to `(0, 0, frame.width, frame.height)`).
pub fn workspace_layout() -> Option<(i32, i32, i32, i32)> {
    layout_probe::probe()
}

mod layout_probe {
    use smithay_client_toolkit::output::{OutputHandler, OutputState};
    use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
    use smithay_client_toolkit::reexports::client::protocol::wl_output;
    use smithay_client_toolkit::reexports::client::{Connection, QueueHandle};
    use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
    use smithay_client_toolkit::registry_handlers;
    use smithay_client_toolkit::{delegate_dispatch2, delegate_registry};

    struct Probe {
        registry_state: RegistryState,
        output_state: OutputState,
    }

    impl OutputHandler for Probe {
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

    delegate_registry!(Probe);
    delegate_dispatch2!(Probe);

    impl ProvidesRegistryState for Probe {
        fn registry(&mut self) -> &mut RegistryState {
            &mut self.registry_state
        }

        registry_handlers![OutputState];
    }

    pub(super) fn probe() -> Option<(i32, i32, i32, i32)> {
        let conn = Connection::connect_to_env().ok()?;
        let (globals, mut event_queue) = registry_queue_init::<Probe>(&conn).ok()?;
        let qh = event_queue.handle();
        let registry_state = RegistryState::new(&globals);
        let output_state = OutputState::new(&globals, &qh);
        let mut probe = Probe {
            registry_state,
            output_state,
        };
        event_queue.roundtrip(&mut probe).ok()?;

        let outputs: Vec<_> = probe.output_state.outputs().collect();
        let (mut min_x, mut min_y) = (i32::MAX, i32::MAX);
        let (mut max_x, mut max_y) = (i32::MIN, i32::MIN);
        for out in outputs {
            let Some(info) = probe.output_state.info(&out) else {
                continue;
            };
            let (x, y) = info.logical_position.unwrap_or(info.location);
            let size = info
                .logical_size
                .or_else(|| info.modes.iter().find(|m| m.current).map(|m| m.dimensions));
            let Some((w, h)) = size else { continue };
            if w <= 0 || h <= 0 {
                continue;
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x + w);
            max_y = max_y.max(y + h);
        }
        if min_x == i32::MAX || min_y == i32::MAX || max_x <= min_x || max_y <= min_y {
            return None;
        }
        Some((min_x, min_y, max_x - min_x, max_y - min_y))
    }
}

/// Capture the whole workspace (all outputs combined) at logical resolution.
pub fn capture_workspace() -> Result<Frame> {
    match kwin_capture_workspace() {
        Ok(f) => {
            set_backend(Backend::KWin);
            Ok(f)
        }
        Err(e) => {
            log::warn!("KWin ScreenShot2 failed ({e:#}); falling back to portal");
            match portal_screenshot() {
                Ok(f) => {
                    set_backend(Backend::Portal);
                    Ok(f)
                }
                Err(pe) => Err(anyhow!(
                    "all screenshot backends failed: KWin ScreenShot2: {e:#}; portal: {pe:#}"
                )),
            }
        }
    }
}

/// Capture using only the KWin ScreenShot2 backend (used by `waypin doctor`).
pub fn kwin_capture_workspace() -> Result<Frame> {
    let conn = Connection::session().context("connecting to session bus")?;
    let proxy = Proxy::new(
        &conn,
        "org.kde.KWin",
        "/org/kde/KWin/ScreenShot2",
        "org.kde.KWin.ScreenShot2",
    )
    .context("creating ScreenShot2 proxy")?;

    let mut fds = [0i32; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error()).context("pipe2 failed");
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);

    // Reader thread: KWin may block writing the (large) image into the pipe
    // before replying, so the read end must be drained concurrently.
    let reader = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
        use std::io::Read;
        let mut file = unsafe { std::fs::File::from_raw_fd(read_fd) };
        let mut buf = Vec::with_capacity(4600 * 1920 * 4);
        file.read_to_end(&mut buf)?;
        Ok(buf)
    });

    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("include-cursor", Value::Bool(false));
    options.insert("native-resolution", Value::Bool(false));

    let write_owned = unsafe { OwnedFd::from_raw_fd(write_fd) };
    let call_res = proxy.call_method("CaptureWorkspace", &(options, Fd::from(write_owned)));

    // zbus drops the serialized fd copy after the call; the original OwnedFd was
    // moved into the message body and is closed when the call returns, so the
    // reader sees EOF.
    let reply = call_res.context("calling ScreenShot2.CaptureWorkspace")?;
    let results: HashMap<String, OwnedValue> = reply
        .body()
        .deserialize()
        .context("decoding CaptureWorkspace results")?;

    let data = reader
        .join()
        .map_err(|_| anyhow!("pipe reader thread panicked"))?
        .context("reading screenshot pipe")?;

    let get_u32 = |k: &str| -> Option<u32> {
        results
            .get(k)
            .and_then(|v| u32::try_from(v.try_clone().ok()?).ok())
    };
    let get_str = |k: &str| -> Option<String> {
        results
            .get(k)
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
    };

    let width = get_u32("width").ok_or_else(|| anyhow!("missing width in results"))?;
    let height = get_u32("height").ok_or_else(|| anyhow!("missing height in results"))?;
    let kind = get_str("type").unwrap_or_else(|| "raw".into());
    log::debug!(
        "ScreenShot2 returned {width}x{height} type={kind} keys={:?}",
        results.keys().collect::<Vec<_>>()
    );
    if kind == "png" {
        return Frame::from_encoded(&data).context("decoding png from ScreenShot2");
    }
    let format = get_u32("format").unwrap_or(6);
    let stride = get_u32("stride").unwrap_or(width * 4);
    Frame::from_qimage(format, width, height, stride, &data)
}

/// Capture via the XDG desktop portal (non-interactive).
pub fn portal_screenshot() -> Result<Frame> {
    let conn = Connection::session().context("connecting to session bus")?;
    let proxy = Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Screenshot",
    )
    .context("creating portal Screenshot proxy")?;

    let token = format!("waypin_{}_{}", std::process::id(), now_nanos());
    let sender = conn
        .unique_name()
        .map(|n| n.to_string().trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default();
    let predicted = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

    // Subscribe to Response *before* calling Screenshot, otherwise a fast
    // non-interactive reply can race past us.
    let req_proxy = Proxy::new(
        &conn,
        "org.freedesktop.portal.Desktop",
        predicted.as_str(),
        "org.freedesktop.portal.Request",
    )
    .context("creating portal Request proxy")?;
    let signals = req_proxy
        .receive_signal("Response")
        .context("subscribing to portal Response")?;

    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("interactive", Value::Bool(false));
    let reply = proxy
        .call_method("Screenshot", &("", options))
        .context("calling portal Screenshot")?;
    let handle: zbus::zvariant::OwnedObjectPath = reply
        .body()
        .deserialize()
        .context("decoding portal request handle")?;

    let handle_str = handle.to_string();
    let signals: Box<dyn Iterator<Item = zbus::Message>> = if handle_str == predicted {
        Box::new(signals)
    } else {
        // Rare: portal chose a different path. Re-subscribe on the actual one.
        let p2 = Proxy::new(
            &conn,
            "org.freedesktop.portal.Desktop",
            handle_str.as_str(),
            "org.freedesktop.portal.Request",
        )?;
        Box::new(p2.receive_signal("Response")?)
    };

    for msg in signals {
        if msg.header().path().map(|p| p.to_string()) != Some(handle_str.clone()) {
            continue;
        }
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg
            .body()
            .deserialize()
            .context("decoding portal Response")?;
        if code != 0 {
            return Err(anyhow!(
                "portal screenshot was cancelled or failed (code {code})"
            ));
        }
        let uri = results
            .get("uri")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
            .ok_or_else(|| anyhow!("portal Response has no uri"))?;
        let path = uri_to_path(&uri)?;
        let frame = Frame::from_file(&path)?;
        // The portal writes into ~/Pictures by default; don't litter it.
        let _ = std::fs::remove_file(&path);
        return Ok(frame);
    }
    Err(anyhow!("portal Response signal stream ended unexpectedly"))
}

fn now_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn uri_to_path(uri: &str) -> Result<std::path::PathBuf> {
    let rest = uri
        .strip_prefix("file://")
        .ok_or_else(|| anyhow!("unsupported uri: {uri}"))?;
    Ok(std::path::PathBuf::from(percent_decode(rest)))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Capture the workspace and return it together with a description of the
/// virtual desktop geometry derived from the image itself.
pub fn capture_and_report() -> Result<(Frame, Backend)> {
    let f = capture_workspace()?;
    Ok((f, last_backend()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_decoding() {
        assert_eq!(
            uri_to_path("file:///home/u/Pictures/a%20b.png").unwrap(),
            std::path::PathBuf::from("/home/u/Pictures/a b.png")
        );
    }
}
