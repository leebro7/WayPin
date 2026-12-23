//! Text recognition (OCR) powered by the system `tesseract` binary.
//!
//! Snipaste's Pro edition adds OCR; WayPin keeps the same idea but delegates
//! the actual recognition to Tesseract so no model weights are embedded in
//! the binary. Language data (English + Simplified Chinese) lives under
//! `~/.local/share/waypin/tessdata`; if Chinese data is missing we try to
//! place it from the system or download `tessdata_fast` once, falling back to
//! English-only recognition when offline.

use crate::ocr_api::{OcrProvider, OcrRequest, RemoteOcrApi};
use anyhow::{Context, Result, anyhow, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

const CHI_SIM: &str = "chi_sim.traineddata";
const CHI_SIM_URLS: [&str; 2] = [
    "https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/main/chi_sim.traineddata",
    "https://cdn.jsdelivr.net/gh/tesseract-ocr/tessdata_fast@main/chi_sim.traineddata",
];

static CHI_DOWNLOAD_ATTEMPTED: AtomicBool = AtomicBool::new(false);

/// Directory holding WayPin-managed Tesseract language data.
pub fn tessdata_dir() -> PathBuf {
    crate::config::data_dir().join("tessdata")
}

/// Whether the active OCR backend is available: a configured OCR API with
/// `curl` present, otherwise the local `tesseract` executable.
pub fn available() -> bool {
    if RemoteOcrApi::from_config(&crate::config::Config::load()).is_some() {
        return crate::ocr_api::curl_available();
    }
    tesseract_available()
}

fn tesseract_available() -> bool {
    Command::new("tesseract")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn system_tessdata_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(p) = std::env::var_os("TESSDATA_PREFIX") {
        let p = PathBuf::from(p);
        if p.file_name().map(|n| n == "tessdata").unwrap_or(false) {
            dirs.push(p);
        } else {
            dirs.push(p.join("tessdata"));
        }
    }
    if let Ok(rd) = std::fs::read_dir("/usr/share/tesseract-ocr") {
        let mut vers: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path().join("tessdata")))
            .filter(|p| p.is_dir())
            .collect();
        vers.sort();
        vers.reverse();
        dirs.extend(vers);
    }
    dirs.push(PathBuf::from("/usr/share/tessdata"));
    dirs.push(PathBuf::from("/usr/local/share/tessdata"));
    dirs
}

/// Symlink (preferred) or copy `src` to `target`; returns success.
fn place_file(src: &Path, target: &Path) -> bool {
    if target.is_file() {
        return true;
    }
    if std::fs::symlink_metadata(target).is_ok() {
        let _ = std::fs::remove_file(target);
    }
    if std::os::unix::fs::symlink(src, target).is_ok() {
        return target.is_file();
    }
    std::fs::copy(src, target).is_ok() && target.is_file()
}

fn place_from_system(target: &Path, name: &str, sys_dirs: &[PathBuf]) -> bool {
    for d in sys_dirs {
        let src = d.join(name);
        if src.is_file() && place_file(&src, target) {
            return true;
        }
    }
    false
}

/// Make sure the managed tessdata dir carries the `configs/tsv` file (and the
/// rest of the config sets). Without it, `tesseract ... tsv` fails with
/// `read_params_file: Can't open tsv` when `--tessdata-dir` points here, and
/// word boxes are unavailable to the privacy redaction scanner.
fn ensure_tsv_config(dir: &Path, sys_dirs: &[PathBuf]) {
    let configs = dir.join("configs");
    let tsv = configs.join("tsv");
    if tsv.is_file() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&configs) {
        log::warn!("ocr: creating {} failed: {e}", configs.display());
        return;
    }
    // Output configs live under `<tessdata>/configs/`, not the tessdata root.
    let mut placed = false;
    for d in sys_dirs {
        let src = d.join("configs").join("tsv");
        if src.is_file() && place_file(&src, &tsv) {
            placed = true;
            break;
        }
    }
    if placed {
        // Copy the sibling configs too so pdf/alto/hocr keep working.
        for name in ["pdf", "alto", "hocr", "txt"] {
            let target = configs.join(name);
            if !target.is_file() {
                for d in sys_dirs {
                    let src = d.join("configs").join(name);
                    if src.is_file() && place_file(&src, &target) {
                        break;
                    }
                }
            }
        }
        log::info!("ocr: tesseract output configs staged in {}", dir.display());
    } else {
        log::warn!("ocr: no system configs/tsv found; TSV output may be unavailable");
    }
}

