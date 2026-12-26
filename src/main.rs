//! WayPin — a Wayland-native screenshot, annotation and pin tool.

mod annotate;
mod app;
mod capture;
mod clipboard;
mod config;
mod detect;
mod frame;
mod history;
mod history_ui;
mod hotkeys;
mod ipc;
mod mcp;
mod notify;
mod ocr;
mod ocr_api;
mod overlay;
mod picgo;
mod pin;
mod qr;
mod redact;
mod record;
mod save;
mod settings_ui;
mod text;
mod tray;
mod ui;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use config::Config;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(
    name = "waypin",
    version,
    about = "Wayland 原生截图 / 标注 / 贴图 / 取色 / 录屏 / OCR / 二维码识别工具"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 开始截图（框选 + 标注）
    #[command(alias = "snip")]
    Capture,
    /// 贴图：把剪贴板内容或指定图片文件贴到屏幕上
    Pin {
        /// 图片文件路径；省略则使用剪贴板
        file: Option<String>,
    },
    /// 文字识别（OCR）：识别图片文件或剪贴板图片里的文字并输出
    #[command(alias = "recognize")]
    Ocr {
        /// 图片文件路径；省略则识别剪贴板里的图片
        file: Option<String>,
    },
    /// 识别二维码：解码图片文件或剪贴板图片里的二维码并输出内容
    Qr {
        /// 图片文件路径；省略则识别剪贴板里的图片
        file: Option<String>,
        /// 以 JSON 输出（含二维码位置与版本）
        #[arg(long)]
        json: bool,
        /// 识别到 http/https 链接后用浏览器打开（默认使用配置 qr_open_cmd，默认 xdg-open）
        #[arg(long)]
        open: bool,
    },
    /// 上传图片到 PicGo 图床（HTTP 服务优先，失败回退 PicGo-Core CLI），输出链接并复制
    Upload {
        /// 图片文件路径；省略则上传剪贴板里的图片
        file: Option<String>,
        /// 复制到剪贴板的链接格式：auto | url | markdown | html（默认 auto，跟随配置/PicGo）
        #[arg(long = "format", default_value = "auto")]
        format: String,
        /// 只输出链接，不写入剪贴板
        #[arg(long)]
        no_copy: bool,
    },
    /// 取色器：放大镜取色并复制 HEX + RGBA
    #[command(alias = "pick")]
    PickColor,
    /// 录制屏幕（XDG Portal ScreenCast + PipeWire + ffmpeg；前台阻塞，Ctrl+C 结束）
    Record {
        /// 输出文件路径（默认按配置 record_dir / record_format 生成；扩展名 .mp4/.webm/.gif 决定格式）
        #[arg(long, short)]
        output: Option<String>,
        /// 容器格式：mp4 | webm | gif（默认跟随配置或输出扩展名）
        #[arg(long)]
        format: Option<String>,
        /// 帧率 1–120（默认跟随配置 record_fps，30）
        #[arg(long)]
        fps: Option<u32>,
        /// 录制时长（秒）；省略则录制到 Ctrl+C / --stop / 再次按录制快捷键
        #[arg(long)]
        duration: Option<f64>,
        /// 裁剪区域 X,Y,W,H（逻辑工作区坐标，例如 100,100,1280,720）
        #[arg(long)]
        region: Option<String>,
        /// 不在视频中嵌入鼠标指针
        #[arg(long)]
        no_cursor: bool,
        /// 停止正在进行的录制（守护进程录制走 IPC；独立 waypin record 走 PID 信号）
        #[arg(long)]
        stop: bool,
    },
    /// 打开历史记录
    History,
    /// 打开 WaySetting 设置窗口
    Settings,
    /// 前台运行守护进程（托盘 + 全局快捷键 + IPC）
    Daemon,
    /// 运行 MCP stdio 服务（供 AI agent 调用）
    Mcp,
    /// 在后台启动守护进程
    Start,
    /// 停止守护进程
    Stop,
    /// 安装 .desktop 文件（KWin ScreenShot2 授权需要）并刷新 KDE 缓存
    InstallDesktop,
    /// 诊断运行环境
    Doctor,
    /// 打印当前配置文件
    Config,
    /// 开机自启：on / off
    Autostart { state: String },
    /// 调试：立即截取整个工作区并保存为 PNG（不经过 daemon）
    #[command(hide = true)]
    CaptureTo { path: String },
    /// 调试：向守护进程发送贴图修补测试指令
    #[command(hide = true)]
    Debug { args: Vec<String> },
    /// 隐私打码扫描：识别图片文件里的敏感信息（本地 OCR + 规则），输出遮挡框
    RedactScan {
        /// 图片文件路径；省略则扫描剪贴板里的图片
        file: Option<String>,
    },
    /// 内部：剪贴板持有助手（由 CLI 上传在独立会话中启动）
    #[command(name = "__clipboard-hold-text", hide = true)]
    ClipboardHoldText,
}

