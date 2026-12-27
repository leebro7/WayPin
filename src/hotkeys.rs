//! Global shortcuts via `org.freedesktop.portal.GlobalShortcuts` (v2).
//!
//! KWin's portal backend (KGlobalAccel) owns the actual key grabs. We create a
//! portal session, bind the configured shortcuts, then listen for `Activated` signals.
//! Nothing here touches KGlobalAccel's D-Bus API directly.

use crate::config::Config;
use anyhow::{Context, Result, anyhow};
use std::collections::HashMap;
use std::sync::Arc;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

pub const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";

pub struct ShortcutDef {
    pub id: &'static str,
    pub description: &'static str,
    pub preferred_trigger: &'static str,
    /// IPC command to run when activated.
    pub command: &'static str,
}

pub fn default_shortcuts(cfg: &Config) -> Vec<ShortcutDef> {
    // Leak the configured trigger strings once: the list lives for the whole
    // process lifetime anyway.
    let trig = |s: &str| -> &'static str { Box::leak(s.to_string().into_boxed_str()) };
    vec![
        ShortcutDef {
            id: "capture",
            description: "截图",
            preferred_trigger: trig(&cfg.hotkey_capture),
            command: "capture",
        },
        ShortcutDef {
            id: "pick-color",
            description: "取色",
            preferred_trigger: trig(&cfg.hotkey_pick_color),
            command: "pick-color",
        },
        ShortcutDef {
            id: "pin-clipboard",
            description: "贴图（剪贴板）",
            preferred_trigger: trig(&cfg.hotkey_pin_clipboard),
            command: "pin-clipboard",
        },
        ShortcutDef {
            id: "history",
            description: "历史记录",
            preferred_trigger: trig(&cfg.hotkey_history),
            command: "history",
        },
        ShortcutDef {
            id: "record",
            description: "录制 GIF（开始/停止）",
            preferred_trigger: trig(&cfg.hotkey_record),
            command: "record",
        },
    ]
}

pub(crate) fn sender_fragment(conn: &Connection) -> String {
    conn.unique_name()
        .map(|n| n.to_string().trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default()
}

pub(crate) fn request_path(conn: &Connection, token: &str) -> String {
    format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        sender_fragment(conn),
        token
    )
}

pub(crate) fn new_token(prefix: &str) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("waypin_{prefix}_{}_{}", std::process::id(), n)
}

/// Invoke a portal Request-based method, waiting for its `Response` signal.
/// Returns the results map, or an error when the response code is non-zero.
pub(crate) fn call_request<B>(
    conn: &Connection,
    proxy: &Proxy<'_>,
    method: &str,
    body: &B,
    token: &str,
) -> Result<HashMap<String, OwnedValue>>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let path = request_path(conn, token);
    let req = Proxy::new(
        conn,
        PORTAL_DEST,
        path.as_str(),
        "org.freedesktop.portal.Request",
    )?;
    let signals = req
        .receive_signal("Response")
        .with_context(|| format!("subscribing Response before {method}"))?;

    let reply = proxy
        .call_method(method, body)
        .with_context(|| format!("calling portal {method}"))?;
    let handle: OwnedObjectPath = reply
        .body()
        .deserialize()
        .with_context(|| format!("decoding handle from {method}"))?;

    let signals: Box<dyn Iterator<Item = zbus::Message>> = if handle.to_string() == path {
        Box::new(signals)
    } else {
        let handle_str = handle.to_string();
        let p2 = Proxy::new(
            conn,
            PORTAL_DEST,
            handle_str.as_str(),
            "org.freedesktop.portal.Request",
        )?;
        Box::new(p2.receive_signal("Response")?)
    };
    for msg in signals {
        if msg.header().path().map(|p| p.to_string()) != Some(handle.to_string()) {
            continue;
        }
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg
            .body()
            .deserialize()
            .with_context(|| format!("decoding Response from {method}"))?;
        if code != 0 {
            return Err(anyhow!("portal {method} failed with response code {code}"));
        }
        return Ok(results);
    }
    Err(anyhow!("portal {method} Response stream ended"))
}