/// Download `chi_sim.traineddata` from the tessdata_fast mirrors atomically.
fn download_chi_sim(dest: &Path) -> Result<()> {
    let has_curl = Command::new("curl")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !has_curl {
        bail!("未找到 curl");
    }
    let tmp = dest.with_extension(format!("part.{}", std::process::id()));
    let mut last_err = String::from("no mirror tried");
    for url in CHI_SIM_URLS {
        let _ = std::fs::remove_file(&tmp);
        let out = Command::new("curl")
            .args(["-fsSL", "--connect-timeout", "5", "--max-time", "40", "-o"])
            .arg(&tmp)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();
        match out {
            Ok(o) if o.status.success() => {
                let len = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                if len > 500_000 {
                    if let Err(e) = std::fs::rename(&tmp, dest) {
                        let _ = std::fs::remove_file(&tmp);
                        last_err = format!("保存语言包失败: {e}");
                        continue;
                    }
                    return Ok(());
                }
                last_err = format!("语言包过小 ({len} 字节)");
            }
            Ok(o) => {
                let msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                last_err = if msg.is_empty() {
                    format!("curl 退出状态 {}", o.status)
                } else {
                    msg
                };
            }
            Err(e) => last_err = format!("运行 curl 失败: {e}"),
        }
    }
    let _ = std::fs::remove_file(&tmp);
    bail!("{last_err}")
}

/// Ensure the managed tessdata directory has what we can find, attempting a
/// one-time download of Simplified Chinese data if it is not installed.
/// Returns `(tessdata_dir, language_spec)`.
fn prepare_language_data() -> (Option<PathBuf>, String) {
    let dir = tessdata_dir();
    let sys_dirs = system_tessdata_dirs();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("ocr: creating {} failed: {e}", dir.display());
    }
    for name in ["eng.traineddata", "osd.traineddata"] {
        let target = dir.join(name);
        if !target.is_file() {
            place_from_system(&target, name, &sys_dirs);
        }
    }
    ensure_tsv_config(&dir, &sys_dirs);
    let chi = dir.join(CHI_SIM);
    if !chi.is_file() && !place_from_system(&chi, CHI_SIM, &sys_dirs) {
        if !CHI_DOWNLOAD_ATTEMPTED.swap(true, Ordering::SeqCst) {
            log::info!("ocr: downloading chi_sim language data (first run)");
            match download_chi_sim(&chi) {
                Ok(()) => log::info!("ocr: chi_sim language data ready"),
                Err(e) => log::warn!(
                    "ocr: chi_sim download failed ({e:#}); falling back to installed languages"
                ),
            }
        }
    }

    let mut langs: Vec<&str> = Vec::new();
    if chi.is_file() {
        langs.push("chi_sim");
    }
    if dir.join("eng.traineddata").is_file() {
        langs.push("eng");
    }
    if !langs.is_empty() {
        return (Some(dir), langs.join("+"));
    }

    // Managed directory unusable (e.g. read-only home): try system dirs as-is.
    for d in &sys_dirs {
        let mut l = Vec::new();
        if d.join(CHI_SIM).is_file() {
            l.push("chi_sim");
        }
        if d.join("eng.traineddata").is_file() {
            l.push("eng");
        }
        if !l.is_empty() {
            return (Some(d.clone()), l.join("+"));
        }
    }
    (None, "eng".to_string())
}