fn main() {
    let cli = Cli::parse();
    let cmd = cli.command.unwrap_or(Commands::Capture);
    if let Err(e) = run(cmd) {
        eprintln!("waypin: {e:#}");
        std::process::exit(1);
    }
}

fn init_logging() {
    let _ = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,zbus=warn,tracing=warn,sctk=warn"),
    )
    .format_timestamp_millis()
    .try_init();
}

fn run(cmd: Commands) -> Result<()> {
    match cmd {
        Commands::Capture => send_or_start("capture"),
        Commands::Pin { file } => match file {
            Some(f) => {
                let abs =
                    std::fs::canonicalize(&f).with_context(|| format!("找不到图片文件: {f}"))?;
                send_or_start(&format!("pin-file {}", abs.display()))
            }
            None => send_or_start("pin-clipboard"),
        },
        Commands::Ocr { file } => run_ocr_cli(file),
        Commands::Qr { file, json, open } => run_qr_cli(file, json, open),
        Commands::Upload {
            file,
            format,
            no_copy,
        } => run_upload_cli(file, &format, no_copy),
        Commands::Record {
            output,
            format,
            fps,
            duration,
            region,
            no_cursor,
            stop,
        } => run_record_cli(output, format, fps, duration, region, no_cursor, stop),
        Commands::PickColor => send_or_start("pick-color"),
        Commands::History => send_or_start("history"),
        Commands::Settings => send_or_start("settings"),
        Commands::Daemon => run_daemon_foreground(),
        Commands::Mcp => mcp::run_stdio(),
        Commands::Start => {
            if ipc::is_running() {
                println!("WayPin 守护进程已在运行");
                return Ok(());
            }
            start_daemon_detached()?;
            wait_for_daemon(100)?;
            println!("WayPin 守护进程已启动");
            Ok(())
        }
        Commands::Stop => {
            if !ipc::is_running() {
                println!("WayPin 守护进程未运行");
                return Ok(());
            }
            match ipc::send("quit") {
                Ok(_) => {
                    println!("WayPin 已停止");
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        Commands::InstallDesktop => install_desktop(),
        Commands::Doctor => doctor(),
        Commands::Config => {
            let path = config::config_path();
            let mut cfg = Config::load();
            if !cfg.ocr_api_key.is_empty() {
                cfg.ocr_api_key = "********".into();
            }
            if !cfg.picgo_secret.is_empty() {
                cfg.picgo_secret = "********".into();
            }
            println!("# {}", path.display());
            println!("{}", toml::to_string_pretty(&cfg)?);
            Ok(())
        }
        Commands::CaptureTo { path } => {
            init_logging();
            let (frame, backend) = capture::capture_and_report()?;
            frame.save(std::path::Path::new(&path), "png", 100)?;
            println!(
                "backend={backend:?} size={}x{} saved={path}",
                frame.width, frame.height
            );
            Ok(())
        }
        Commands::Debug { args } => send_or_start(&format!("debug {}", args.join(" "))),
        Commands::RedactScan { file } => run_redact_scan_cli(file),
        Commands::ClipboardHoldText => clipboard::hold_text_from_stdin(),
        Commands::Autostart { state } => {
            let on = match state.as_str() {
                "on" | "1" | "true" | "enable" => true,
                "off" | "0" | "false" | "disable" => false,
                _ => bail!("用法: waypin autostart on|off"),
            };
            let v = config::set_autostart(on)?;
            println!("开机自启: {}", if v { "已开启" } else { "已关闭" });
            Ok(())
        }
    }
}

struct RecordPidGuard(std::path::PathBuf);

impl Drop for RecordPidGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Standalone screen recording (`waypin record`): blocks in the foreground
/// until the duration expires, Ctrl+C/SIGTERM arrives, or `--stop` fires.
fn run_record_cli(
    output: Option<String>,
    format: Option<String>,
    fps: Option<u32>,
    duration: Option<f64>,
    region: Option<String>,
    no_cursor: bool,
    stop: bool,
) -> Result<()> {
    init_logging();
    if stop {
        let mut signaled = false;
        let pid_path = record::record_pid_path();
        if let Ok(text) = std::fs::read_to_string(&pid_path) {
            if let Ok(pid) = text.trim().parse::<i32>() {
                if pid > 1 && unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
                    signaled = true;
                }
            }
        }
        if ipc::is_running() {
            let _ = ipc::send("record-stop");
            signaled = true;
        }
        if signaled {
            println!("已请求停止录制");
            return Ok(());
        }
        println!("没有正在进行的录制");
        return Ok(());
    }

    let cfg = Config::load();
    let fmt = match format.as_deref() {
        Some(f) => record::RecordFormat::parse(f)
            .ok_or_else(|| anyhow::anyhow!("不支持的录制格式: {f}（可选 mp4 | webm | gif）"))?,
        None => match output.as_deref() {
            Some(p) => record::RecordFormat::from_path(std::path::Path::new(p))
                .unwrap_or_else(|| record::RecordFormat::from_config(&cfg.record_format)),
            None => record::RecordFormat::from_config(&cfg.record_format),
        },
    };
    let out_path = match output {
        Some(p) => config::expand_tilde(&p),
        None => {
            let dir = cfg.record_dir_path();
            let stem = chrono::Local::now()
                .format(&cfg.filename_template)
                .to_string();
            let mut candidate = dir.join(format!("{stem}.{}", fmt.ext()));
            let mut n = 1;
            while candidate.exists() {
                candidate = dir.join(format!("{stem}_{n}.{}", fmt.ext()));
                n += 1;
            }
            candidate
        }
    };
    let mut opts = record::RecordOptions::new(out_path.clone(), fmt);
    opts.fps = fps.unwrap_or(cfg.record_fps).clamp(1, record::MAX_FPS);
    opts.duration = duration;
    opts.region = match region {
        Some(r) => Some(record::parse_region(&r)?),
        None => None,
    };
    opts.cursor = !no_cursor;

    record::install_signal_handlers();
    let pid_path = record::record_pid_path();
    if let Some(parent) = pid_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&pid_path, format!("{}\n", std::process::id()));
    let _pid_guard = RecordPidGuard(pid_path);

    eprintln!(
        "准备录制 {}（{} fps，{}）→ {}",
        fmt.label(),
        opts.fps,
        match opts.duration {
            Some(d) => format!("{d:.1} 秒"),
            None => "按 Ctrl+C 或 waypin record --stop 停止".into(),
        },
        out_path.display()
    );
    let sum = match record::record_blocking(&opts) {
        Ok(sum) => sum,
        Err(e) if format!("{e:#}").contains("录制已取消") => {
            println!("已取消录制");
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    println!(
        "已保存 {}（{}，{}×{}，{} fps，{:.2} 秒，{} 帧，丢弃 {}）",
        sum.output.display(),
        sum.format.label(),
        sum.width,
        sum.height,
        sum.fps,
        sum.elapsed,
        sum.frames,
        sum.dropped
    );
    Ok(())
}

/// CLI text recognition: run Tesseract directly on an image file or the
/// clipboard image and print the recognized text to stdout.
fn run_ocr_cli(file: Option<String>) -> Result<()> {
    init_logging();
    let frame = match file {
        Some(f) => {
            let abs = std::fs::canonicalize(&f).with_context(|| format!("找不到图片文件: {f}"))?;
            frame::Frame::from_file(&abs)
                .with_context(|| format!("读取图片失败: {}", abs.display()))?
        }
        None => clipboard::paste_image_frame()
            .context("剪贴板里没有可识别的图片（或传入图片文件路径）")?,
    };
    let png = frame.to_png().context("编码图片失败")?;
    let text = ocr::recognize_png(&png).context("文字识别失败")?;
    println!("{text}");
    Ok(())
}

/// CLI QR recognition: decode QR codes from an image file or clipboard image.
fn run_qr_cli(file: Option<String>, json: bool, open: bool) -> Result<()> {
    init_logging();
    let frame = match file {
        Some(f) => {
            let abs = std::fs::canonicalize(&f).with_context(|| format!("找不到图片文件: {f}"))?;
            frame::Frame::from_file(&abs)
                .with_context(|| format!("读取图片失败: {}", abs.display()))?
        }
        None => clipboard::paste_image_frame()
            .context("剪贴板里没有可识别的图片（或传入图片文件路径）")?,
    };
    let hits = qr::scan_frame(&frame);
    if hits.is_empty() {
        bail!("未识别到二维码");
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&hits)?);
    } else {
        for h in &hits {
            println!("{}", h.text);
        }
    }
    if open {
        let cfg = Config::load();
        let opener = if cfg.qr_open_cmd.trim().is_empty() {
            "xdg-open".to_string()
        } else {
            cfg.qr_open_cmd.clone()
        };
        let (opened, errors) = qr::open_hits(&hits, &opener);
        if opened.is_empty() && errors.is_empty() {
            eprintln!("未找到可打开的 http/https 链接");
        }
        for e in errors {
            eprintln!("打开链接失败: {e}");
        }
    }
    Ok(())
}

/// CLI upload: run PicGo synchronously, print URL / Markdown / HTML links and
/// copy the selected format to the clipboard.
fn run_upload_cli(file: Option<String>, format: &str, no_copy: bool) -> Result<()> {
    init_logging();
    let cfg = Config::load();
    let mut settings = picgo::PicgoSettings::from_config(&cfg);
    let fmt = format.trim().to_ascii_lowercase();
    match fmt.as_str() {
        "" | "auto" => {}
        "url" | "markdown" | "html" => settings.copy_format = fmt,
        other => bail!("--format 只能是 auto、url、markdown 或 html，收到 {other}"),
    }
    // Upload the original file / clipboard bytes verbatim so GIF animations
    // (and original PNG/JPEG/WebP encodings) are preserved.
    let res = if let Some(f) = file {
        let abs = std::fs::canonicalize(&f).with_context(|| format!("找不到图片文件: {f}"))?;
        // Validate that it is a decodable image before uploading.
        frame::Frame::from_file(&abs)
            .with_context(|| format!("读取图片失败: {}", abs.display()))?;
        picgo::upload_file_with_settings(&settings, &abs).context("上传失败")?
    } else {
        let (bytes, mime) = clipboard::paste_image_raw()
            .context("剪贴板里没有可上传的图片（或传入图片文件路径）")?;
        if bytes.is_empty() {
            bail!("剪贴板图片为空");
        }
        let ext = clipboard::ext_for_mime(&mime);
        picgo::upload_bytes_with_settings(&settings, &bytes, ext).context("上传失败")?
    };
    println!("URL: {}", res.urls.join("\n"));
    println!("Markdown: {}", res.markdown);
    println!("HTML: {}", res.html);
    if !no_copy {
        let text = picgo::copy_text_for_settings(&settings, &res);
        clipboard::copy_text_detached(&text).context("写入剪贴板失败")?;
        eprintln!(
            "已复制 {} 格式到剪贴板（{}，{} ms）",
            picgo::resolve_copy_format(&settings).label(),
            res.backend,
            res.elapsed_ms
        );
    }
    Ok(())
}

/// CLI privacy scan: run the local OCR + rule engine on an image and print
/// the redaction rectangles as JSON.
fn run_redact_scan_cli(file: Option<String>) -> Result<()> {
    init_logging();
    let png = match file {
        Some(f) => {
            let abs = std::fs::canonicalize(&f)
                .with_context(|| format!("找不到图片文件: {f}"))?;
            frame::Frame::from_file(&abs)
                .with_context(|| format!("读取图片失败: {}", abs.display()))?
                .to_png()?
        }
        None => clipboard::paste_image_frame()
            .context("剪贴板里没有可扫描的图片（或传入图片文件路径）")?
            .to_png()?,
    };
    let hits = redact::scan_png(&png).context("扫描失败")?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "count": hits.len(),
            "hits": hits,
        }))?
    );
    Ok(())
}

