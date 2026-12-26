//! Screen recording ("标准版"): XDG Desktop Portal ScreenCast -> PipeWire
//! video stream -> ffmpeg encoder (MP4 / WebM / GIF).
//!
//! The portal owns screen selection and consent (KDE shows its own share
//! dialog and recording indicator). We only consume the PipeWire frames the
//! portal hands us over `OpenPipeWireRemote`, crop to the requested region in
//! logical workspace coordinates, throttle to the target frame rate and feed
//! raw frames to an `ffmpeg` child process over stdin.
//!
//! Recording is deliberately independent from the screenshot overlay: it is
//! started from its own global shortcut, the tray menu, or `waypin record`.

use crate::config::Config;
use crate::hotkeys::{self, PORTAL_DEST, PORTAL_PATH};
use anyhow::{Context, Result, anyhow, bail};
use pipewire as pw;
use pw::spa;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{
    ObjectPath, OwnedFd as ZOwnedFd, OwnedObjectPath, OwnedValue, Value,
};

const SCREENCAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";
const SESSION_IFACE: &str = "org.freedesktop.portal.Session";
pub const MAX_FPS: u32 = 120;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(10);

/// Set by SIGINT/SIGTERM (CLI) or `request_stop()` (daemon/tray).
static STOP: AtomicBool = AtomicBool::new(false);
/// True while a recording session owns the recorder (portal dialog included).
static RECORDING: AtomicBool = AtomicBool::new(false);
/// 0 = portal/negotiation, 1 = capturing, 2 = finalizing.
static PHASE: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordFormat {
    Mp4,
    WebM,
    Gif,
}

impl RecordFormat {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "mp4" | "m4v" | "mov" => Some(Self::Mp4),
            "webm" => Some(Self::WebM),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::parse(ext)
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::WebM => "webm",
            Self::Gif => "gif",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4 (H.264)",
            Self::WebM => "WebM (VP9)",
            Self::Gif => "GIF",
        }
    }

    pub fn from_config(s: &str) -> Self {
        Self::parse(s).unwrap_or(Self::Mp4)
    }
}

#[derive(Clone, Debug)]
pub struct RecordOptions {
    pub output: PathBuf,
    pub format: RecordFormat,
    pub fps: u32,
    pub duration: Option<f64>,
    /// Region in logical workspace coordinates `(x, y, w, h)`.
    pub region: Option<(i32, i32, i32, i32)>,
    /// Embed the cursor in the stream (portal cursor_mode=2) when true.
    pub cursor: bool,
}

impl RecordOptions {
    pub fn new(output: PathBuf, format: RecordFormat) -> Self {
        Self {
            output,
            format,
            fps: 30,
            duration: None,
            region: None,
            cursor: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecordSummary {
    pub output: PathBuf,
    pub format: RecordFormat,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u64,
    pub dropped: u64,
    pub elapsed: f64,
}

/// Is a recording currently owned (including while the portal dialog is open)?
pub fn is_recording() -> bool {
    RECORDING.load(Ordering::SeqCst)
}

pub fn stop_requested() -> bool {
    STOP.load(Ordering::SeqCst)
}

/// Portal session currently being negotiated (the blocking `Start` call),
/// kept so a stop request can close it and dismiss the screen-share dialog.
static PENDING_SESSION: Mutex<Option<(Connection, String)>> = Mutex::new(None);

struct PendingSessionGuard;

impl Drop for PendingSessionGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = PENDING_SESSION.lock() {
            *slot = None;
        }
    }
}

fn take_pending_session() -> Option<(Connection, String)> {
    PENDING_SESSION.lock().ok().and_then(|mut slot| slot.take())
}

fn close_session(conn: &Connection, path: &str) {
    if let Ok(proxy) = Proxy::new(conn, PORTAL_DEST, path, SESSION_IFACE) {
        if let Err(e) = proxy.call_method("Close", &()) {
            log::debug!("record: Session.Close failed: {e}");
        }
    }
}

/// Ask the active recording to finish gracefully (daemon/tray/CLI `--stop`).
/// While the portal share dialog is still open (phase 0) this also closes the
/// portal session, which cancels the dialog right away.
pub fn request_stop() {
    STOP.store(true, Ordering::SeqCst);
    if PHASE.load(Ordering::SeqCst) == 0 {
        if let Some((conn, path)) = take_pending_session() {
            let _ = std::thread::Builder::new()
                .name("waypin-record-cancel".into())
                .spawn(move || close_session(&conn, &path));
        }
    }
}

/// 0 while negotiating with the portal, 1 while capturing, 2 while finalizing.
#[allow(dead_code)]
pub fn phase() -> u8 {
    PHASE.load(Ordering::SeqCst)
}

#[allow(dead_code)]
extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// PID file shared between `waypin record` and `waypin record --stop`.
pub fn record_pid_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join(format!(
        "waypin-record-{}.pid",
        unsafe { libc::geteuid() }
    ))
}

/// Install SIGINT/SIGTERM handlers that ask the capture loop to stop and let
/// ffmpeg finalize the output file. Used by the standalone CLI recorder.
pub fn install_signal_handlers() {
    // While blocked inside the portal consent dialog (phase 0) there is no
    // PipeWire loop to check STOP, so a small watcher exits the CLI process
    // directly on Ctrl+C / SIGTERM / `waypin record --stop`.
    let _ = std::thread::Builder::new()
        .name("waypin-record-signal".into())
        .spawn(|| {
            loop {
                std::thread::sleep(Duration::from_millis(80));
                if STOP.load(Ordering::SeqCst) && PHASE.load(Ordering::SeqCst) == 0 {
                    // Close the portal session so the pending Start request
                    // returns and KDE's share dialog goes away before exiting.
                    if let Some((conn, path)) = take_pending_session() {
                        close_session(&conn, &path);
                    }
                    let _ = fs::remove_file(record_pid_path());
                    std::process::exit(130);
                }
            }
        });
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_stop_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            handle_stop_signal as *const () as libc::sighandler_t,
        );
    }
}

