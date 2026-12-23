//! Desktop notifications via `org.freedesktop.Notifications`.

use std::collections::HashMap;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::Value;

/// Show a desktop notification. Failures are logged, never propagated, because
/// notifications are strictly best-effort.
pub fn notify(summary: &str, body: &str) {
    if let Err(e) = try_notify(summary, body) {
        log::warn!("notification failed: {e:#}");
    }
}

fn try_notify(summary: &str, body: &str) -> anyhow::Result<()> {
    let conn = Connection::session()?;
    let proxy = Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )?;
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    let actions: Vec<&str> = Vec::new();
    proxy.call_method(
        "Notify",
        &(
            "WayPin",
            0u32,
            "camera-photo-symbolic",
            summary,
            body,
            actions,
            hints,
            3500i32,
        ),
    )?;
    Ok(())
}