/// Send a command to the daemon, starting it in the background if needed.
pub(crate) fn send_or_start(cmd: &str) -> Result<()> {
    if !ipc::is_running() {
        start_daemon_detached()?;
        wait_for_daemon(150)?;
    }
    let reply = ipc::send(cmd)?;
    log::debug!("ipc reply: {reply}");
    Ok(())
}

fn wait_for_daemon(tries: usize) -> Result<()> {
    for _ in 0..tries {
        if ipc::is_running() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!(
        "守护进程未能启动，查看日志: {}",
        config::daemon_log_path().display()
    );
}

/// Spawn `waypin daemon` in a new session with logs redirected to a file.
fn start_daemon_detached() -> Result<()> {
    let exe = config::current_exe();
    let log_path = config::daemon_log_path();
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }

    // Prefer a systemd user service named `app-waypin.service`: the XDG portal
    // derives the application id from the systemd unit (`app-<id>.service`), so
    // this is what makes KDE treat us as "waypin" (own shortcut bindings and
    // desktop-entry authorization) instead of inheriting the caller's app id.
    let has_systemd = Command::new("systemd-run")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if has_systemd && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
        let out = Command::new("systemd-run")
            .args([
                "--user",
                "--unit=app-waypin",
                "--collect",
                "--service-type=simple",
                "--description=WayPin screenshot and pin daemon",
            ])
            .arg(format!(
                "--setenv=RUST_LOG={}",
                std::env::var("RUST_LOG")
                    .unwrap_or_else(|_| "info,zbus=warn,tracing=warn,sctk=warn".into())
            ))
            .arg(&exe)
            .arg("daemon")
            .stdin(Stdio::null())
            .output();
        if let Ok(o) = out {
            if o.status.success() {
                log::debug!("started daemon via systemd-run (app-waypin.service)");
                return Ok(());
            }
            log::warn!(
                "systemd-run failed ({}); falling back to direct spawn",
                String::from_utf8_lossy(&o.stderr).trim()
            );
        }
    }

    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("打开日志文件 {}", log_path.display()))?;
    let log_err = log.try_clone().context("复制日志文件句柄")?;
    let mut cmd = Command::new(&exe);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    unsafe {
        cmd.pre_exec(|| {
            // Detach from the controlling terminal and process group.
            libc::setsid();
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("启动 {}", exe.display()))?;
    log::debug!("spawned daemon pid {}", child.id());
    Ok(())
}

fn run_daemon_foreground() -> Result<()> {
    init_logging();
    if ipc::is_running() {
        bail!("WayPin 守护进程已经在运行");
    }
    let cfg = Config::load();
    log::info!(
        "waypin {} starting daemon (config: {})",
        env!("CARGO_PKG_VERSION"),
        config::config_path().display()
    );

    let result = app::run_daemon(cfg.clone(), |tx| {
        // IPC server: commands from CLI invocations.
        let ipc_tx = tx.clone();
        let on_ipc = move |cmd: String| {
            let _ = ipc_tx.send(cmd);
        };
        if let Err(e) = ipc::spawn_server(on_ipc) {
            log::error!("IPC server failed: {e:#}");
        }

        // Tray icon.
        let tray_tx = tx.clone();
        let on_tray: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |cmd: &str| {
            let _ = tray_tx.send(cmd.to_string());
        });
        match tray::spawn(on_tray.clone()) {
            Ok(_handle) => {
                // Keep the ksni handle alive for the lifetime of the process.
                std::mem::forget(_handle);
                log::info!("tray icon registered");
            }
            Err(e) => log::warn!("tray unavailable: {e:#}"),
        }

        // Global shortcuts through the XDG portal.
        let hk_tx = tx.clone();
        let on_hk: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |cmd: &str| {
            // Tag global-shortcut activations so the app can ignore them while
            // the WaySetting hotkey recorder is capturing keys.
            let _ = hk_tx.send(format!("hotkey:{cmd}"));
        });
        hotkeys::spawn(cfg.clone(), on_hk);
    });
    ipc::cleanup();
    if let Err(e) = result {
        log::error!("daemon exited with error: {e:#}");
        return Err(e);
    }
    log::info!("daemon stopped");
    Ok(())
}