/// Parse `X,Y,W,H` logical workspace coordinates for `--region`.
pub fn parse_region(s: &str) -> Result<(i32, i32, i32, i32)> {
    let parts: Vec<&str> = s.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        bail!("--region 格式为 X,Y,W,H（例如 100,100,1280,720），收到: {s}");
    }
    let nums: Vec<i32> = parts
        .iter()
        .map(|p| {
            p.parse::<i32>()
                .with_context(|| format!("--region 里有无效整数: {p}"))
        })
        .collect::<Result<_>>()?;
    if nums[2] <= 0 || nums[3] <= 0 {
        bail!("--region 的宽和高必须大于 0，收到: {s}");
    }
    Ok((nums[0], nums[1], nums[2], nums[3]))
}

/// Claim the single global recorder slot.
fn try_begin() -> bool {
    if RECORDING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return false;
    }
    STOP.store(false, Ordering::SeqCst);
    PHASE.store(0, Ordering::SeqCst);
    crate::tray::refresh();
    true
}

struct ActiveGuard;

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        PHASE.store(2, Ordering::SeqCst);
        RECORDING.store(false, Ordering::SeqCst);
        crate::tray::refresh();
    }
}

/// Run a recording in the calling thread (standalone CLI). Resets the stop
/// flag on entry, so a fresh invocation always starts recording.
pub fn record_blocking(opts: &RecordOptions) -> Result<RecordSummary> {
    if !try_begin() {
        bail!("已有录制正在进行");
    }
    let _guard = ActiveGuard;
    record_impl(opts)
}

/// Start a recording on a background thread (daemon: global shortcut / tray).
/// The caller gets an error immediately when a recording is already active.
pub fn spawn_daemon_recording(cfg: &Config, opts: RecordOptions) -> Result<()> {
    if !try_begin() {
        bail!("已有录制正在进行（按录制快捷键或托盘「停止录制」结束当前录制）");
    }
    let notify = cfg.notifications;
    let output = opts.output.clone();
    let spawned = std::thread::Builder::new()
        .name("waypin-record".into())
        .spawn(move || {
            let _guard = ActiveGuard;
            if notify {
                crate::notify::notify(
                    "录制屏幕",
                    "录制已开始；首次使用请在屏幕共享弹窗中选择要录制的屏幕并允许共享，之后会自动恢复。再按录制快捷键或托盘「停止录制」结束。",
                );
            }
            match record_impl(&opts) {
                Ok(sum) => {
                    log::info!(
                        "recording saved: {} ({}x{}, {} fps, {} frames, {:.2}s, {} dropped)",
                        sum.output.display(),
                        sum.width,
                        sum.height,
                        sum.fps,
                        sum.frames,
                        sum.elapsed,
                        sum.dropped
                    );
                    if notify {
                        crate::notify::notify(
                            "录制完成",
                            &format!(
                                "{}\n{}×{} · {} fps · {:.1} 秒 · {} 帧",
                                sum.output.display(),
                                sum.width,
                                sum.height,
                                sum.fps,
                                sum.elapsed,
                                sum.frames
                            ),
                        );
                    }
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    log::info!("recording cancelled: {msg}");
                    if notify {
                        if msg.contains("录制已取消") {
                            crate::notify::notify("录制已取消", "已取消屏幕录制");
                        } else {
                            log::warn!("recording failed: {msg}");
                            crate::notify::notify("录制失败", &msg);
                        }
                    } else if !msg.contains("录制已取消") {
                        log::warn!("recording failed: {msg}");
                    }
                }
            }
        });
    match spawned {
        Ok(_) => {
            log::info!("recording started -> {}", output.display());
            Ok(())
        }
        Err(e) => {
            RECORDING.store(false, Ordering::SeqCst);
            crate::tray::refresh();
            Err(anyhow!("启动录制线程失败: {e}"))
        }
    }
}

fn record_impl(opts: &RecordOptions) -> Result<RecordSummary> {
    if opts.fps == 0 || opts.fps > MAX_FPS {
        bail!("帧率需在 1–{MAX_FPS} 之间，收到 {}", opts.fps);
    }
    if let Some(d) = opts.duration {
        if !(d.is_finite() && d > 0.0) {
            bail!("录制时长必须大于 0 秒");
        }
    }
    if let Some(parent) = opts.output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("创建输出目录 {}", parent.display()))?;
        }
    }
    // Probe ffmpeg / pick an encoder before asking the user for consent.
    let codec = pick_codec(opts.format)?;
    log::info!(
        "record: requesting ScreenCast session (format={}, fps={}, output={})",
        opts.format.label(),
        opts.fps,
        opts.output.display()
    );
    let opened = open_screencast(opts);
    if stop_requested() {
        // Closing the pending session cancels Start with response code 1;
        // report that as a user cancellation rather than a portal failure.
        drop(opened);
        bail!("录制已取消");
    }
    let (session, meta, fd) = opened?;
    let result = capture_pipewire(fd, &meta, opts, codec);
    drop(session);
    let stats = result?;
    Ok(RecordSummary {
        output: opts.output.clone(),
        format: opts.format,
        width: stats.width,
        height: stats.height,
        fps: opts.fps,
        frames: stats.frames,
        dropped: stats.dropped,
        elapsed: stats.elapsed,
    })
}

// ---------------------------------------------------------------------------
// Portal ScreenCast
// ---------------------------------------------------------------------------

struct ScreenCastSession {
    conn: Connection,
    path: OwnedObjectPath,
}

impl ScreenCastSession {
    fn close(&self) {
        close_session(&self.conn, self.path.as_str());
    }
}

impl Drop for ScreenCastSession {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Clone, Debug)]
struct StreamMeta {
    node_id: u32,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
}

fn parse_pair(v: &OwnedValue) -> Option<(i32, i32)> {
    if let Ok(pair) = <(i32, i32)>::try_from(v.try_clone().ok()?) {
        return Some(pair);
    }
    if let Ok(pair) = <(u32, u32)>::try_from(v.try_clone().ok()?) {
        return Some((pair.0 as i32, pair.1 as i32));
    }
    None
}