/// Bind the shortcuts and call `on_activate(shortcut_id)` for every activation.
/// Blocks forever; run it on a dedicated thread.
pub fn run(cfg: Config, on_activate: Arc<dyn Fn(&str) + Send + Sync>) -> Result<()> {
    let conn = Connection::session().context("connecting to session bus")?;
    let proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE)
        .context("creating GlobalShortcuts proxy")?;

    let version: u32 = proxy.get_property("version").unwrap_or(1);
    log::info!("GlobalShortcuts portal version {version}");

    // 1. CreateSession
    let token = new_token("create");
    let session_token = new_token("session");
    let mut opts: HashMap<String, Value<'static>> = HashMap::new();
    opts.insert("handle_token".into(), Value::from(token.clone()));
    opts.insert(
        "session_handle_token".into(),
        Value::from(session_token.clone()),
    );
    let results = call_request(&conn, &proxy, "CreateSession", &(opts,), &token)
        .context("creating GlobalShortcuts session")?;
    let session_handle = results
        .get("session_handle")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        .unwrap_or_else(|| {
            format!(
                "/org/freedesktop/portal/desktop/session/{}/{}",
                sender_fragment(&conn),
                session_token
            )
        });
    log::info!("GlobalShortcuts session: {session_handle}");
    let session_path = ObjectPath::try_from(session_handle.clone())
        .context("invalid session handle returned by portal")?
        .into_owned();

    // 2. BindShortcuts
    let defs = default_shortcuts(&cfg);
    let shortcuts: Vec<(String, HashMap<String, Value<'static>>)> = defs
        .iter()
        .map(|d| {
            let mut props: HashMap<String, Value<'static>> = HashMap::new();
            props.insert("description".into(), Value::from(d.description.to_string()));
            props.insert(
                "preferred_trigger".into(),
                Value::from(d.preferred_trigger.to_string()),
            );
            (d.id.to_string(), props)
        })
        .collect();
    let bind_token = new_token("bind");
    let mut bind_opts: HashMap<String, Value<'static>> = HashMap::new();
    bind_opts.insert("handle_token".into(), Value::from(bind_token.clone()));
    let results = call_request(
        &conn,
        &proxy,
        "BindShortcuts",
        &(session_path.clone(), shortcuts, String::new(), bind_opts),
        &bind_token,
    );
    match &results {
        Ok(res) => {
            if let Some(v) = res.get("shortcuts") {
                log::info!("bound shortcuts: {v:?}");
            } else {
                log::info!("BindShortcuts completed");
            }
        }
        Err(e) => {
            log::warn!("BindShortcuts failed: {e:#}");
            return Err(anyhow!("BindShortcuts failed: {e:#}"));
        }
    }

    // 3. Listen for Activated
    let signals = proxy
        .receive_signal("Activated")
        .context("subscribing to Activated")?;
    log::info!("listening for global shortcut activations");
    for msg in signals {
        let body = match msg
            .body()
            .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
        {
            Ok(b) => b,
            Err(e) => {
                log::warn!("bad Activated signal: {e}");
                continue;
            }
        };
        let (_session, shortcut_id, _ts, _opts) = body;
        if let Some(def) = defs.iter().find(|d| d.id == shortcut_id) {
            log::info!("shortcut {shortcut_id} activated -> {}", def.command);
            on_activate(def.command);
        } else {
            log::debug!("unknown shortcut id {shortcut_id}");
        }
    }
    Ok(())
}

/// Spawn the portal shortcut thread; failures are logged, not fatal (CLI and
/// compositor keybindings still work).
pub fn spawn(cfg: Config, on_activate: Arc<dyn Fn(&str) + Send + Sync>) {
    std::thread::Builder::new()
        .name("waypin-hotkeys".into())
        .spawn(move || {
            if let Err(e) = run(cfg, on_activate) {
                log::warn!("global shortcuts unavailable: {e:#}");
            }
        })
        .ok();
}