/// Normalize Tesseract's stdout for clipboard delivery: strip trailing
/// whitespace per line, drop leading/trailing blank lines, collapse runs of
/// blank lines, keep intentional indentation and paragraph breaks.
pub fn clean_text(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = Vec::new();
    let mut prev_blank = false;
    for line in normalized.lines() {
        let l = line.trim_end();
        if l.trim().is_empty() {
            if lines.is_empty() || prev_blank {
                continue;
            }
            lines.push(String::new());
            prev_blank = true;
        } else {
            lines.push(l.to_string());
            prev_blank = false;
        }
    }
    while lines.last().map(|l| l.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    lines.join("\n")
}

/// One-line notification preview of recognized text.
pub fn preview(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut it = joined.chars();
    let head: String = it.by_ref().take(max_chars).collect();
    if it.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Run Tesseract over PNG bytes using an explicit tessdata dir/language list.
/// Exposed separately so tests can avoid provisioning/downloading language
/// packs and use an installed `eng` directory directly.
pub fn run_tesseract(png: &[u8], dir: Option<&Path>, langs: &str) -> Result<String> {
    if png.is_empty() {
        bail!("图片为空");
    }
    let mut cmd = Command::new("tesseract");
    cmd.arg("-")
        .arg("stdout")
        .arg("-l")
        .arg(langs)
        .arg("--psm")
        .arg("3");
    if let Some(d) = dir {
        cmd.arg("--tessdata-dir").arg(d);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!("未找到 tesseract，请先安装 tesseract-ocr")
        } else {
            anyhow!("启动 tesseract 失败: {e}")
        }
    })?;
    {
        let mut stdin = child.stdin.take().context("打开 tesseract 标准输入失败")?;
        stdin.write_all(png).context("写入 tesseract 输入失败")?;
    }
    let out = child.wait_with_output().context("等待 tesseract 失败")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("未知错误");
        bail!("tesseract 失败: {}", msg.trim());
    }
    Ok(clean_text(&String::from_utf8_lossy(&out.stdout)))
}

/// One word-level recognition result from Tesseract's TSV output, with the
/// bounding box in image pixel coordinates.
#[derive(Debug, Clone)]
pub struct OcrWord {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub conf: f32,
    pub block: i32,
    pub par: i32,
    pub line: i32,
}

/// Run Tesseract and return word-level boxes (TSV output). Empty rows
/// (confidence `-1`) are dropped. Used by the privacy redaction scanner.
pub fn run_tesseract_tsv(png: &[u8]) -> Result<Vec<OcrWord>> {
    if png.is_empty() {
        bail!("图片为空");
    }
    if !tesseract_available() {
        bail!("未找到 tesseract，请先安装 tesseract-ocr");
    }
    let (dir, langs) = prepare_language_data();
    if std::env::var_os("WAYPIN_REDACT_DEBUG").is_some() {
        eprintln!("tsv debug: dir={dir:?} langs={langs}");
    }
    // NOTE: `--tessdata-dir` must come before the trailing `tsv` config-file
    // argument, otherwise languages load from the system tessdata first.
    let mut cmd = Command::new("tesseract");
    cmd.arg("-").arg("stdout");
    if let Some(d) = dir {
        cmd.arg("--tessdata-dir").arg(d);
    }
    cmd.arg("-l")
        .arg(&langs)
        .arg("--psm")
        .arg("3")
        .arg("tsv");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow!("启动 tesseract 失败: {e}"))?;
    {
        let mut stdin = child.stdin.take().context("打开 tesseract 标准输入失败")?;
        stdin.write_all(png).context("写入 tesseract 输入失败")?;
    }
    let out = child.wait_with_output().context("等待 tesseract 失败")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("未知错误");
        bail!("tesseract 失败: {}", msg.trim());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut words = Vec::new();
    for row in text.lines().skip(1) {
        let cols: Vec<&str> = row.split('\t').collect();
        if cols.len() < 12 || cols[0] != "5" {
            continue;
        }
        let parse = |i: usize| cols[i].trim().parse::<i32>().unwrap_or(0);
        let conf: f32 = cols[10].trim().parse().unwrap_or(-1.0);
        let text = cols[11].trim().to_string();
        if text.is_empty() || conf < 0.0 {
            continue;
        }
        words.push(OcrWord {
            text,
            x: parse(6),
            y: parse(7),
            w: parse(8),
            h: parse(9),
            conf,
            block: parse(2),
            par: parse(3),
            line: parse(4),
        });
    }
    Ok(words)
}