/// Derive the XDG portal app id the same way xdg-desktop-portal does for
/// host apps: from the systemd user-unit cgroup (`app-<id>.scope|service`).
/// Restore tokens are bound to that app id by the portal, so keeping one token
/// per app id lets both the daemon (`waypin`) and CLI runs from different
/// terminals remember their own screen selection independently.
fn current_app_id() -> String {
    fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|cg| app_id_from_cgroup(&cg))
        .unwrap_or_else(|| "default".into())
}

fn app_id_from_cgroup(cg: &str) -> Option<String> {
    for line in cg.lines() {
        let Some((_, path)) = line.rsplit_once(':') else {
            continue;
        };
        for seg in path.split('/').rev() {
            let Some(rest) = seg.strip_prefix("app-") else {
                continue;
            };
            let id = if let Some(s) = rest.strip_suffix(".service") {
                s
            } else if let Some(s) = rest.strip_suffix(".scope") {
                // `app-<id>-<pid>.scope` -> strip the numeric pid suffix.
                match s.rsplit_once('-') {
                    Some((base, pid))
                        if !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()) =>
                    {
                        base
                    }
                    _ => s,
                }
            } else {
                continue;
            };
            if !id.is_empty() {
                let safe: String = id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                if !safe.is_empty() {
                    return Some(safe);
                }
            }
        }
    }
    None
}

fn restore_token_path() -> PathBuf {
    crate::config::data_dir()
        .join("screencast")
        .join(format!("{}.token", current_app_id()))
}

fn load_restore_token() -> Option<String> {
    let text = fs::read_to_string(restore_token_path()).ok()?;
    let token = text.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

fn save_restore_token(token: Option<&str>) {
    let path = restore_token_path();
    match token {
        Some(t) if !t.is_empty() => {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let tmp = path.with_extension("tmp");
            if let Err(e) = fs::write(&tmp, t).and_then(|_| fs::rename(&tmp, &path)) {
                log::warn!("record: cannot save restore token: {e}");
            }
        }
        _ => {
            let _ = fs::remove_file(&path);
        }
    }
}

fn open_screencast(opts: &RecordOptions) -> Result<(ScreenCastSession, StreamMeta, OwnedFd)> {
    let conn = Connection::session().context("连接会话 D-Bus 失败")?;
    let proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, SCREENCAST_IFACE)
        .context("创建 ScreenCast portal 代理失败")?;
    let version: u32 = proxy.get_property("version").unwrap_or(1);
    log::debug!("ScreenCast portal version {version}");

    // 1. CreateSession
    let token = hotkeys::new_token("rec_create");
    let session_token = hotkeys::new_token("rec_session");
    let mut options: HashMap<String, Value<'static>> = HashMap::new();
    options.insert("handle_token".into(), Value::from(token.clone()));
    options.insert(
        "session_handle_token".into(),
        Value::from(session_token.clone()),
    );
    log::debug!("record: CreateSession request path={}", hotkeys::request_path(&conn, &token));
    let results = hotkeys::call_request(&conn, &proxy, "CreateSession", &(options,), &token)
        .context("创建 ScreenCast 会话失败")?;
    log::debug!("record: CreateSession done: {results:?}");
    let session_handle = results
        .get("session_handle")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
        .unwrap_or_else(|| {
            format!(
                "/org/freedesktop/portal/desktop/session/{}/{}",
                hotkeys::sender_fragment(&conn),
                session_token
            )
        });
    let session_path = ObjectPath::try_from(session_handle.clone())
        .with_context(|| format!("portal 返回无效会话路径: {session_handle}"))?
        .into_owned();
    let session = ScreenCastSession {
        conn: conn.clone(),
        path: session_path.into(),
    };

    // 2. SelectSources: monitors only, single stream, cursor embedded/hidden.
    let token = hotkeys::new_token("rec_select");
    let mut select: HashMap<String, Value<'static>> = HashMap::new();
    select.insert("handle_token".into(), Value::from(token.clone()));
    select.insert("types".into(), Value::U32(1)); // MONITOR
    select.insert("multiple".into(), Value::Bool(false));
    select.insert(
        "cursor_mode".into(),
        Value::U32(if opts.cursor { 2 } else { 1 }),
    );
    // Ask KDE to remember the screen selection so later recordings can skip
    // the consent dialog via a single-use restore token.
    select.insert("persist_mode".into(), Value::U32(2));
    let saved_token = load_restore_token();
    if let Some(tok) = &saved_token {
        select.insert("restore_token".into(), Value::from(tok.clone()));
        log::debug!("record: requesting ScreenCast restore from saved token");
    }
    log::debug!("record: SelectSources session={}", session.path.as_str());
    hotkeys::call_request(
        &conn,
        &proxy,
        "SelectSources",
        &(session.path.clone(), select),
        &token,
    )
    .context("配置 ScreenCast 录屏源失败")?;
    log::debug!("record: SelectSources done");

    // 3. Start (KDE shows its share-screen dialog here).
    let token = hotkeys::new_token("rec_start");
    let mut start: HashMap<String, Value<'static>> = HashMap::new();
    start.insert("handle_token".into(), Value::from(token.clone()));
    log::debug!("record: Start requesting (KDE may show its screen-share dialog)");
    // Only expose the session for cancellation while Start is pending; closing
    // it concurrently with OpenPipeWireRemote can wedge the portal backend.
    let results = {
        let _pending = PendingSessionGuard;
        if let Ok(mut slot) = PENDING_SESSION.lock() {
            *slot = Some((conn.clone(), session.path.as_str().to_string()));
        }
        hotkeys::call_request(
            &conn,
            &proxy,
            "Start",
            &(session.path.clone(), String::new(), start),
            &token,
        )
        .map_err(|e| anyhow!("启动屏幕录制失败（若取消了共享弹窗，请重新录制）: {e}"))?
    };
    log::debug!("record: Start done: {results:?}");
    match results
        .get("restore_token")
        .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
    {
        Some(tok) => {
            log::debug!("record: got new restore token");
            save_restore_token(Some(&tok));
        }
        None => {
            if saved_token.is_some() {
                log::debug!("record: portal returned no restore token; clearing old token");
                save_restore_token(None);
            }
        }
    }

    let streams_val = results
        .get("streams")
        .ok_or_else(|| anyhow!("portal Start 结果里没有 streams"))?;
    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = streams_val
        .try_clone()
        .context("克隆 portal streams")?
        .try_into()
        .context("解析 portal streams 失败")?;
    let (node_id, props) = streams
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("portal 没有返回可用的录屏流"))?;
    let position = props.get("position").and_then(parse_pair);
    let size = props.get("size").and_then(parse_pair);
    log::info!("ScreenCast stream node={node_id} position={position:?} size={size:?}");

    // 4. OpenPipeWireRemote: returns the fd used to connect a pw_core.
    let remote_opts: HashMap<String, Value<'static>> = HashMap::new();
    let reply = proxy
        .call_method(
            "OpenPipeWireRemote",
            &(session.path.clone(), remote_opts),
        )
        .context("调用 OpenPipeWireRemote 失败")?;
    let zfd: ZOwnedFd = reply
        .body()
        .deserialize()
        .context("解析 PipeWire 远程 fd 失败")?;
    let fd: OwnedFd = zfd.into();
    Ok((
        session,
        StreamMeta {
            node_id,
            position,
            size,
        },
        fd,
    ))
}

