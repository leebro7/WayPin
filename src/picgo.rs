//! PicGo integration: one-click upload to the local PicGo GUI HTTP server
//! (default `http://127.0.0.1:36677`) or fall back to the PicGo-Core CLI.
//!
//! Settings are shared with PicGo's own config (`~/.config/picgo/data.json`):
//! - `settings.server.{host,port,enable,secret}` selects the HTTP endpoint and
//!   optional bearer secret; `settings.pasteStyle` drives the default copied
//!   link format (`markdown` / `html`, otherwise plain URL).
//! - The CLI fallback runs `<picgo> [-c <config>] upload <file>` and parses the
//!   `[PicGo SUCCESS]` output. PicGo-Core may exit 0 even on failure, so only
//!   parsed URLs count as success.

use crate::config::{self, Config};
use crate::frame::Frame;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct UploadResult {
    pub urls: Vec<String>,
    pub markdown: String,
    pub html: String,
    /// "server" or "cli"
    pub backend: &'static str,
    pub elapsed_ms: u64,
}

impl UploadResult {
    pub fn primary_url(&self) -> &str {
        self.urls.first().map(String::as_str).unwrap_or("")
    }
}

/// Effective PicGo settings resolved from env vars, WayPin config and PicGo's
/// own `data.json` (in that order of precedence).
#[derive(Clone, Debug)]
pub struct PicgoSettings {
    /// auto | server | cli | off
    pub backend: String,
    pub server_url: Option<String>,
    pub secret: Option<String>,
    pub config_path: PathBuf,
    pub cli_path: Option<PathBuf>,
    pub paste_style: String,
    /// auto | url | markdown | html
    pub copy_format: String,
    pub timeout_secs: u64,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn normalize_server_url(raw: &str) -> Option<String> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    if s.contains("://") {
        Some(s.to_string())
    } else {
        Some(format!("http://{s}"))
    }
}

fn normalize_host(raw: &str) -> String {
    let h = raw.trim();
    match h {
        "" | "0.0.0.0" | "::" | "[::]" | "*" => "127.0.0.1".into(),
        other => other.to_string(),
    }
}

fn read_picgo_data(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(Value::Null)
}