fn desktop_dir() -> std::path::PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("~/.local/share"))
        .join("applications")
}

fn install_desktop() -> Result<()> {
    let exe = config::current_exe();
    let dir = desktop_dir();
    std::fs::create_dir_all(&dir)?;
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=WayPin\n\
         Name[zh_CN]=WayPin 截图贴图\n\
         Comment=Wayland-native screenshot, annotation and pin tool\n\
         Exec=\"{}\" capture\n\
         Icon=waypin\n\
         Terminal=false\n\
         NoDisplay=true\n\
         Categories=Utility;\n\
         StartupNotify=false\n\
         X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2\n\
         X-KDE-StartupNotify=false\n",
        exe.display()
    );
    let path = dir.join("waypin.desktop");
    std::fs::write(&path, content).with_context(|| format!("写入 {}", path.display()))?;
    println!("已安装 {}", path.display());
    println!("Exec = \"{}\" capture", exe.display());

    // Refresh KDE's service cache so KWin sees the authorization immediately.
    let mut refreshed = false;
    for tool in ["kbuildsycoca6", "kbuildsycoca5"] {
        match Command::new(tool)
            .arg("--noincremental")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(s) if s.success() => {
                println!("已运行 {tool} --noincremental");
                refreshed = true;
                break;
            }
            _ => {}
        }
    }
    if !refreshed {
        println!(
            "提示: 未找到 kbuildsycoca6，可手动执行 `kbuildsycoca6 --noincremental` 或注销重登"
        );
    }
    Ok(())
}