// ---------------------------------------------------------------------------
// PipeWire consumer
// ---------------------------------------------------------------------------

/// One-line ffmpeg/encoder availability summary for `waypin doctor`.
pub fn ffmpeg_report() -> String {
    let Ok(version) = Command::new("ffmpeg").arg("-version").output() else {
        return "未安装 ffmpeg（录屏需要：sudo apt install ffmpeg）".into();
    };
    if !version.status.success() {
        return "ffmpeg 无法运行".into();
    }
    let first = String::from_utf8_lossy(&version.stdout)
        .lines()
        .next()
        .unwrap_or("ffmpeg")
        .to_string();
    let encoders = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let has = |name: &str| encoders.split_whitespace().any(|t| t == name);
    let mp4 = if has("libx264") {
        "libx264"
    } else if has("mpeg4") {
        "mpeg4"
    } else {
        "缺失"
    };
    let webm = if has("libvpx-vp9") {
        "libvpx-vp9"
    } else if has("libvpx") {
        "libvpx"
    } else {
        "缺失"
    };
    let gif = if has("gif") { "gif" } else { "缺失" };
    format!("{first}（MP4={mp4}，WebM={webm}，GIF={gif}）")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    X264,
    Mpeg4,
    Vp9,
    Vp8,
    Gif,
}

fn pick_codec(format: RecordFormat) -> Result<Codec> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| anyhow!("未找到 ffmpeg，请先安装（例如 sudo apt install ffmpeg）: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let has = |name: &str| text.split_whitespace().any(|t| t == name);
    match format {
        RecordFormat::Mp4 => {
            if has("libx264") {
                Ok(Codec::X264)
            } else if has("mpeg4") {
                Ok(Codec::Mpeg4)
            } else {
                bail!("ffmpeg 缺少 MP4 视频编码器（需要 libx264 或 mpeg4）")
            }
        }
        RecordFormat::WebM => {
            if has("libvpx-vp9") {
                Ok(Codec::Vp9)
            } else if has("libvpx") {
                Ok(Codec::Vp8)
            } else {
                bail!("ffmpeg 缺少 WebM 视频编码器（需要 libvpx-vp9 或 libvpx）")
            }
        }
        RecordFormat::Gif => Ok(Codec::Gif),
    }
}

#[derive(Clone, Copy, Debug)]
struct CropRect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

fn pix_fmt(format: spa::param::video::VideoFormat) -> Option<&'static str> {
    use spa::param::video::VideoFormat as VF;
    if format == VF::BGRx {
        Some("bgr0")
    } else if format == VF::BGRA {
        Some("bgra")
    } else if format == VF::RGBx {
        Some("rgb0")
    } else if format == VF::RGBA {
        Some("rgba")
    } else {
        None
    }
}

/// Map a logical workspace region onto frame pixels. `position` / `size` are
/// the stream's logical origin and logical size reported by the portal.
fn compute_crop(
    frame_w: u32,
    frame_h: u32,
    region: Option<(i32, i32, i32, i32)>,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
) -> Result<CropRect> {
    if frame_w == 0 || frame_h == 0 {
        bail!("PipeWire 流尺寸无效: {frame_w}x{frame_h}");
    }
    let Some((rx, ry, rw, rh)) = region else {
        return Ok(CropRect {
            x: 0,
            y: 0,
            w: frame_w,
            h: frame_h,
        });
    };
    // KDE omits `position` for workspace-wide (virtual) streams; their origin
    // is the workspace origin (0, 0).
    let (px, py) = position.unwrap_or((0, 0));
    let (sw, sh) = size.ok_or_else(|| {
        anyhow!("门户未提供所选屏幕的逻辑尺寸，无法按 --region 裁剪；请去掉 --region 录制整屏")
    })?;
    if sw <= 0 || sh <= 0 {
        bail!("门户返回的屏幕尺寸无效: {sw}x{sh}");
    }
    let rx0 = rx as i64;
    let ry0 = ry as i64;
    let rx1 = rx0 + rw as i64;
    let ry1 = ry0 + rh as i64;
    let px0 = px as i64;
    let py0 = py as i64;
    let px1 = px0 + sw as i64;
    let py1 = py0 + sh as i64;
    let ix0 = rx0.max(px0);
    let iy0 = ry0.max(py0);
    let ix1 = rx1.min(px1);
    let iy1 = ry1.min(py1);
    if ix1 <= ix0 || iy1 <= iy0 {
        bail!(
            "--region ({rx},{ry},{rw},{rh}) 不在所选屏幕区域内（屏幕位置 ({px},{py})，逻辑尺寸 {sw}x{sh}）"
        );
    }
    if (ix0, iy0, ix1, iy1) != (rx0, ry0, rx1, ry1) {
        log::warn!(
            "--region 超出所选屏幕区域，已裁剪为 ({ix0},{iy0}) {}x{}",
            ix1 - ix0,
            iy1 - iy0
        );
    }
    let sx = frame_w as f64 / sw as f64;
    let sy = frame_h as f64 / sh as f64;
    let max_x = frame_w.saturating_sub(1) as f64;
    let max_y = frame_h.saturating_sub(1) as f64;
    let fx0 = (((ix0 - px0) as f64) * sx).floor().clamp(0.0, max_x) as u32;
    let fy0 = (((iy0 - py0) as f64) * sy).floor().clamp(0.0, max_y) as u32;
    let fx1 = (((ix1 - px0) as f64) * sx)
        .ceil()
        .clamp((fx0 + 1) as f64, frame_w as f64) as u32;
    let fy1 = (((iy1 - py0) as f64) * sy)
        .ceil()
        .clamp((fy0 + 1) as f64, frame_h as f64) as u32;
    Ok(CropRect {
        x: fx0,
        y: fy0,
        w: (fx1 - fx0).max(1),
        h: (fy1 - fy0).max(1),
    })
}