/// Active OCR backend identifier (`tesseract` or `ocr_api`) for status.
pub fn active_backend() -> &'static str {
    if RemoteOcrApi::from_config(&crate::config::Config::load()).is_some() {
        "ocr_api"
    } else {
        "tesseract"
    }
}

struct TesseractProvider;

impl OcrProvider for TesseractProvider {
    fn name(&self) -> &'static str {
        "tesseract"
    }

    fn recognize(&self, req: &OcrRequest<'_>) -> Result<String> {
        recognize_tesseract(req.png)
    }
}

/// Recognize the text in PNG bytes using the configured backend: the reserved
/// external OCR API when `ocr_api_url` / `WAYPIN_OCR_API_URL` is set, otherwise
/// all available managed Tesseract languages (Simplified Chinese + English
/// when present, otherwise English).
pub fn recognize_png(png: &[u8]) -> Result<String> {
    let cfg = crate::config::Config::load();
    let provider: Box<dyn OcrProvider> = match RemoteOcrApi::from_config(&cfg) {
        Some(api) => Box::new(api),
        None => Box::new(TesseractProvider),
    };
    log::debug!("ocr provider: {}", provider.name());
    let req = OcrRequest {
        png,
        lang: cfg.ocr_lang.as_str(),
    };
    let text = provider.recognize(&req)?;
    if text.is_empty() {
        bail!("未识别到文字");
    }
    Ok(text)
}

fn recognize_tesseract(png: &[u8]) -> Result<String> {
    if !tesseract_available() {
        bail!("未找到 tesseract，请先安装 tesseract-ocr");
    }
    let (dir, langs) = prepare_language_data();
    let text = run_tesseract(png, dir.as_deref(), &langs)?;
    if text.is_empty() {
        if langs.contains("chi_sim") {
            bail!("未识别到文字");
        }
        bail!(
            "未识别到文字（中文识别需要 chi_sim 语言包，请安装 tesseract-ocr-chi-sim 或联网重试）"
        );
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cairo::{Context, Format, ImageSurface};

    #[test]
    fn clean_text_keeps_indent_and_collapses_blank_lines() {
        let raw = "\n\n  hello  \r\nworld\r\n\r\n\r\nsecond\t \n\n";
        assert_eq!(clean_text(raw), "  hello\nworld\n\nsecond");
        assert_eq!(clean_text("   \n\n"), "");
    }

    #[test]
    fn preview_collapses_whitespace_and_truncates() {
        assert_eq!(preview("hello\n  world\t!", 40), "hello world !");
        assert_eq!(preview("abcdefghij", 5), "abcde…");
    }

    #[test]
    fn empty_input_is_rejected() {
        assert!(run_tesseract(&[], None, "eng").is_err());
    }

    #[test]
    fn recognizes_rendered_text_when_tesseract_exists() {
        if !available() {
            return;
        }
        let dirs = system_tessdata_dirs();
        let Some(dir) = dirs
            .iter()
            .find(|d| d.join("eng.traineddata").is_file())
            .cloned()
        else {
            return;
        };
        // Opaque white background with two large black lines of text.
        let mut surface = ImageSurface::create(Format::Rgb24, 560, 180).unwrap();
        {
            let ctx = Context::new(&surface).unwrap();
            ctx.set_source_rgb(1.0, 1.0, 1.0);
            ctx.paint().unwrap();
            crate::text::draw_text(
                &ctx,
                "HELLO WAYPIN",
                24.0,
                22.0,
                40.0,
                [0.0, 0.0, 0.0, 1.0],
                false,
            );
            crate::text::draw_text(
                &ctx,
                "OCR TEST 2026",
                24.0,
                92.0,
                40.0,
                [0.0, 0.0, 0.0, 1.0],
                false,
            );
        }
        let frame = crate::frame::Frame::from_cairo(&mut surface).unwrap();
        let png = frame.to_png().unwrap();
        let text = run_tesseract(&png, Some(&dir), "eng").unwrap();
        assert!(text.contains("HELLO"), "ocr text={text:?}");
        assert!(text.contains("2026"), "ocr text={text:?}");
    }
}
