//! Reserved pluggable OCR API interface.
//!
//! WayPin uses the local Tesseract CLI by default. When `ocr_api_url`
//! (or `WAYPIN_OCR_API_URL`) is set, `ocr::recognize_png` routes requests
//! through `RemoteOcrApi` instead. Any other backend can be plugged in by
//! implementing [`OcrProvider`] and selecting it in `ocr::recognize_png`.
//!
//! Reserved remote contract (v1):
//! - `POST <ocr_api_url>` with `Content-Type: image/png` and raw PNG body
//! - Optional `Authorization: Bearer <key>` from `ocr_api_key` or
//!   `WAYPIN_OCR_API_KEY`
//! - 2xx response JSON: `{"text": "recognized text"}` (extra fields ignored)

use crate::config::Config;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

/// Input passed to an OCR provider.
#[derive(Clone, Copy, Debug)]
pub struct OcrRequest<'a> {
    /// PNG-encoded image bytes.
    pub png: &'a [u8],
    /// Language hint from config (e.g. `chi_sim+eng`).
    pub lang: &'a str,
}

/// Pluggable OCR backend interface.
pub trait OcrProvider: Send + Sync {
    /// Short backend identifier for logs and status.
    fn name(&self) -> &'static str;
    /// Recognize text from a PNG image.
    fn recognize(&self, req: &OcrRequest<'_>) -> Result<String>;
}

/// `curl --version` succeeded; used to report API availability.
pub fn curl_available() -> bool {
    Command::new("curl")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Reserved HTTP OCR API adapter.
pub struct RemoteOcrApi {
    endpoint: String,
    api_key: Option<String>,
    timeout_secs: u64,
}

impl RemoteOcrApi {
    /// Build from env vars first, then config. Returns `None` when no URL is
    /// configured, which keeps local Tesseract as the default backend.
    pub fn from_config(cfg: &Config) -> Option<Self> {
        let endpoint = std::env::var("WAYPIN_OCR_API_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cfg.ocr_api_url.trim().to_string());
        if endpoint.is_empty() {
            return None;
        }
        let api_key = std::env::var("WAYPIN_OCR_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let k = cfg.ocr_api_key.trim();
                (!k.is_empty()).then(|| k.to_string())
            });
        Some(Self {
            endpoint,
            api_key,
            timeout_secs: cfg.ocr_api_timeout_secs.clamp(1, 120),
        })
    }
}

fn parse_response(body: &str) -> Result<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        bail!("OCR API 返回空响应");
    }
    let value: Value = serde_json::from_str(trimmed).context("OCR API 响应不是合法 JSON")?;
    let text = value
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("OCR API 响应缺少字符串字段 text"))?;
    Ok(crate::ocr::clean_text(text))
}

impl OcrProvider for RemoteOcrApi {
    fn name(&self) -> &'static str {
        "ocr_api"
    }

    fn recognize(&self, req: &OcrRequest<'_>) -> Result<String> {
        let _ = req.lang;
        if req.png.is_empty() {
            bail!("图片为空");
        }
        if !curl_available() {
            bail!("未找到 curl，无法调用 OCR API");
        }
        let timeout = self.timeout_secs.to_string();
        let mut cmd = Command::new("curl");
        cmd.args([
            "-fsS",
            "--max-time",
            &timeout,
            "-X",
            "POST",
            "-H",
            "Content-Type: image/png",
            "-H",
            "Accept: application/json",
        ]);
        if let Some(key) = &self.api_key {
            cmd.arg("-H").arg(format!("Authorization: Bearer {key}"));
        }
        cmd.arg("--data-binary").arg("@-").arg(&self.endpoint);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("未找到 curl，无法调用 OCR API")
            } else {
                anyhow!("启动 curl 调用 OCR API 失败: {e}")
            }
        })?;
        {
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| anyhow!("打开 curl 标准输入失败"))?;
            if let Err(e) = stdin.write_all(req.png) {
                let _ = child.wait();
                return Err(anyhow!("写入 OCR API 请求体失败: {e}"));
            }
        }
        let out = child.wait_with_output().context("等待 OCR API 响应失败")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let msg = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("curl 请求失败");
            bail!("OCR API 请求失败: {}", msg.trim());
        }
        let body = String::from_utf8_lossy(&out.stdout);
        parse_response(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_cleans_text_response() {
        assert_eq!(
            parse_response("{\"text\":\"\\nhello  \\n\\nworld\\n\",\"extra\":1}").unwrap(),
            "hello\n\nworld"
        );
        assert_eq!(parse_response("{\"text\":\"\"}").unwrap(), "");
        assert!(parse_response("not json").is_err());
        assert!(parse_response("{\"foo\":1}").is_err());
        assert!(parse_response("   ").is_err());
    }

    #[test]
    fn from_config_selects_remote_only_when_url_set() {
        if std::env::var_os("WAYPIN_OCR_API_URL").is_some()
            || std::env::var_os("WAYPIN_OCR_API_KEY").is_some()
        {
            return;
        }
        let mut cfg = Config::default();
        assert!(RemoteOcrApi::from_config(&cfg).is_none());
        cfg.ocr_api_url = "  http://127.0.0.1:9/ocr  ".into();
        cfg.ocr_api_key = "secret".into();
        cfg.ocr_api_timeout_secs = 5;
        let api = RemoteOcrApi::from_config(&cfg).unwrap();
        assert_eq!(api.name(), "ocr_api");
        assert_eq!(api.endpoint, "http://127.0.0.1:9/ocr");
        assert_eq!(api.api_key.as_deref(), Some("secret"));
        assert_eq!(api.timeout_secs, 5);
    }
}