struct Encoder {
    child: Child,
    stdin: Option<ChildStdin>,
    out_w: u32,
    out_h: u32,
    frames: u64,
}

impl Encoder {
    fn spawn(opts: &RecordOptions, codec: Codec, pix: &str, crop: CropRect) -> Result<Self> {
        let mut args: Vec<String> = vec![
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-y".into(),
            "-f".into(),
            "rawvideo".into(),
            "-pixel_format".into(),
            pix.into(),
            "-video_size".into(),
            format!("{}x{}", crop.w, crop.h),
            "-framerate".into(),
            opts.fps.to_string(),
            "-i".into(),
            "-".into(),
            "-an".into(),
        ];
        let (out_w, out_h) = match opts.format {
            RecordFormat::Gif => (crop.w, crop.h),
            _ => (crop.w + (crop.w & 1), crop.h + (crop.h & 1)),
        };
        let pad = |args: &mut Vec<String>| {
            if crop.w % 2 == 1 || crop.h % 2 == 1 {
                args.extend([
                    "-vf".into(),
                    "pad=ceil(iw/2)*2:ceil(ih/2)*2".into(),
                ]);
            }
        };
        match (opts.format, codec) {
            (RecordFormat::Mp4, Codec::X264) => {
                args.extend([
                    "-c:v".into(),
                    "libx264".into(),
                    "-preset".into(),
                    "veryfast".into(),
                    "-crf".into(),
                    "20".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]);
                pad(&mut args);
                args.extend(["-movflags".into(), "+faststart".into()]);
            }
            (RecordFormat::Mp4, _) => {
                args.extend([
                    "-c:v".into(),
                    "mpeg4".into(),
                    "-q:v".into(),
                    "4".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]);
                pad(&mut args);
                args.extend(["-movflags".into(), "+faststart".into()]);
            }
            (RecordFormat::WebM, Codec::Vp9) => {
                args.extend([
                    "-c:v".into(),
                    "libvpx-vp9".into(),
                    "-b:v".into(),
                    "0".into(),
                    "-crf".into(),
                    "32".into(),
                    "-deadline".into(),
                    "good".into(),
                    "-cpu-used".into(),
                    "4".into(),
                    "-row-mt".into(),
                    "1".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]);
                pad(&mut args);
            }
            (RecordFormat::WebM, _) => {
                args.extend([
                    "-c:v".into(),
                    "libvpx".into(),
                    "-b:v".into(),
                    "2M".into(),
                    "-crf".into(),
                    "30".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]);
                pad(&mut args);
            }
            (RecordFormat::Gif, _) => {
                args.extend([
                    "-vf".into(),
                    "split[s0][s1];[s0]palettegen=max_colors=256:stats_mode=diff[p];[s1][p]paletteuse=dither=sierra2_4a".into(),
                    "-loop".into(),
                    "0".into(),
                ]);
            }
        }
        args.push(opts.output.to_string_lossy().into_owned());
        log::debug!("ffmpeg {}", args.join(" "));
        let mut child = Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("启动 ffmpeg 失败（请确认已安装 ffmpeg）")?;
        let stdin = child.stdin.take();
        Ok(Self {
            child,
            stdin,
            out_w,
            out_h,
            frames: 0,
        })
    }

    fn write_frame(&mut self, data: &[u8]) -> std::io::Result<()> {
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "ffmpeg stdin closed",
            ));
        };
        stdin.write_all(data)?;
        self.frames += 1;
        Ok(())
    }

    /// Close stdin and wait for ffmpeg to finish muxing the file.
    fn finish(mut self) -> Result<()> {
        drop(self.stdin.take());
        let out = self
            .child
            .wait_with_output()
            .context("等待 ffmpeg 结束失败")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            if err.is_empty() {
                bail!("ffmpeg 异常退出: {}", out.status);
            }
            bail!("ffmpeg 编码失败: {err}");
        }
        Ok(())
    }
}

struct Shared {
    opts: RecordOptions,
    codec: Codec,
    meta: StreamMeta,
    width: u32,
    height: u32,
    format: Option<spa::param::video::VideoFormat>,
    crop: Option<CropRect>,
    encoder: Option<Encoder>,
    /// Latest cropped frame; repeated at the target rate when the compositor
    /// only delivers frames on damage (KDE does).
    frame_buf: Vec<u8>,
    /// A fresh frame arrived since the last emit.
    pending: bool,
    started: Option<Instant>,
    next_emit: Option<Instant>,
    target_frames: Option<u64>,
    connect_started: Instant,
    seen: u64,
    written: u64,
    dropped: u64,
    error: Option<String>,
}

impl Shared {
    fn prepare(&mut self) -> Result<()> {
        let fmt = self
            .format
            .ok_or_else(|| anyhow!("PipeWire 尚未协商出视频格式"))?;
        let pix = pix_fmt(fmt).ok_or_else(|| {
            anyhow!(
                "PipeWire 协商出了不支持的像素格式 {:?}（支持 BGRx/BGRA/RGBx/RGBA）",
                fmt
            )
        })?;
        let crop = compute_crop(
            self.width,
            self.height,
            self.opts.region,
            self.meta.position,
            self.meta.size,
        )?;
        let enc = Encoder::spawn(&self.opts, self.codec, pix, crop)?;
        log::info!(
            "record: capturing {}x{} crop from {}x{} ({:?}) @ {} fps -> {}",
            crop.w,
            crop.h,
            self.width,
            self.height,
            fmt,
            self.opts.fps,
            self.opts.output.display()
        );
        self.crop = Some(crop);
        self.frame_buf
            .resize((crop.w as usize) * (crop.h as usize) * 4, 0);
        self.encoder = Some(enc);
        Ok(())
    }
}