fn doctor() -> Result<()> {
    let mut out = std::io::stdout();
    let exe = config::current_exe();
    writeln!(out, "WayPin {} 诊断", env!("CARGO_PKG_VERSION"))?;
    writeln!(out, "可执行文件: {}", exe.display())?;
    writeln!(out, "配置文件: {}", config::config_path().display())?;
    writeln!(
        out,
        "守护进程: {}",
        if ipc::is_running() {
            "运行中"
        } else {
            "未运行"
        }
    )?;
    for key in [
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "WAYLAND_DISPLAY",
        "KDE_FULL_SESSION",
    ] {
        writeln!(
            out,
            "{key} = {}",
            std::env::var(key).unwrap_or_else(|_| "(未设置)".into())
        )?;
    }

    // Desktop file / KWin authorization check.
    let dpath = desktop_dir().join("waypin.desktop");
    if dpath.exists() {
        let s = std::fs::read_to_string(&dpath).unwrap_or_default();
        let restricted = s.lines().any(|l| {
            l.starts_with("X-KDE-DBUS-Restricted-Interfaces=")
                && l.contains("org.kde.KWin.ScreenShot2")
        });
        let exec_ok = s
            .lines()
            .find_map(|l| l.strip_prefix("Exec="))
            .map(|v| {
                let first = v
                    .trim()
                    .trim_matches('"')
                    .split('"')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let first = if first.contains(' ') && !v.trim().starts_with('"') {
                    v.trim().split_whitespace().next().unwrap_or("").to_string()
                } else {
                    first
                };
                std::fs::canonicalize(&first).ok() == Some(exe.clone())
            })
            .unwrap_or(false);
        writeln!(
            out,
            "desktop 文件: {}（RestrictedInterfaces={}, Exec 匹配={}）",
            dpath.display(),
            restricted,
            exec_ok
        )?;
        if !(restricted && exec_ok) {
            writeln!(out, "  → 请运行 `waypin install-desktop` 修复")?;
        }
    } else {
        writeln!(
            out,
            "desktop 文件: 未安装 → 请运行 `waypin install-desktop`"
        )?;
    }

    // External tools.
    for tool in [
        "wl-copy",
        "wl-paste",
        "tesseract",
        "ffmpeg",
        "kbuildsycoca6",
        "kscreen-doctor",
        "gdbus",
    ] {
        let ok = Command::new("sh")
            .arg("-c")
            .arg(format!("command -v {tool} >/dev/null 2>&1"))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        writeln!(out, "工具 {tool}: {}", if ok { "可用" } else { "缺失" })?;
    }

    writeln!(out, "录屏 ffmpeg: {}", record::ffmpeg_report())?;

    // Output layout (best effort).
    if let Ok(o) = Command::new("kscreen-doctor").arg("-o").output() {
        if o.status.success() {
            let s = String::from_utf8_lossy(&o.stdout);
            writeln!(out, "--- 显示器 (kscreen-doctor -o) ---")?;
            for line in s.lines().take(40) {
                writeln!(out, "{line}")?;
            }
        }
    }

    // Config summary.
    let cfg = Config::load();
    writeln!(
        out,
        "配置: 格式={} 保存目录={} 历史上限={} 主题={}",
        cfg.format,
        cfg.save_dir_path().display(),
        cfg.history_limit,
        cfg.theme
    )?;
    writeln!(
        out,
        "录屏配置: 格式={} 帧率={} 目录={} 热键={}",
        cfg.record_format,
        cfg.record_fps,
        cfg.record_dir_path().display(),
        cfg.hotkey_record
    )?;
    Ok(())
}