impl PicgoSettings {
    pub fn from_config(cfg: &Config) -> Self {
        let config_raw = env_nonempty("WAYPIN_PICGO_CONFIG")
            .unwrap_or_else(|| cfg.picgo_config.trim().to_string());
        let config_path = if config_raw.is_empty() {
            config::expand_tilde("~/.config/picgo/data.json")
        } else {
            config::expand_tilde(&config_raw)
        };
        let data = read_picgo_data(&config_path);
        let server_file = data.pointer("/settings/server");

        let file_enabled = server_file
            .and_then(|s| s.get("enable"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let file_url = if file_enabled {
            let host = server_file
                .and_then(|s| s.get("host"))
                .and_then(Value::as_str)
                .map(normalize_host)
                .unwrap_or_else(|| "127.0.0.1".into());
            let port = match server_file.and_then(|s| s.get("port")) {
                Some(Value::Number(n)) => n.as_u64().and_then(|v| u16::try_from(v).ok()),
                Some(Value::String(s)) => s.trim().parse::<u16>().ok(),
                _ => None,
            }
            .unwrap_or(36677);
            Some(format!("http://{host}:{port}"))
        } else {
            None
        };

        let override_url = env_nonempty("WAYPIN_PICGO_SERVER_URL")
            .or_else(|| env_nonempty("WAYPIN_PICGO_URL"))
            .or_else(|| {
                let s = cfg.picgo_server_url.trim();
                (!s.is_empty()).then(|| s.to_string())
            })
            .and_then(|s| normalize_server_url(&s));
        let server_url = override_url.or(file_url);

        let secret = env_nonempty("WAYPIN_PICGO_SECRET")
            .or_else(|| {
                let s = cfg.picgo_secret.trim();
                (!s.is_empty()).then(|| s.to_string())
            })
            .or_else(|| {
                server_file
                    .and_then(|s| s.get("secret").or_else(|| s.get("authSecret")))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });

        let backend_raw = env_nonempty("WAYPIN_PICGO_BACKEND")
            .unwrap_or_else(|| cfg.picgo_backend.trim().to_ascii_lowercase());
        let backend = match backend_raw.to_ascii_lowercase().as_str() {
            "server" => "server",
            "cli" => "cli",
            "off" => "off",
            _ => "auto",
        }
        .to_string();

        let cli_raw = env_nonempty("WAYPIN_PICGO_CLI")
            .unwrap_or_else(|| cfg.picgo_cli_path.trim().to_string());
        let cli_path = if cli_raw.is_empty() {
            None
        } else {
            Some(config::expand_tilde(&cli_raw))
        };

        let paste_style = data
            .pointer("/settings/pasteStyle")
            .and_then(Value::as_str)
            .unwrap_or("markdown")
            .to_ascii_lowercase();
        let copy_raw = env_nonempty("WAYPIN_PICGO_COPY_FORMAT")
            .unwrap_or_else(|| cfg.upload_copy_format.trim().to_ascii_lowercase());
        let copy_format = match copy_raw.to_ascii_lowercase().as_str() {
            "url" => "url",
            "markdown" => "markdown",
            "html" => "html",
            _ => "auto",
        }
        .to_string();

        Self {
            backend,
            server_url,
            secret,
            config_path,
            cli_path,
            paste_style,
            copy_format,
            timeout_secs: cfg.upload_timeout_secs.clamp(5, 300),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CopyFormat {
    Url,
    Markdown,
    Html,
}

impl CopyFormat {
    pub fn label(self) -> &'static str {
        match self {
            CopyFormat::Url => "URL",
            CopyFormat::Markdown => "Markdown",
            CopyFormat::Html => "HTML",
        }
    }
}

pub fn resolve_copy_format(settings: &PicgoSettings) -> CopyFormat {
    match settings.copy_format.as_str() {
        "url" => CopyFormat::Url,
        "markdown" => CopyFormat::Markdown,
        "html" => CopyFormat::Html,
        _ => match settings.paste_style.as_str() {
            "markdown" => CopyFormat::Markdown,
            "html" => CopyFormat::Html,
            _ => CopyFormat::Url,
        },
    }
}

pub fn copy_text_for_settings(settings: &PicgoSettings, result: &UploadResult) -> String {
    match resolve_copy_format(settings) {
        CopyFormat::Url => result.urls.join("\n"),
        CopyFormat::Markdown => result.markdown.clone(),
        CopyFormat::Html => result.html.clone(),
    }
}

pub fn copy_text_for_config(cfg: &Config, result: &UploadResult) -> String {
    copy_text_for_settings(&PicgoSettings::from_config(cfg), result)
}

pub fn format_markdown(urls: &[String]) -> String {
    urls.iter()
        .map(|u| format!("![]({u})"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn format_html(urls: &[String]) -> String {
    urls.iter()
        .map(|u| format!("<img src=\"{u}\"/>"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn build_result(urls: Vec<String>, backend: &'static str, started: Instant) -> UploadResult {
    let markdown = format_markdown(&urls);
    let html = format_html(&urls);
    UploadResult {
        urls,
        markdown,
        html,
        backend,
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

struct TempFile {
    path: PathBuf,
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn write_temp_file(prefix: &str, ext: &str, data: &[u8], mode: u32) -> Result<TempFile> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!("waypin-{prefix}-{}-{nanos}-{seq}.{ext}", std::process::id());
    let path = std::env::temp_dir().join(name);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&path)
        .with_context(|| format!("创建临时文件失败: {}", path.display()))?;
    f.write_all(data)
        .with_context(|| format!("写入临时文件失败: {}", path.display()))?;
    Ok(TempFile { path })
}

// ---------------------------------------------------------------------------
// Public upload entry points
// ---------------------------------------------------------------------------

pub fn upload_file(cfg: &Config, path: &Path) -> Result<UploadResult> {
    let settings = PicgoSettings::from_config(cfg);
    upload_file_with_settings(&settings, path)
}

pub fn upload_png_bytes(cfg: &Config, png: &[u8]) -> Result<UploadResult> {
    if png.is_empty() {
        bail!("图片为空");
    }
    let settings = PicgoSettings::from_config(cfg);
    let tmp = write_temp_file("upload", "png", png, 0o600)?;
    upload_file_with_settings(&settings, &tmp.path)
}

pub fn upload_frame(cfg: &Config, frame: &Frame) -> Result<UploadResult> {
    let settings = PicgoSettings::from_config(cfg);
    upload_frame_with_settings(&settings, frame)
}

pub fn upload_frame_with_settings(settings: &PicgoSettings, frame: &Frame) -> Result<UploadResult> {
    let png = frame.to_png().context("编码图片失败")?;
    let tmp = write_temp_file("upload", "png", &png, 0o600)?;
    upload_file_with_settings(settings, &tmp.path)
}

/// Upload raw encoded image bytes (preserves GIF animation, JPEG quality, …)
/// by writing them to a private temp file with the right extension.
pub fn upload_bytes_with_settings(
    settings: &PicgoSettings,
    bytes: &[u8],
    ext: &str,
) -> Result<UploadResult> {
    if bytes.is_empty() {
        bail!("图片为空");
    }
    let ext = ext.trim_start_matches('.').to_ascii_lowercase();
    let ext = if ext.is_empty() || ext.len() > 8 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        "png".to_string()
    } else {
        ext
    };
    let tmp = write_temp_file("upload", &ext, bytes, 0o600)?;
    upload_file_with_settings(settings, &tmp.path)
}

pub fn upload_bytes(cfg: &Config, bytes: &[u8], ext: &str) -> Result<UploadResult> {
    let settings = PicgoSettings::from_config(cfg);
    upload_bytes_with_settings(&settings, bytes, ext)
}

/// Upload an existing file verbatim (no re-encoding) with explicit settings.
pub fn upload_file_with_settings(settings: &PicgoSettings, path: &Path) -> Result<UploadResult> {
    let abs =
        fs::canonicalize(path).with_context(|| format!("找不到待上传文件: {}", path.display()))?;
    if !abs.is_file() {
        bail!("待上传路径不是普通文件: {}", abs.display());
    }
    match settings.backend.as_str() {
        "off" => bail!("PicGo 上传已关闭（picgo_backend=off）"),
        "server" => {
            let target = server_target(settings).ok_or_else(|| {
                anyhow!("PicGo HTTP 服务未启用（请检查 PicGo 的 server 设置或 waypin 的 picgo_server_url）")
            })?;
            upload_via_server(settings, &target, &abs)
        }
        "cli" => upload_via_cli(settings, &abs),
        _ => {
            let server_reason = match server_target(settings) {
                None => "PicGo HTTP 服务未启用".to_string(),
                Some(_) if !crate::ocr_api::curl_available() => "未找到 curl".to_string(),
                Some(target) if server_alive(&target) => {
                    return upload_via_server(settings, &target, &abs);
                }
                Some(target) => format!("{} 无响应", target.base_url),
            };
            match upload_via_cli(settings, &abs) {
                Ok(r) => Ok(r),
                Err(cli_err) => Err(anyhow!(
                    "PicGo 上传失败：HTTP 服务不可用（{server_reason}）；CLI 回退失败（{cli_err:#}）"
                )),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// PicGo HTTP server backend
// ---------------------------------------------------------------------------

struct ServerTarget {
    base_url: String,
    secret: Option<String>,
}

fn server_target(settings: &PicgoSettings) -> Option<ServerTarget> {
    let base_url = settings
        .server_url
        .as_ref()?
        .trim()
        .trim_end_matches('/')
        .to_string();
    if base_url.is_empty() {
        return None;
    }
    Some(ServerTarget {
        base_url,
        secret: settings
            .secret
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    })
}

fn server_alive(target: &ServerTarget) -> bool {
    let url = format!("{}/heartbeat", target.base_url.trim_end_matches('/'));
    let out = Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "1",
            "--connect-timeout",
            "1",
            "-X",
            "POST",
            "-H",
            "Accept: application/json",
        ])
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => serde_json::from_slice::<Value>(&o.stdout)
            .ok()
            .and_then(|v| v.get("success").and_then(Value::as_bool))
            .unwrap_or(false),
        _ => false,
    }
}

fn http_error_message(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body.trim()).ok()?;
    match v {
        Value::Object(map) => {
            for key in ["message", "error", "msg"] {
                if let Some(val) = map.get(key) {
                    if let Some(s) = val.as_str() {
                        if !s.trim().is_empty() {
                            return Some(s.trim().to_string());
                        }
                    } else if !val.is_null() {
                        return Some(val.to_string());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn push_url_str(s: &str, out: &mut Vec<String>) {
    for line in s.lines() {
        let t = line.trim();
        if !t.is_empty() {
            out.push(t.to_string());
        }
    }
}

fn push_result_value(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => push_url_str(s, out),
        Value::Array(items) => {
            for item in items {
                push_result_value(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(u) = map.get("imgUrl").and_then(Value::as_str) {
                push_url_str(u, out);
            }
        }
        _ => {}
    }
}

fn parse_server_response(body: &str) -> Result<Vec<String>> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        bail!("PicGo 服务返回空响应");
    }
    let value: Value =
        serde_json::from_str(trimmed).map_err(|e| anyhow!("PicGo 服务响应不是合法 JSON: {e}"))?;
    let mut urls = Vec::new();
    match &value {
        Value::Array(items) => {
            for item in items {
                push_result_value(item, &mut urls);
            }
        }
        Value::Object(map) => {
            if map.get("success").and_then(Value::as_bool) == Some(false) {
                let msg = map
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| map.get("error").and_then(Value::as_str))
                    .unwrap_or("上传失败");
                bail!("{msg}");
            }
            if let Some(result) = map.get("result") {
                push_result_value(result, &mut urls);
            }
            if urls.is_empty() {
                if let Some(items) = map.get("items").and_then(Value::as_array) {
                    for item in items {
                        if let Some(u) = item.get("imgUrl").and_then(Value::as_str) {
                            push_url_str(u, &mut urls);
                        }
                    }
                }
            }
        }
        _ => bail!("PicGo 服务响应格式无法识别"),
    }
    if urls.is_empty() {
        if let Some(msg) = http_error_message(trimmed) {
            bail!("PicGo 服务未返回图片链接: {msg}");
        }
        bail!("PicGo 服务未返回图片链接");
    }
    Ok(urls)
}

fn upload_via_server(
    settings: &PicgoSettings,
    target: &ServerTarget,
    abs: &Path,
) -> Result<UploadResult> {
    let started = Instant::now();
    let urls = curl_upload(target, abs, settings.timeout_secs)
        .map_err(|e| anyhow!("PicGo HTTP 上传失败（{}）：{e:#}", target.base_url))?;
    let result = build_result(urls, "server", started);
    log::info!(
        "picgo server upload ok ({} ms): {}",
        result.elapsed_ms,
        result.urls.join(" ")
    );
    Ok(result)
}

fn curl_upload(target: &ServerTarget, abs: &Path, timeout_secs: u64) -> Result<Vec<String>> {
    if !crate::ocr_api::curl_available() {
        bail!("未找到 curl，无法调用 PicGo HTTP 服务");
    }
    let abs_str = abs.to_str().ok_or_else(|| {
        anyhow!(
            "图片路径包含非 UTF-8 字符，无法通过 HTTP 上传: {}",
            abs.display()
        )
    })?;
    let body = serde_json::to_string(&json!({ "list": [abs_str] }))?;

    let mut cfg = String::new();
    cfg.push_str("header = \"Content-Type: application/json\"\n");
    cfg.push_str("header = \"Accept: application/json\"\n");
    if let Some(secret) = target.secret.as_deref() {
        if secret.contains(['\r', '\n']) {
            bail!("PicGo 服务密钥包含非法换行符");
        }
        let escaped = secret.replace('\\', "\\\\").replace('"', "\\\"");
        cfg.push_str(&format!("header = \"Authorization: Bearer {escaped}\"\n"));
    }
    let cfg_file = write_temp_file("curl", "cfg", cfg.as_bytes(), 0o600)?;
    let timeout = timeout_secs.to_string();
    let endpoint = format!("{}/upload", target.base_url.trim_end_matches('/'));
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "--max-time", &timeout, "-X", "POST", "-K"])
        .arg(&cfg_file.path)
        .args(["-w", "\n%{http_code}", "--data-binary", "@-"])
        .arg(&endpoint);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("启动 curl 失败")?;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("打开 curl 标准输入失败"))?;
        if let Err(e) = stdin.write_all(body.as_bytes()) {
            let _ = child.wait();
            bail!("写入 PicGo 请求体失败: {e}");
        }
    }
    let out = child.wait_with_output().context("等待 curl 响应失败")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("curl 请求失败");
        bail!("{}", msg.trim());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (resp_body, code_str) = stdout
        .rsplit_once('\n')
        .ok_or_else(|| anyhow!("PicGo 服务返回格式异常"))?;
    let code: u16 = code_str
        .trim()
        .parse()
        .map_err(|_| anyhow!("PicGo 服务返回无效 HTTP 状态: {}", code_str.trim()))?;
    if !(200..300).contains(&code) {
        let msg = http_error_message(resp_body)
            .unwrap_or_else(|| resp_body.trim().chars().take(200).collect::<String>());
        if msg.trim().is_empty() {
            bail!("PicGo 服务返回 HTTP {code}");
        }
        bail!("PicGo 服务返回 HTTP {code}: {msg}");
    }
    parse_server_response(resp_body)
}

// ---------------------------------------------------------------------------
// PicGo-Core CLI backend
// ---------------------------------------------------------------------------

fn cli_path_env() -> OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !dirs.contains(&p) {
            dirs.push(p);
        }
    };
    if let Some(nvm_bin) = std::env::var_os("NVM_BIN") {
        push(PathBuf::from(nvm_bin));
    }
    if let Some(home) = dirs::home_dir() {
        let nvm = home.join(".nvm/versions/node");
        if let Ok(rd) = fs::read_dir(&nvm) {
            let mut bins: Vec<PathBuf> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.path().join("bin"))
                .filter(|p| p.is_dir())
                .collect();
            bins.sort();
            bins.reverse();
            for b in bins {
                push(b);
            }
        }
        push(home.join(".local/bin"));
        push(home.join(".npm-global/bin"));
    }
    for p in std::env::split_paths(&existing) {
        push(p);
    }
    for p in ["/usr/local/bin", "/usr/bin", "/bin"] {
        push(PathBuf::from(p));
    }
    std::env::join_paths(dirs).unwrap_or(existing)
}

fn find_cli(settings: &PicgoSettings) -> Option<PathBuf> {
    if let Some(p) = &settings.cli_path {
        if p.is_file() {
            return Some(p.clone());
        }
        return None;
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let cand = dir.join("picgo");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let home = dirs::home_dir()?;
    for cand in [
        home.join(".config/picgo/node_modules/.bin/picgo"),
        home.join(".local/bin/picgo"),
        home.join(".npm-global/bin/picgo"),
    ] {
        if cand.is_file() {
            return Some(cand);
        }
    }
    let nvm = home.join(".nvm/versions/node");
    if let Ok(rd) = fs::read_dir(&nvm) {
        let mut bins: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("bin/picgo"))
            .filter(|p| p.is_file())
            .collect();
        bins.sort();
        bins.reverse();
        if let Some(p) = bins.into_iter().next() {
            return Some(p);
        }
    }
    None
}

/// Strip ANSI CSI/OSC escape sequences from terminal/log output.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(ch) = chars.next() {
                    if ch == '\x07' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

fn parse_cli_output(raw: &str) -> Result<Vec<String>> {
    let clean = strip_ansi(raw).replace("\r\n", "\n").replace('\r', "\n");
    let mut urls = Vec::new();

    if let Some(pos) = clean.rfind("[PicGo SUCCESS]") {
        let marker = &clean[pos..];
        if let Some((_, tail)) = marker.split_once('\n') {
            for line in tail.lines() {
                let t = line.trim().trim_matches('"');
                if t.starts_with("http://") || t.starts_with("https://") {
                    urls.push(t.to_string());
                }
            }
        }
        if urls.is_empty() {
            // Some loggers put the URL on the same line as the marker.
            let after_bracket = marker
                .split_once(']')
                .map(|(_, rest)| rest.trim_start_matches(':').trim())
                .unwrap_or("");
            for line in after_bracket.lines() {
                let t = line.trim().trim_matches('"');
                if t.starts_with("http://") || t.starts_with("https://") {
                    urls.push(t.to_string());
                }
            }
        }
        if !urls.is_empty() {
            return Ok(urls);
        }
    }

    if urls.is_empty() {
        for line in clean.lines() {
            let t = line.trim().trim_start_matches("- ").trim();
            if t.starts_with("http://") || t.starts_with("https://") {
                urls.push(t.to_string());
            }
        }
    }
    if !urls.is_empty() {
        return Ok(urls);
    }

    let err_lines: Vec<&str> = clean
        .lines()
        .map(str::trim)
        .filter(|l| l.contains("[PicGo ERROR]") || l.contains("[PicGo WARN]"))
        .collect();
    if !err_lines.is_empty() {
        bail!("{}", err_lines.join(" | "));
    }
    let snippet = clean
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .collect::<Vec<_>>()
        .join(" | ");
    if snippet.is_empty() {
        bail!("PicGo CLI 无输出");
    }
    bail!("PicGo CLI 未返回链接: {snippet}");
}

fn upload_via_cli(settings: &PicgoSettings, abs: &Path) -> Result<UploadResult> {
    let started = Instant::now();
    let cli = find_cli(settings).ok_or_else(|| {
        anyhow!("未找到 PicGo CLI（请安装 picgo，或在配置中设置 picgo_cli_path）")
    })?;
    let mut cmd = Command::new(&cli);
    if settings.config_path.is_file() {
        cmd.arg("-c").arg(&settings.config_path);
    }
    cmd.arg("upload").arg(abs);
    cmd.env("PATH", cli_path_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A freshly written script can briefly report ETXTBSY while another
    // thread's fork still holds the write descriptor; retry briefly.
    let mut attempt = 0;
    let mut child = loop {
        match cmd.spawn() {
            Ok(child) => break child,
            Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && attempt < 25 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                return Err(e).with_context(|| format!("启动 PicGo CLI 失败: {}", cli.display()));
            }
        }
    };
    let stdout_handle = child.stdout.take().map(|mut r| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = r.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut r| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = r.read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + Duration::from_secs(settings.timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("PicGo CLI 超时（{} 秒）", settings.timeout_secs);
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                let _ = child.kill();
                bail!("等待 PicGo CLI 失败: {e}");
            }
        }
    };
    let stdout = stdout_handle
        .and_then(|h| h.join().ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    let urls = match parse_cli_output(&stdout) {
        Ok(u) => u,
        Err(e) => {
            if !status.success() {
                let err = stderr.trim();
                if !err.is_empty() {
                    bail!(
                        "{e}（CLI 退出码 {}，stderr: {err}）",
                        status.code().unwrap_or(-1)
                    );
                }
            }
            return Err(e);
        }
    };
    let result = build_result(urls, "cli", started);
    log::info!(
        "picgo cli upload ok ({} ms): {}",
        result.elapsed_ms,
        result.urls.join(" ")
    );
    Ok(result)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Debug)]
    struct Captured {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: String,
    }

    type Handler =
        dyn Fn(&str, &str, &HashMap<String, String>, &str) -> (u16, String) + Send + Sync;

    fn spawn_mock(
        handler: impl Fn(&str, &str, &HashMap<String, String>, &str) -> (u16, String)
        + Send
        + Sync
        + 'static,
    ) -> (String, Arc<Mutex<Vec<Captured>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let cap = captured.clone();
        let handler: Arc<Handler> = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let cap = cap.clone();
                let handler = handler.clone();
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    let header_end = loop {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos;
                        }
                        match stream.read(&mut tmp) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = head.split("\r\n");
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let mut headers = HashMap::new();
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    let clen = headers
                        .get("content-length")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    let mut body = buf[header_end + 4..].to_vec();
                    while body.len() < clen {
                        match stream.read(&mut tmp) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => body.extend_from_slice(&tmp[..n]),
                        }
                    }
                    body.truncate(clen);
                    let body_str = String::from_utf8_lossy(&body).to_string();
                    cap.lock().unwrap().push(Captured {
                        method: method.clone(),
                        path: path.clone(),
                        headers: headers.clone(),
                        body: body_str.clone(),
                    });
                    let (status, resp) = handler(&method, &path, &headers, &body_str);
                    let reason = match status {
                        200 => "OK",
                        400 => "Bad Request",
                        401 => "Unauthorized",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let out = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                        resp.len()
                    );
                    let _ = stream.write_all(out.as_bytes());
                    let _ = stream.flush();
                });
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), captured)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "waypin-picgo-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn clean_config(dir: &Path) -> Config {
        let mut cfg = Config::default();
        cfg.picgo_config = dir.join("missing-data.json").to_string_lossy().to_string();
        cfg.picgo_cli_path = dir.join("missing-picgo").to_string_lossy().to_string();
        cfg.picgo_server_url = "http://127.0.0.1:9".into();
        cfg
    }