struct CaptureStats {
    width: u32,
    height: u32,
    frames: u64,
    dropped: u64,
    elapsed: f64,
}

/// Copy the cropped image rows out of a raw frame buffer (4 bytes/pixel).
fn copy_crop_rows(
    src: &[u8],
    stride: usize,
    negative_stride: bool,
    frame_h: u32,
    crop: CropRect,
    out: &mut [u8],
) -> std::result::Result<(), String> {
    let row_bytes = crop.w as usize * 4;
    if out.len() < row_bytes * crop.h as usize {
        return Err("输出帧缓冲过小".into());
    }
    for r in 0..crop.h {
        let y = crop.y + r;
        let src_y = if negative_stride {
            frame_h.checked_sub(1 + y)
                .ok_or_else(|| "负行跨度超出画面高度".to_string())?
        } else {
            y
        };
        let start = src_y as usize * stride + crop.x as usize * 4;
        let end = start
            .checked_add(row_bytes)
            .ok_or_else(|| "行偏移溢出".to_string())?;
        if end > src.len() {
            return Err(format!(
                "帧缓冲不足（需要 {end} 字节，实际 {} 字节）",
                src.len()
            ));
        }
        let dst = r as usize * row_bytes;
        out[dst..dst + row_bytes].copy_from_slice(&src[start..end]);
    }
    Ok(())
}

/// Run `f` on the chunk bytes of a MemFd buffer, mmapping only the needed
/// page range and unmapping immediately after the copy.
fn with_memfd_slice<F>(fd: i32, offset: usize, size: usize, f: F) -> std::result::Result<(), String>
where
    F: FnOnce(&[u8]) -> std::result::Result<(), String>,
{
    if fd < 0 || size == 0 {
        return Err("无效的 MemFd 缓冲区".into());
    }
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let map_off = (offset / page) * page;
    let map_len = size
        .checked_add(offset - map_off)
        .ok_or_else(|| "映射长度溢出".to_string())?;
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            map_len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            map_off as libc::off_t,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(format!("mmap 失败: {}", std::io::Error::last_os_error()));
    }
    let res = {
        let slice =
            unsafe { std::slice::from_raw_parts((ptr as *const u8).add(offset - map_off), size) };
        f(slice)
    };
    unsafe {
        libc::munmap(ptr, map_len);
    }
    res
}

fn capture_pipewire(
    fd: OwnedFd,
    meta: &StreamMeta,
    opts: &RecordOptions,
    codec: Codec,
) -> Result<CaptureStats> {
    log::debug!("record: connecting PipeWire fd={} node={}", fd.as_raw_fd(), meta.node_id);
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)
        .map_err(|e| anyhow!("创建 PipeWire 主循环失败: {e}"))?;
    let context = pw::context::ContextRc::new(&mainloop, None)
        .map_err(|e| anyhow!("创建 PipeWire 上下文失败: {e}"))?;
    let core = context
        .connect_fd_rc(fd, None)
        .map_err(|e| anyhow!("通过 portal fd 连接 PipeWire 失败: {e}"))?;

    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
        "media.name" => "waypin-record",
    };
    let stream = pw::stream::StreamBox::new(&core, "waypin-record", props)
        .map_err(|e| anyhow!("创建 PipeWire 采样流失败: {e}"))?;

    let shared = Rc::new(RefCell::new(Shared {
        opts: opts.clone(),
        codec,
        meta: meta.clone(),
        width: 0,
        height: 0,
        format: None,
        crop: None,
        encoder: None,
        frame_buf: Vec::new(),
        pending: false,
        started: None,
        next_emit: None,
        target_frames: None,
        connect_started: Instant::now(),
        seen: 0,
        written: 0,
        dropped: 0,
        error: None,
    }));

    let param_shared = shared.clone();
    let process_shared = shared.clone();
    let process_loop = mainloop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed(|_, _, old, new| {
            log::debug!("record: PipeWire stream state {old:?} -> {new:?}");
        })
        .param_changed(move |_stream, _ud, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            match spa::param::format_utils::parse_format(param) {
                Ok((mt, st))
                    if mt == spa::param::format::MediaType::Video
                        && st == spa::param::format::MediaSubtype::Raw => {}
                _ => return,
            }
            let mut info = spa::param::video::VideoInfoRaw::default();
            if let Err(e) = info.parse(param) {
                log::warn!("record: failed to parse negotiated video format: {e:?}");
                return;
            }
            let fmt = info.format();
            let sz = info.size();
            log::info!(
                "record: negotiated {:?} {}x{}",
                fmt,
                sz.width,
                sz.height
            );
            let mut s = param_shared.borrow_mut();
            s.format = Some(fmt);
            s.width = sz.width;
            s.height = sz.height;
        })
        .process(move |stream, _ud| {
            if STOP.load(Ordering::SeqCst) {
                return;
            }
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let mut s = process_shared.borrow_mut();
            if s.error.is_some() {
                return;
            }
            s.seen += 1;
            if s.encoder.is_none() {
                if let Err(e) = s.prepare() {
                    s.error = Some(format!("{e:#}"));
                    drop(s);
                    process_loop.quit();
                    return;
                }
            }
            let frame_h = s.height;
            let frame_w = s.width;
            let crop = match s.crop {
                Some(c) => c,
                None => return,
            };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let chunk_offset = data.chunk().offset() as usize;
            let chunk_size = data.chunk().size() as usize;
            let chunk_stride = data.chunk().stride();
            if chunk_size == 0 {
                return;
            }
            let stride = if chunk_stride == 0 {
                frame_w as usize * 4
            } else {
                chunk_stride.unsigned_abs() as usize
            };
            if stride < crop.w as usize * 4 {
                s.dropped += 1;
                return;
            }
            let data_type = data.type_();
            let copy_res = {
                let out = &mut s.frame_buf;
                if data_type == spa::buffer::DataType::MemFd {
                    with_memfd_slice(data.fd(), chunk_offset, chunk_size, |src| {
                        copy_crop_rows(
                            src,
                            stride,
                            chunk_stride < 0,
                            frame_h,
                            crop,
                            out,
                        )
                    })
                } else if let Some(mapped) = data.data() {
                    let end = chunk_offset.saturating_add(chunk_size);
                    if end > mapped.len() {
                        Err("MemPtr 缓冲区越界".to_string())
                    } else {
                        copy_crop_rows(
                            &mapped[chunk_offset..end],
                            stride,
                            chunk_stride < 0,
                            frame_h,
                            crop,
                            out,
                        )
                    }
                } else {
                    Err(format!("不支持的 PipeWire 缓冲类型 {:?}", data_type))
                }
            };
            if let Err(e) = copy_res {
                s.dropped += 1;
                if s.dropped == 1 || s.dropped.is_multiple_of(120) {
                    log::warn!("record: skipped frame: {e}");
                }
                return;
            }

            // A newer frame supersedes one that has not been emitted yet.
            if s.pending {
                s.dropped += 1;
            }
            s.pending = true;
            if s.started.is_none() {
                let now = Instant::now();
                s.started = Some(now);
                s.next_emit = Some(now);
                s.target_frames = s.opts.duration.map(|d| {
                    ((d * s.opts.fps as f64).round() as u64).max(1)
                });
            }
        })
        .register()
        .map_err(|e| anyhow!("注册 PipeWire 流回调失败: {e}"))?;

    // Offer raw video formats KWin can produce; prefer packed BGRx.
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRA,
            spa::param::video::VideoFormat::RGBx,
            spa::param::video::VideoFormat::RGBA
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 1920,
                height: 1080
            },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: 16384,
                height: 16384
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction {
                num: opts.fps,
                denom: 1
            },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction {
                num: 1000,
                denom: 1
            }
        ),
    );
    let values: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| anyhow!("序列化 PipeWire 格式参数失败: {e:?}"))?
    .0
    .into_inner();
    let pod = spa::pod::Pod::from_bytes(&values)
        .ok_or_else(|| anyhow!("生成 PipeWire 格式参数失败"))?;
    let mut params = [pod];
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(meta.node_id),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| anyhow!("连接 PipeWire 录屏流失败: {e}"))?;

    let timer_shared = shared.clone();
    let timer_loop = mainloop.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        let mut s = timer_shared.borrow_mut();
        if s.error.is_some() || STOP.load(Ordering::SeqCst) {
            drop(s);
            timer_loop.quit();
            return;
        }
        let Some(mut next) = s.next_emit else {
            if s.connect_started.elapsed() >= STARTUP_TIMEOUT {
                s.error = Some(format!(
                    "{} 秒内没有收到录屏画面（请确认已选择屏幕并允许共享）",
                    STARTUP_TIMEOUT.as_secs()
                ));
                drop(s);
                timer_loop.quit();
            }
            return;
        };
        let now = Instant::now();
        if now < next {
            return;
        }
        let interval = Duration::from_secs_f64(1.0 / s.opts.fps as f64);
        // Emit frames on a fixed timeline, repeating the latest frame when no
        // new one arrived (the portal only pushes frames on damage) so the
        // resulting file always has a correct duration and constant FPS.
        loop {
            if let Some(target) = s.target_frames {
                if s.written >= target {
                    drop(s);
                    timer_loop.quit();
                    return;
                }
            }
            if now < next {
                break;
            }
            let write_res = {
                let Shared {
                    encoder, frame_buf, ..
                } = &mut *s;
                let Some(enc) = encoder.as_mut() else {
                    return;
                };
                enc.write_frame(frame_buf)
            };
            match write_res {
                Ok(()) => {
                    s.written += 1;
                    s.pending = false;
                    next += interval;
                }
                Err(e) => {
                    s.error = Some(format!("写入 ffmpeg 失败: {e}"));
                    drop(s);
                    timer_loop.quit();
                    return;
                }
            }
            // If encoding fell far behind, resync instead of bursting.
            if now.duration_since(next) > Duration::from_millis(500) {
                next = now;
            }
        }
        s.next_emit = Some(next);
    });
    timer
        .update_timer(Some(TICK), Some(TICK))
        .into_result()
        .map_err(|e| anyhow!("启动录屏计时器失败: {e:?}"))?;

    log::info!("record: capturing PipeWire stream");
    PHASE.store(1, Ordering::SeqCst);
    mainloop.run();
    PHASE.store(2, Ordering::SeqCst);

    let (
        encoder,
        shared_error,
        written,
        dropped,
        started,
        width,
        height,
    ) = {
        let mut s = shared.borrow_mut();
        (
            s.encoder.take(),
            s.error.take(),
            s.written,
            s.dropped,
            s.started,
            s.width,
            s.height,
        )
    };
    let Some(enc) = encoder else {
        if let Some(err) = shared_error {
            return Err(anyhow!("{err}"));
        }
        if stop_requested() {
            bail!("录制已取消");
        }
        if started.is_none() {
            bail!("没有收到任何录屏画面（请确认已选择屏幕并允许共享）");
        }
        bail!("没有采集到视频帧");
    };
    let out_w = enc.out_w;
    let out_h = enc.out_h;
    let frames = enc.frames;
    let finish_res = enc.finish();
    if let Some(err) = shared_error {
        let _ = fs::remove_file(&opts.output);
        if let Err(fe) = finish_res {
            bail!("{err}; {fe:#}");
        }
        bail!("{err}");
    }
    if let Err(e) = finish_res {
        let _ = fs::remove_file(&opts.output);
        return Err(e);
    }
    if frames == 0 {
        let _ = fs::remove_file(&opts.output);
        if stop_requested() {
            bail!("录制已取消（未采集到画面）");
        }
        bail!("没有采集到视频帧");
    }
    if width == 0 || height == 0 {
        let _ = fs::remove_file(&opts.output);
        bail!("PipeWire 流尺寸无效");
    }
    let frames_count = if written == 0 { frames } else { written.min(frames) };
    Ok(CaptureStats {
        width: out_w,
        height: out_h,
        frames: frames_count,
        dropped,
        // Media duration = frames / fps, matching the encoded file (unlike
        // wall-clock time, which also includes pre-first-frame startup).
        elapsed: frames_count as f64 / opts.fps as f64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_parsing() {
        assert_eq!(RecordFormat::parse("MP4"), Some(RecordFormat::Mp4));
        assert_eq!(RecordFormat::parse("webm"), Some(RecordFormat::WebM));
        assert_eq!(RecordFormat::parse("gif"), Some(RecordFormat::Gif));
        assert_eq!(RecordFormat::parse("avi"), None);
        assert_eq!(
            RecordFormat::from_path(Path::new("/tmp/a/b.webm")),
            Some(RecordFormat::WebM)
        );
        assert_eq!(RecordFormat::from_config("bogus"), RecordFormat::Mp4);
        assert_eq!(RecordFormat::WebM.ext(), "webm");
    }

    #[test]
    fn region_parsing() {
        assert_eq!(parse_region("10, 20, 300, 200").unwrap(), (10, 20, 300, 200));
        assert!(parse_region("1,2,3").is_err());
        assert!(parse_region("1,2,0,4").is_err());
        assert!(parse_region("a,2,3,4").is_err());
    }

    #[test]
    fn crop_full_frame_and_scaled_region() {
        let full = compute_crop(1920, 1080, None, None, None).unwrap();
        assert_eq!((full.x, full.y, full.w, full.h), (0, 0, 1920, 1080));

        // Monitor at (1920, 0), logical 1920x1080, HiDPI frame 3840x2160.
        let c = compute_crop(
            3840,
            2160,
            Some((2020, 100, 300, 200)),
            Some((1920, 0)),
            Some((1920, 1080)),
        )
        .unwrap();
        assert_eq!((c.x, c.y, c.w, c.h), (200, 200, 600, 400));
    }

    #[test]
    fn crop_rejects_region_outside_stream_and_clamps_partial() {
        assert!(
            compute_crop(
                1920,
                1080,
                Some((0, 0, 200, 200)),
                Some((1920, 0)),
                Some((1920, 1080))
            )
            .is_err()
        );
        // Region crosses the screen's left edge: clamp to the intersection.
        let c = compute_crop(
            1920,
            1080,
            Some((1820, 0, 300, 1080)),
            Some((1920, 0)),
            Some((1920, 1080)),
        )
        .unwrap();
        assert_eq!((c.x, c.y, c.w, c.h), (0, 0, 200, 1080));
        // KDE workspace-wide streams omit `position`; origin defaults to 0,0.
        let c = compute_crop(
            4600,
            1920,
            Some((1600, 300, 640, 360)),
            None,
            Some((4600, 1920)),
        )
        .unwrap();
        assert_eq!((c.x, c.y, c.w, c.h), (1600, 300, 640, 360));
        // Without a logical size the region cannot be mapped.
        assert!(compute_crop(1920, 1080, Some((0, 0, 10, 10)), Some((0, 0)), None).is_err());
    }

    #[test]
    fn copy_rows_honours_stride_and_crop() {
        // 4x3 frame, 16-byte rows, pixel value = row * 10 + col (4 bytes each).
        let mut src = vec![0u8; 4 * 16];
        for row in 0..3 {
            for col in 0..4 {
                let v = (row * 10 + col) as u8;
                let base = row * 16 + col * 4;
                src[base..base + 4].copy_from_slice(&[v, v, v, v]);
            }
        }
        let crop = CropRect {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        };
        let mut out = vec![0u8; 2 * 2 * 8];
        copy_crop_rows(&src, 16, false, 3, crop, &mut out).unwrap();
        assert_eq!(&out[0..4], &[11, 11, 11, 11]);
        assert_eq!(&out[4..8], &[12, 12, 12, 12]);
        assert_eq!(&out[8..12], &[21, 21, 21, 21]);
        assert_eq!(&out[12..16], &[22, 22, 22, 22]);

        // Bottom-up buffers (negative stride) map row 0 to the last row.
        let mut flipped = vec![0u8; 3 * 16];
        for row in 0..3 {
            let src_row = 2 - row;
            flipped[row * 16..(row + 1) * 16]
                .copy_from_slice(&src[src_row * 16..(src_row + 1) * 16]);
        }
        let mut out2 = vec![0u8; 2 * 2 * 8];
        copy_crop_rows(&flipped, 16, true, 3, crop, &mut out2).unwrap();
        assert_eq!(out2, out);
        // Too-small buffers are rejected instead of panicking.
        assert!(copy_crop_rows(&vec![0u8; 8], 16, false, 3, crop, &mut out).is_err());
    }

    #[test]
    fn pix_fmt_mapping() {
        use spa::param::video::VideoFormat as VF;
        assert_eq!(pix_fmt(VF::BGRx), Some("bgr0"));
        assert_eq!(pix_fmt(VF::BGRA), Some("bgra"));
        assert_eq!(pix_fmt(VF::RGBx), Some("rgb0"));
        assert_eq!(pix_fmt(VF::RGBA), Some("rgba"));
        assert_eq!(pix_fmt(VF::I420), None);
    }

    #[test]
    fn portal_app_id_from_cgroup() {
        let daemon = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-waypin.service\n";
        assert_eq!(app_id_from_cgroup(daemon).as_deref(), Some("waypin"));
        let cli = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-ai.opencode.desktop-1416276.scope\n";
        assert_eq!(
            app_id_from_cgroup(cli).as_deref(),
            Some("ai.opencode.desktop")
        );
        let konsole =
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.kde.konsole-123.scope\n";
        assert_eq!(
            app_id_from_cgroup(konsole).as_deref(),
            Some("org.kde.konsole")
        );
        assert_eq!(app_id_from_cgroup("0::/init.scope\n"), None);
    }
}