    #[test]
    fn parses_server_response_variants() {
        assert_eq!(
            parse_server_response(
                r#"{"success":true,"result":["https://a/1.png","https://a/2.png"]}"#
            )
            .unwrap(),
            vec!["https://a/1.png", "https://a/2.png"]
        );
        assert_eq!(
            parse_server_response(
                r#"{"success":true,"result":"https://b/1.png\nhttps://b/2.png"}"#
            )
            .unwrap(),
            vec!["https://b/1.png", "https://b/2.png"]
        );
        assert_eq!(
            parse_server_response(
                r#"{"success":true,"result":[],"items":[{"imgUrl":"https://c/1.png"}]}"#
            )
            .unwrap(),
            vec!["https://c/1.png"]
        );
        assert!(
            parse_server_response(
                r#"{"success":false,"result":[],"message":"All uploads failed"}"#
            )
            .unwrap_err()
            .to_string()
            .contains("All uploads failed")
        );
        assert!(parse_server_response("not json").is_err());
        assert!(parse_server_response("   ").is_err());
        assert!(parse_server_response(r#"{"success":true,"result":[]}"#).is_err());
    }

    #[test]
    fn formats_markdown_html_and_copy_text() {
        let urls = vec!["https://x/1.png".to_string(), "https://x/2.png".to_string()];
        assert_eq!(
            format_markdown(&urls),
            "![](https://x/1.png)\n![](https://x/2.png)"
        );
        assert_eq!(
            format_html(&urls),
            "<img src=\"https://x/1.png\"/>\n<img src=\"https://x/2.png\"/>"
        );
        let result = UploadResult {
            urls,
            markdown: format_markdown(&["https://x/1.png".into(), "https://x/2.png".into()]),
            html: format_html(&["https://x/1.png".into(), "https://x/2.png".into()]),
            backend: "server",
            elapsed_ms: 12,
        };
        let base = PicgoSettings {
            backend: "auto".into(),
            server_url: None,
            secret: None,
            config_path: PathBuf::new(),
            cli_path: None,
            paste_style: "markdown".into(),
            copy_format: "auto".into(),
            timeout_secs: 60,
        };
        assert_eq!(resolve_copy_format(&base), CopyFormat::Markdown);
        assert_eq!(
            copy_text_for_settings(&base, &result),
            "![](https://x/1.png)\n![](https://x/2.png)"
        );
        let mut s = base.clone();
        s.paste_style = "html".into();
        assert_eq!(resolve_copy_format(&s), CopyFormat::Html);
        s.copy_format = "url".into();
        assert_eq!(
            copy_text_for_settings(&s, &result),
            "https://x/1.png\nhttps://x/2.png"
        );
        s.copy_format = "auto".into();
        s.paste_style = "custom".into();
        assert_eq!(resolve_copy_format(&s), CopyFormat::Url);
    }

    #[test]
    fn reads_picgo_data_json_server_and_paste_style() {
        let dir = temp_dir("data");
        let cfg_path = dir.join("data.json");
        fs::write(
            &cfg_path,
            r#"{
              "settings": {
                "server": {"port": 41234, "host": "0.0.0.0", "enable": true, "secret": "tok123"},
                "pasteStyle": "markdown",
                "encodeOutputURL": true
              }
            }"#,
        )
        .unwrap();
        let mut cfg = Config::default();
        cfg.picgo_config = cfg_path.to_string_lossy().to_string();
        cfg.picgo_server_url.clear();
        cfg.picgo_secret.clear();
        cfg.picgo_cli_path.clear();
        cfg.upload_copy_format = "auto".into();
        let s = PicgoSettings::from_config(&cfg);
        assert_eq!(s.server_url.as_deref(), Some("http://127.0.0.1:41234"));
        assert_eq!(s.secret.as_deref(), Some("tok123"));
        assert_eq!(s.paste_style, "markdown");
        assert_eq!(resolve_copy_format(&s), CopyFormat::Markdown);
        assert!(s.cli_path.is_none());

        // Server disabled in PicGo config -> no HTTP attempt unless overridden.
        fs::write(
            &cfg_path,
            r#"{"settings":{"server":{"port":41234,"host":"localhost","enable":false},"pasteStyle":"html"}}"#,
        )
        .unwrap();
        let s = PicgoSettings::from_config(&cfg);
        assert!(s.server_url.is_none());
        assert_eq!(resolve_copy_format(&s), CopyFormat::Html);

        // WayPin override URL/secret/format take precedence.
        cfg.picgo_server_url = "127.0.0.1:5555/".into();
        cfg.picgo_secret = "  cfgsecret  ".into();
        cfg.upload_copy_format = "html".into();
        let s = PicgoSettings::from_config(&cfg);
        assert_eq!(s.server_url.as_deref(), Some("http://127.0.0.1:5555"));
        assert_eq!(s.secret.as_deref(), Some("cfgsecret"));
        assert_eq!(resolve_copy_format(&s), CopyFormat::Html);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_cli_output_with_ansi_and_errors() {
        let ok =
            "\x1b[32m[PicGo SUCCESS]:\x1b[39m \nhttps://i.example/a.png\nhttps://i.example/b.png\n";
        assert_eq!(
            parse_cli_output(ok).unwrap(),
            vec!["https://i.example/a.png", "https://i.example/b.png"]
        );
        let same_line = "[PicGo SUCCESS]: https://i.example/a.png\n";
        assert_eq!(
            parse_cli_output(same_line).unwrap(),
            vec!["https://i.example/a.png"]
        );
        let plain = "https://i.example/only.png\n";
        assert_eq!(
            parse_cli_output(plain).unwrap(),
            vec!["https://i.example/only.png"]
        );
        let err = "\x1b[31m[PicGo ERROR]:\x1b[39m Error: image not found in clipboard\n";
        let e = parse_cli_output(err).unwrap_err().to_string();
        assert!(e.contains("image not found in clipboard"), "{e}");
        assert!(parse_cli_output("   ").is_err());
        assert_eq!(strip_ansi("\x1b[1;32mhi\x1b[0m\x1b]0;title\x07!"), "hi!");
    }

    #[test]
    fn server_upload_mock_roundtrip_with_auth_and_temp_cleanup() {
        if !crate::ocr_api::curl_available() {
            return;
        }
        let (url, captured) = spawn_mock(|method, path, headers, body| match (method, path) {
            ("POST", "/heartbeat") => (200, r#"{"success":true,"result":"alive"}"#.into()),
            ("POST", "/upload") => {
                assert_eq!(
                    headers.get("authorization").map(String::as_str),
                    Some("Bearer s3cr3t")
                );
                let v: Value = serde_json::from_str(body).unwrap();
                assert!(v["list"][0].as_str().unwrap().ends_with(".png"));
                (
                    200,
                    r#"{"success":true,"result":["https://r2.example/a.png"],"items":[]}"#.into(),
                )
            }
            _ => (404, r#"{"success":false,"message":"not found"}"#.into()),
        });
        let dir = temp_dir("server");
        let mut cfg = clean_config(&dir);
        cfg.picgo_server_url = url;
        cfg.picgo_secret = "s3cr3t".into();
        cfg.picgo_backend = "server".into();

        // upload_file path
        let file = dir.join("shot.png");
        fs::write(&file, b"fake png").unwrap();
        let res = upload_file(&cfg, &file).unwrap();
        assert_eq!(res.urls, vec!["https://r2.example/a.png"]);
        assert_eq!(res.backend, "server");
        assert_eq!(res.markdown, "![](https://r2.example/a.png)");
        assert_eq!(res.html, "<img src=\"https://r2.example/a.png\"/>");

        // upload_png_bytes writes a temp file and cleans it up after upload.
        let before = captured.lock().unwrap().len();
        let res2 = upload_png_bytes(&cfg, b"fake png bytes").unwrap();
        assert_eq!(res2.urls, vec!["https://r2.example/a.png"]);
        let caps = captured.lock().unwrap();
        assert_eq!(caps.len(), before + 1);
        let body: Value = serde_json::from_str(&caps.last().unwrap().body).unwrap();
        let tmp_path = body["list"][0].as_str().unwrap();
        assert!(
            !Path::new(tmp_path).exists(),
            "temp upload file was not removed: {tmp_path}"
        );
        drop(caps);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_http_error_and_auth_failure_are_reported() {
        if !crate::ocr_api::curl_available() {
            return;
        }
        let (url, _captured) = spawn_mock(|_method, _path, _headers, _body| {
            (
                401,
                r#"{"success":false,"result":[],"message":"Unauthorized"}"#.into(),
            )
        });
        let dir = temp_dir("auth");
        let mut cfg = clean_config(&dir);
        cfg.picgo_server_url = url.clone();
        cfg.picgo_secret = "wrong".into();
        cfg.picgo_backend = "server".into();
        let file = dir.join("shot.png");
        fs::write(&file, b"x").unwrap();
        let e = upload_file(&cfg, &file).unwrap_err().to_string();
        assert!(e.contains("401"), "{e}");
        assert!(e.contains("Unauthorized"), "{e}");

        let (url2, _cap2) = spawn_mock(|_m, _p, _h, _b| {
            (
                500,
                r#"{"success":false,"result":[],"message":"All uploads failed"}"#.into(),
            )
        });
        cfg.picgo_server_url = url2;
        let e = upload_file(&cfg, &file).unwrap_err().to_string();
        assert!(e.contains("500"), "{e}");
        assert!(e.contains("All uploads failed"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_falls_back_to_cli_and_parses_output() {
        if !crate::ocr_api::curl_available() {
            return;
        }
        // Grab a free port, then stop listening so heartbeat fails fast.
        let dead = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_url = format!("http://127.0.0.1:{}", dead.local_addr().unwrap().port());
        drop(dead);

        let dir = temp_dir("cli");
        let script = write_script(
            &dir,
            "fake-picgo",
            "#!/bin/sh\necho 'in path' > \"$(dirname \"$0\")/args.txt\"\nprintf '[PicGo SUCCESS]: \\n\\033[32mhttps://cli.example/x.png\\033[0m\\n'\n",
        );
        let mut cfg = clean_config(&dir);
        cfg.picgo_server_url = dead_url;
        cfg.picgo_cli_path = script.to_string_lossy().to_string();
        cfg.picgo_backend = "auto".into();
        let file = dir.join("shot.png");
        fs::write(&file, b"x").unwrap();
        let res = upload_file(&cfg, &file).unwrap();
        assert_eq!(res.backend, "cli");
        assert_eq!(res.urls, vec!["https://cli.example/x.png"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_failure_exit_zero_is_still_an_error() {
        let dir = temp_dir("clifail");
        let script = write_script(
            &dir,
            "fake-picgo",
            "#!/bin/sh\nprintf '[PicGo WARN]: file missing\\n[PicGo ERROR]: Error: upload rejected\\n'\nexit 0\n",
        );
        let mut cfg = clean_config(&dir);
        cfg.picgo_cli_path = script.to_string_lossy().to_string();
        cfg.picgo_backend = "cli".into();
        let file = dir.join("shot.png");
        fs::write(&file, b"x").unwrap();
        let e = upload_file(&cfg, &file).unwrap_err().to_string();
        assert!(e.contains("upload rejected"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn off_backend_and_missing_cli_report_clear_errors() {
        let dir = temp_dir("off");
        let mut cfg = clean_config(&dir);
        cfg.picgo_backend = "off".into();
        let file = dir.join("shot.png");
        fs::write(&file, b"x").unwrap();
        let e = upload_file(&cfg, &file).unwrap_err().to_string();
        assert!(e.contains("已关闭"), "{e}");

        cfg.picgo_backend = "cli".into();
        let e = upload_file(&cfg, &file).unwrap_err().to_string();
        assert!(e.contains("未找到 PicGo CLI"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }
}
