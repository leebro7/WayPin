//! Model Context Protocol (MCP) server over stdio.
//!
//! Exposes WayPin's desktop capabilities as MCP tools so AI agents can take
//! screenshots, OCR text, sample colors, pin images, inspect history and
//! trigger interactive UI actions. `stdout` carries only newline-delimited
//! JSON-RPC messages; logs go to `stderr`.

use crate::clipboard;
use crate::config::{self, Config};
use crate::frame::Frame;
use crate::history;
use crate::ocr;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};

const DEFAULT_MAX_DIMENSION: u32 = 1600;
const SUPPORTED_PROTOCOLS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];
const LATEST_PROTOCOL: &str = "2025-06-18";

#[derive(Clone, Copy, Debug)]
struct Region {
    x: i64,
    y: i64,
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoordinateSpace {
    /// Coordinates relative to the full-workspace screenshot (top-left 0,0).
    Screenshot,
    /// Absolute desktop logical coordinates (compositor workspace bounds).
    Absolute,
}

/// Maps between full-workspace screenshot pixels and absolute desktop
/// logical coordinates using the compositor output layout.
#[derive(Clone, Copy, Debug)]
struct CoordinateTransform {
    origin_x: f64,
    origin_y: f64,
    logical_w: f64,
    logical_h: f64,
    frame_w: f64,
    frame_h: f64,
}

impl CoordinateTransform {
    fn from_frame(frame: &Frame) -> Self {
        let (origin_x, origin_y, logical_w, logical_h) = crate::capture::workspace_layout()
            .filter(|(_, _, w, h)| *w > 0 && *h > 0)
            .map(|(x, y, w, h)| (x as f64, y as f64, w as f64, h as f64))
            .unwrap_or((0.0, 0.0, frame.width as f64, frame.height as f64));
        Self {
            origin_x,
            origin_y,
            logical_w,
            logical_h,
            frame_w: frame.width.max(1) as f64,
            frame_h: frame.height.max(1) as f64,
        }
    }

    #[cfg(test)]
    fn synthetic(
        origin_x: f64,
        origin_y: f64,
        logical_w: f64,
        logical_h: f64,
        frame_w: f64,
        frame_h: f64,
    ) -> Self {
        Self {
            origin_x,
            origin_y,
            logical_w,
            logical_h,
            frame_w,
            frame_h,
        }
    }

    /// Full-screenshot pixel coordinate -> absolute desktop logical coordinate.
    fn frame_to_absolute(&self, fx: f64, fy: f64) -> (f64, f64) {
        (
            self.origin_x + fx * self.logical_w / self.frame_w,
            self.origin_y + fy * self.logical_h / self.frame_h,
        )
    }

    /// Absolute desktop logical coordinate -> full-screenshot pixel coordinate.
    fn absolute_to_frame(&self, ax: f64, ay: f64) -> (f64, f64) {
        (
            (ax - self.origin_x) * self.frame_w / self.logical_w,
            (ay - self.origin_y) * self.frame_h / self.logical_h,
        )
    }

    /// Logical units per screenshot pixel for x and y.
    fn logical_per_frame(&self) -> (f64, f64) {
        (self.logical_w / self.frame_w, self.logical_h / self.frame_h)
    }

    /// Resolve a requested region into full-screenshot pixel coordinates.
    fn resolve_region(&self, r: &Region, space: CoordinateSpace) -> Result<Region> {
        match space {
            CoordinateSpace::Screenshot => Ok(*r),
            CoordinateSpace::Absolute => {
                let (fx0, fy0) = self.absolute_to_frame(r.x as f64, r.y as f64);
                let (fx1, fy1) = self
                    .absolute_to_frame(r.x as f64 + r.width as f64, r.y as f64 + r.height as f64);
                let x0 = fx0.floor() as i64;
                let y0 = fy0.floor() as i64;
                let x1 = fx1.ceil() as i64;
                let y1 = fy1.ceil() as i64;
                if x1 <= x0 || y1 <= y0 {
                    bail!("region 转换到截图坐标后为空");
                }
                Ok(Region {
                    x: x0,
                    y: y0,
                    width: (x1 - x0) as u32,
                    height: (y1 - y0) as u32,
                })
            }
        }
    }

    /// Resolve a requested point into a full-screenshot pixel index.
    fn point_to_frame_index(&self, x: i64, y: i64, space: CoordinateSpace) -> (i64, i64) {
        match space {
            CoordinateSpace::Screenshot => (x, y),
            CoordinateSpace::Absolute => {
                let (fx, fy) = self.absolute_to_frame(x as f64, y as f64);
                (fx.floor() as i64, fy.floor() as i64)
            }
        }
    }
}

fn clean_number(v: f64) -> Value {
    let rounded = (v * 1_000_000.0).round() / 1_000_000.0;
    if (rounded - rounded.round()).abs() < 1e-9 {
        json!(rounded.round() as i64)
    } else {
        json!(rounded)
    }
}

fn point_json(x: f64, y: f64) -> Value {
    json!({"x": clean_number(x), "y": clean_number(y)})
}

fn parse_coordinate_space(args: &Value, default: CoordinateSpace) -> Result<CoordinateSpace> {
    match get_str(args, "coordinate_space")? {
        None => Ok(default),
        Some("screenshot") => Ok(CoordinateSpace::Screenshot),
        Some("absolute") => Ok(CoordinateSpace::Absolute),
        Some(other) => bail!("参数 coordinate_space 只能是 screenshot 或 absolute，收到 {other:?}"),
    }
}

/// Run the MCP stdio loop until stdin closes.
pub fn run_stdio() -> Result<()> {
    // stdout is the JSON-RPC transport; env_logger writes to stderr by default.
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn"))
        .format_timestamp_millis()
        .try_init();

    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                let raw = line.trim();
                if raw.is_empty() {
                    continue;
                }
                let msg: Value = match serde_json::from_str(raw) {
                    Ok(v) => v,
                    Err(e) => {
                        let resp =
                            error_response(Value::Null, -32700, &format!("Parse error: {e}"));
                        write_message(&mut writer, &resp)?;
                        continue;
                    }
                };
                if let Some(resp) = handle_message(&msg) {
                    write_message(&mut writer, &resp)?;
                }
            }
            Err(e) => {
                log::warn!("mcp stdin read failed: {e}");
                break;
            }
        }
    }
    Ok(())
}

fn write_message<W: Write>(writer: &mut W, msg: &Value) -> Result<()> {
    let text = serde_json::to_string(msg)?;
    writeln!(writer, "{text}").context("写入 MCP 响应失败")?;
    writer.flush().context("刷新 MCP 响应失败")?;
    Ok(())
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
}

fn handle_message(msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return id.map(|id| error_response(id, -32600, "Invalid Request: missing method"));
    };
    let Some(id) = id else {
        // Notifications (e.g. notifications/initialized) never get a reply.
        return None;
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    match dispatch(method, &params) {
        Ok(result) => Some(json!({"jsonrpc": "2.0", "id": id, "result": result})),
        Err((code, message)) => Some(error_response(id, code, &message)),
    }
}

fn dispatch(method: &str, params: &Value) -> std::result::Result<Value, (i64, String)> {
    match method {
        "initialize" => Ok(handle_initialize(params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tool_definitions()})),
        "tools/call" => handle_tools_call(params),
        other => Err((-32601, format!("Method not found: {other}"))),
    }
}

fn handle_initialize(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(LATEST_PROTOCOL);
    let protocol = if SUPPORTED_PROTOCOLS.contains(&requested) {
        requested
    } else {
        LATEST_PROTOCOL
    };
    json!({
        "protocolVersion": protocol,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "waypin", "version": env!("CARGO_PKG_VERSION")},
        "instructions": "WayPin 是 KDE Wayland 桌面的截图 / OCR / 取色 / 贴图工具。坐标分两套：relative（相对截图坐标，以全工作区截图左上角为 (0,0)，单位为逻辑像素）与 absolute（绝对坐标，桌面逻辑坐标）；waypin_screenshot 返回的裁剪图/预览图在 coordinates 中同时给出两套原点、尺寸和换算比例。waypin_screenshot / waypin_ocr 的 region 与 waypin_color_at 的 x/y 默认按 relative 解释，可传 coordinate_space=\"absolute\" 切换；waypin_pin 的 x/y 默认 absolute。图片结果在文本元数据之后以 image content 返回。"
    })
}

fn handle_tools_call(params: &Value) -> std::result::Result<Value, (i64, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((-32602, "tools/call 缺少 name".into()));
    };
    let args = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => return Err((-32602, "tools/call 的 arguments 必须是对象".into())),
    };
    if !tool_definitions().iter().any(|t| t["name"] == name) {
        return Err((-32602, format!("未知工具: {name}")));
    }
    match run_tool(name, &args) {
        Ok(content) => Ok(json!({"content": content, "isError": false})),
        Err(e) => {
            log::warn!("mcp tool {name} failed: {e:#}");
            Ok(json!({
                "content": [{"type": "text", "text": format!("错误: {e:#}")}],
                "isError": true
            }))
        }
    }
}

fn coordinate_space_schema(default: &str) -> Value {
    json!({
        "type": "string",
        "enum": ["screenshot", "absolute"],
        "default": default,
        "description": "坐标空间：screenshot=相对截图坐标（全工作区截图左上角为 (0,0)，逻辑像素）；absolute=绝对坐标（桌面逻辑坐标）。"
    })
}

fn tool_definitions() -> Vec<Value> {
    let region_schema = json!({
        "type": "object",
        "description": "裁剪区域，单位逻辑像素；默认以全工作区截图左上角为原点（相对截图坐标），当调用参数 coordinate_space=absolute 时按桌面绝对坐标解释",
        "properties": {
            "x": {"type": "integer", "description": "左上角 x（相对截图坐标为 >= 0；绝对坐标可为负）"},
            "y": {"type": "integer", "description": "左上角 y（相对截图坐标为 >= 0；绝对坐标可为负）"},
            "width": {"type": "integer", "minimum": 1, "description": "宽度（像素）"},
            "height": {"type": "integer", "minimum": 1, "description": "高度（像素）"}
        },
        "required": ["x", "y", "width", "height"],
        "additionalProperties": false
    });
    vec![
        json!({
            "name": "waypin_screenshot",
            "description": "截取当前整个桌面工作区（或其中的 region），返回图片内容（默认缩放到最长边 1600 的预览）与尺寸元数据；传 path 可将裁剪后的原分辨率图片保存到磁盘。元数据中的 coordinates 同时暴露相对截图坐标（relative）与桌面绝对坐标（absolute）的原点、尺寸，以及返回预览图到这两套坐标的换算比例。用于查看用户当前屏幕、定位界面元素、或为后续 OCR/取色保存证据。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "region": region_schema,
                    "coordinate_space": coordinate_space_schema("screenshot"),
                    "path": {
                        "type": "string",
                        "description": "可选：保存裁剪后原分辨率图片的路径，格式按扩展名（png/jpg/jpeg/webp/bmp）推断，无扩展名补 .png"
                    },
                    "max_dimension": {
                        "type": "integer",
                        "minimum": 0,
                        "default": DEFAULT_MAX_DIMENSION,
                        "description": "返回图片的最长边上限，0 表示原分辨率；保存到 path 的始终是原分辨率"
                    },
                    "include_image": {
                        "type": "boolean",
                        "default": true,
                        "description": "是否附带图片内容块；只要路径和尺寸时可设为 false"
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_ocr",
            "description": "OCR 文字识别，返回识别出的纯文本。三选一：path 识别本地图片文件；region 截取当前屏幕区域后识别；clipboard=true 识别剪贴板里的图片（都不传时默认读剪贴板）。region 默认相对全工作区截图坐标，可用 coordinate_space=absolute 传桌面绝对坐标。不会修改剪贴板。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "本地图片文件路径"},
                    "clipboard": {"type": "boolean", "default": false, "description": "识别剪贴板图片"},
                    "region": region_schema,
                    "coordinate_space": coordinate_space_schema("screenshot")
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_qr",
            "description": "二维码识别：解码图片里的二维码（QR Code），返回二维码内容与图片像素坐标。三选一：path 识别本地图片文件；region 截取当前屏幕区域后识别；clipboard=true 或都不传时识别剪贴板里的图片。全部在本机完成（纯 Rust 解码，无需联网或外部程序）。不会修改剪贴板。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "本地图片文件路径"},
                    "clipboard": {"type": "boolean", "default": false, "description": "识别剪贴板图片"},
                    "region": region_schema,
                    "coordinate_space": coordinate_space_schema("screenshot")
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_color_at",
            "description": "截取当前屏幕并读取指定坐标处的像素颜色，返回 #RRGGBB、#RRGGBBAA、RGB 分量、截图尺寸，以及同一位置的相对截图坐标（relative）和绝对坐标（absolute）。x/y 默认按相对截图坐标解释，可传 coordinate_space=absolute 使用桌面绝对坐标。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "x": {"type": "integer", "description": "x 坐标（默认相对截图坐标；coordinate_space=absolute 时为桌面绝对坐标）"},
                    "y": {"type": "integer", "description": "y 坐标（默认相对截图坐标；coordinate_space=absolute 时为桌面绝对坐标）"},
                    "coordinate_space": coordinate_space_schema("screenshot")
                },
                "required": ["x", "y"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_redact_scan",
            "description": "隐私打码扫描：对图片运行本地 OCR + 规则引擎，识别手机号、身份证号、银行卡号、邮箱、IP、API 密钥、JWT、网址、验证码、微信号、QQ 号、订单号、密码等敏感信息，返回遮挡矩形（图片像素坐标）。全部在本机完成，任何数据都不会离开设备。三选一：path 扫描本地图片；region 截取当前屏幕区域后扫描；clipboard=true 或都不传时扫描剪贴板里的图片。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "本地图片文件路径"},
                    "clipboard": {"type": "boolean", "default": false, "description": "扫描剪贴板里的图片"},
                    "region": region_schema,
                    "coordinate_space": coordinate_space_schema("screenshot")
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_upload",
            "description": "把图片上传到用户本机 PicGo 配置的图床，返回图片 URL、Markdown 与 HTML 链接，并默认把选定的链接格式写入剪贴板。三选一：path 上传本地图片；region 截取当前屏幕区域后上传；clipboard=true 或都不传时上传剪贴板里的图片。region 默认相对全工作区截图坐标，可用 coordinate_space=absolute 传桌面绝对坐标。这是真实外传操作：只有用户明确要求上传/分享图片时才调用。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "本地图片文件路径"},
                    "clipboard": {"type": "boolean", "default": false, "description": "上传剪贴板里的图片"},
                    "region": region_schema,
                    "coordinate_space": coordinate_space_schema("screenshot"),
                    "copy": {"type": "boolean", "default": true, "description": "上传成功后是否把链接写入剪贴板"},
                    "format": {
                        "type": "string",
                        "enum": ["auto", "url", "markdown", "html"],
                        "default": "auto",
                        "description": "写入剪贴板的链接格式；auto 跟随 WayPin 配置与 PicGo pasteStyle"
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_pin",
            "description": "把图片钉在用户桌面最上层（贴图）。path 指定图片文件（可选 x/y 作为贴图中心，默认按桌面绝对逻辑坐标解释，可传 coordinate_space=screenshot 改用相对截图坐标；返回同时给出 relative 与 absolute 坐标）；clipboard=true 贴剪贴板里的图片/颜色/HTML/文本；省略两者默认贴剪贴板。会在用户桌面弹出可见窗口，只有用户要求展示图片/贴图时才调用。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "图片文件路径"},
                    "clipboard": {"type": "boolean", "default": false, "description": "贴剪贴板内容"},
                    "x": {"type": "number", "description": "贴图中心 x（仅 path 模式；默认绝对坐标）"},
                    "y": {"type": "number", "description": "贴图中心 y（仅 path 模式；默认绝对坐标）"},
                    "coordinate_space": coordinate_space_schema("absolute")
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_history_list",
            "description": "列出 WayPin 截图历史记录（最新在前），返回 id、文件名、绝对路径、尺寸、创建时间和来源。可用 waypin_history_get 取回图片。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 500,
                        "default": 20,
                        "description": "最多返回多少条"
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_history_get",
            "description": "按 id 读取一条历史截图，返回元数据与图片预览；省略 id 时取最新一条。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "历史记录 id（来自 waypin_history_list）"},
                    "include_image": {"type": "boolean", "default": true, "description": "是否附带图片内容块"},
                    "max_dimension": {
                        "type": "integer",
                        "minimum": 0,
                        "default": DEFAULT_MAX_DIMENSION,
                        "description": "返回图片的最长边上限，0 表示原分辨率"
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_copy_text",
            "description": "把 UTF-8 文本写入系统剪贴板。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": {"type": "string", "description": "要复制的文本"}
                },
                "required": ["text"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_clipboard_get_text",
            "description": "读取系统剪贴板中的文本并返回纯文本；剪贴板里没有文本时报错。",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_ui_action",
            "description": "向 WayPin 桌面守护进程发送交互动作：capture（打开截图框选/标注界面）、pick-color（打开取色器）、history（打开历史窗口）、settings（打开设置）、pin-clipboard（贴剪贴板内容）、ocr-clipboard（OCR 剪贴板图片并把结果复制到剪贴板）、close-popups（关闭所有贴图和弹窗，包括用户已有的贴图，谨慎使用）。调用后立即返回已排队，不代表用户已完成操作。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "capture",
                            "pick-color",
                            "history",
                            "settings",
                            "pin-clipboard",
                            "ocr-clipboard",
                            "upload-clipboard",
                            "close-popups"
                        ],
                        "description": "交互动作"
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "waypin_status",
            "description": "查询 WayPin 版本、守护进程状态、配置/数据路径、截图历史数量和 OCR 可用性。",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
    ]
}

fn run_tool(name: &str, args: &Value) -> Result<Vec<Value>> {
    match name {
        "waypin_screenshot" => tool_screenshot(args),
        "waypin_ocr" => tool_ocr(args),
        "waypin_qr" => tool_qr(args),
        "waypin_color_at" => tool_color_at(args),
        "waypin_redact_scan" => tool_redact_scan(args),
        "waypin_upload" => tool_upload(args),
        "waypin_pin" => tool_pin(args),
        "waypin_history_list" => tool_history_list(args),
        "waypin_history_get" => tool_history_get(args),
        "waypin_copy_text" => tool_copy_text(args),
        "waypin_clipboard_get_text" => tool_clipboard_get_text(),
        "waypin_ui_action" => tool_ui_action(args),
        "waypin_status" => tool_status(),
        other => bail!("未知工具: {other}"),
    }
}

// -- argument helpers -------------------------------------------------------

fn get_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => bail!("参数 {key} 必须是字符串"),
    }
}

fn get_bool(args: &Value, key: &str, default: bool) -> Result<bool> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => bail!("参数 {key} 必须是布尔值"),
    }
}

fn get_u32(args: &Value, key: &str) -> Result<Option<u32>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .or_else(|| v.as_i64().filter(|n| *n >= 0).map(|n| n as u64))
                .ok_or_else(|| anyhow!("参数 {key} 必须是非负整数"))?;
            let n = u32::try_from(n).map_err(|_| anyhow!("参数 {key} 超出范围"))?;
            Ok(Some(n))
        }
    }
}

fn get_i64(args: &Value, key: &str) -> Result<Option<i64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| anyhow!("参数 {key} 必须是整数")),
    }
}

fn get_f64(args: &Value, key: &str) -> Result<Option<f64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite())
            .map(Some)
            .ok_or_else(|| anyhow!("参数 {key} 必须是有限数字")),
    }
}

fn parse_region(args: &Value, key: &str) -> Result<Option<Region>> {
    let Some(v) = args.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    if !v.is_object() {
        bail!("参数 {key} 必须是包含 x/y/width/height 的对象");
    }
    let x = get_i64(v, "x")?.ok_or_else(|| anyhow!("{key}.x 缺失"))?;
    let y = get_i64(v, "y")?.ok_or_else(|| anyhow!("{key}.y 缺失"))?;
    let width = get_u32(v, "width")?.ok_or_else(|| anyhow!("{key}.width 缺失"))?;
    let height = get_u32(v, "height")?.ok_or_else(|| anyhow!("{key}.height 缺失"))?;
    if width == 0 || height == 0 {
        bail!("{key}.width 和 {key}.height 必须大于 0");
    }
    Ok(Some(Region {
        x,
        y,
        width,
        height,
    }))
}

// -- image helpers ----------------------------------------------------------

fn crop_region(frame: &Frame, r: &Region) -> Result<Frame> {
    if r.x < 0 || r.y < 0 {
        bail!("裁剪区域坐标不能为负数: ({}, {})", r.x, r.y);
    }
    let x1 = r.x + r.width as i64;
    let y1 = r.y + r.height as i64;
    if x1 > frame.width as i64 || y1 > frame.height as i64 {
        bail!(
            "裁剪区域 ({}, {}) {}x{} 超出截图范围 {}x{}",
            r.x,
            r.y,
            r.width,
            r.height,
            frame.width,
            frame.height
        );
    }
    Ok(frame.crop(r.x, r.y, r.width, r.height))
}

fn encode_preview(frame: &Frame, max_dimension: u32) -> Result<(Vec<u8>, u32, u32)> {
    if max_dimension > 0 && (frame.width > max_dimension || frame.height > max_dimension) {
        let scale = max_dimension as f64 / frame.width.max(frame.height) as f64;
        let nw = ((frame.width as f64 * scale).round() as u32).max(1);
        let nh = ((frame.height as f64 * scale).round() as u32).max(1);
        let small = frame.resize(nw, nh);
        Ok((small.to_png()?, nw, nh))
    } else {
        Ok((frame.to_png()?, frame.width, frame.height))
    }
}

fn image_block(png: &[u8]) -> Value {
    json!({"type": "image", "data": base64_encode(png), "mimeType": "image/png"})
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut chunks = data.chunks_exact(3);
    for c in &mut chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
    }
    let rem = chunks.remainder();
    if rem.len() == 1 {
        let n = (rem[0] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem.len() == 2 {
        let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

// -- tools ------------------------------------------------------------------

fn tool_screenshot(args: &Value) -> Result<Vec<Value>> {
    let requested_region = parse_region(args, "region")?;
    let space = parse_coordinate_space(args, CoordinateSpace::Screenshot)?;
    let path = get_str(args, "path")?;
    let max_dimension = get_u32(args, "max_dimension")?.unwrap_or(DEFAULT_MAX_DIMENSION);
    let include_image = get_bool(args, "include_image", true)?;

    let full = crate::capture::capture_workspace().context("截取屏幕失败")?;
    let xf = CoordinateTransform::from_frame(&full);
    let region = match requested_region {
        Some(r) => Some(xf.resolve_region(&r, space)?),
        None => None,
    };
    let frame = match region {
        Some(r) => crop_region(&full, &r)?,
        None => full,
    };
    let backend = format!("{:?}", crate::capture::last_backend());

    let saved_path = if let Some(raw) = path {
        if raw.trim().is_empty() {
            bail!("path 不能为空");
        }
        let mut path = config::expand_tilde(raw);
        if path.extension().is_none() {
            path.set_extension("png");
        }
        let abs = if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .context("获取当前工作目录失败")?
                .join(path)
        };
        let cfg = Config::load();
        crate::save::save_to_path(&frame, &cfg, &abs)
            .with_context(|| format!("保存截图到 {} 失败", abs.display()))?;
        Some(abs.to_string_lossy().to_string())
    } else {
        None
    };

    let preview = if include_image {
        Some(encode_preview(&frame, max_dimension)?)
    } else {
        None
    };

    let crop_x = region.map(|r| r.x).unwrap_or(0);
    let crop_y = region.map(|r| r.y).unwrap_or(0);
    let (abs_origin_x, abs_origin_y) = xf.frame_to_absolute(crop_x as f64, crop_y as f64);
    let (logical_per_frame_x, logical_per_frame_y) = xf.logical_per_frame();
    let abs_width = frame.width as f64 * logical_per_frame_x;
    let abs_height = frame.height as f64 * logical_per_frame_y;
    let preview_coords = preview.as_ref().map(|(_, pw, ph)| {
        json!({
            "width": pw,
            "height": ph,
            "to_relative_scale": {
                "x": clean_number(frame.width as f64 / *pw as f64),
                "y": clean_number(frame.height as f64 / *ph as f64),
            },
            "to_absolute_scale": {
                "x": clean_number(abs_width / *pw as f64),
                "y": clean_number(abs_height / *ph as f64),
            },
        })
    });
    let absolute_region = json!({
        "x": clean_number(abs_origin_x),
        "y": clean_number(abs_origin_y),
        "width": clean_number(abs_width),
        "height": clean_number(abs_height),
    });
    let meta = json!({
        "width": frame.width,
        "height": frame.height,
        "backend": backend,
        "region": region.map(|r| json!({
            "x": r.x, "y": r.y, "width": r.width, "height": r.height
        })),
        "absolute_region": absolute_region,
        "coordinates": {
            "workspace_origin": point_json(xf.origin_x, xf.origin_y),
            "relative": {
                "x": crop_x,
                "y": crop_y,
                "width": frame.width,
                "height": frame.height,
                "full_width": xf.frame_w as u32,
                "full_height": xf.frame_h as u32,
            },
            "absolute": {
                "x": clean_number(abs_origin_x),
                "y": clean_number(abs_origin_y),
                "width": clean_number(abs_width),
                "height": clean_number(abs_height),
                "full_width": clean_number(xf.logical_w),
                "full_height": clean_number(xf.logical_h),
            },
            "preview": preview_coords.unwrap_or(Value::Null),
        },
        "saved_path": saved_path,
        "preview_width": preview.as_ref().map(|p| p.1),
        "preview_height": preview.as_ref().map(|p| p.2),
    });
    let mut blocks = vec![json!({"type": "text", "text": serde_json::to_string(&meta)?})];
    if let Some((png, _, _)) = preview {
        blocks.push(image_block(&png));
    }
    Ok(blocks)
}

fn tool_ocr(args: &Value) -> Result<Vec<Value>> {
    let path = get_str(args, "path")?;
    let use_clipboard = get_bool(args, "clipboard", false)?;
    let region = parse_region(args, "region")?;
    let space = parse_coordinate_space(args, CoordinateSpace::Screenshot)?;
    let modes =
        usize::from(path.is_some()) + usize::from(use_clipboard) + usize::from(region.is_some());
    if modes > 1 {
        bail!("path、clipboard、region 只能指定一个");
    }

    let (frame, source) = if let Some(p) = path {
        let abs = std::fs::canonicalize(p).with_context(|| format!("找不到图片文件: {p}"))?;
        let frame =
            Frame::from_file(&abs).with_context(|| format!("读取图片失败: {}", abs.display()))?;
        (frame, format!("file:{}", abs.display()))
    } else if let Some(r) = region {
        let full = crate::capture::capture_workspace().context("截取屏幕失败")?;
        let xf = CoordinateTransform::from_frame(&full);
        let resolved = xf.resolve_region(&r, space)?;
        (crop_region(&full, &resolved)?, "region".to_string())
    } else {
        let frame = clipboard::paste_image_frame()
            .context("剪贴板里没有可识别的图片（或传入 path / region）")?;
        (frame, "clipboard".to_string())
    };

    let png = frame.to_png().context("编码图片失败")?;
    let text = ocr::recognize_png(&png).context("文字识别失败")?;
    let chars = text.chars().filter(|c| !c.is_whitespace()).count();
    log::info!("mcp ocr ({source}): {chars} chars");
    Ok(vec![json!({"type": "text", "text": text})])
}

fn tool_qr(args: &Value) -> Result<Vec<Value>> {
    let path = get_str(args, "path")?;
    let use_clipboard = get_bool(args, "clipboard", false)?;
    let region = parse_region(args, "region")?;
    let space = parse_coordinate_space(args, CoordinateSpace::Screenshot)?;
    let modes =
        usize::from(path.is_some()) + usize::from(use_clipboard) + usize::from(region.is_some());
    if modes > 1 {
        bail!("path、clipboard、region 只能指定一个");
    }

    let (frame, source) = if let Some(p) = path {
        let abs = std::fs::canonicalize(p).with_context(|| format!("找不到图片文件: {p}"))?;
        let frame =
            Frame::from_file(&abs).with_context(|| format!("读取图片失败: {}", abs.display()))?;
        (frame, format!("file:{}", abs.display()))
    } else if let Some(r) = region {
        let full = crate::capture::capture_workspace().context("截取屏幕失败")?;
        let xf = CoordinateTransform::from_frame(&full);
        let resolved = xf.resolve_region(&r, space)?;
        (crop_region(&full, &resolved)?, "region".to_string())
    } else {
        let frame = clipboard::paste_image_frame()
            .context("剪贴板里没有可识别的图片（或传入 path / region）")?;
        (frame, "clipboard".to_string())
    };

    let hits = crate::qr::scan_frame(&frame);
    if hits.is_empty() {
        bail!("未识别到二维码");
    }
    log::info!("mcp qr ({source}): {} code(s)", hits.len());
    let codes: Vec<Value> = hits
        .iter()
        .map(|h| {
            json!({
                "text": h.text,
                "x": h.x,
                "y": h.y,
                "width": h.width,
                "height": h.height,
                "version": h.version,
                "ecc_level": h.ecc_level,
            })
        })
        .collect();
    let text = hits
        .iter()
        .map(|h| h.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(vec![json!({
        "type": "text",
        "text": serde_json::to_string(&json!({
            "count": codes.len(),
            "text": text,
            "codes": codes,
        }))?
    })])
}

fn tool_redact_scan(args: &Value) -> Result<Vec<Value>> {
    let path = get_str(args, "path")?;
    let use_clipboard = get_bool(args, "clipboard", false)?;
    let region = parse_region(args, "region")?;
    let space = parse_coordinate_space(args, CoordinateSpace::Screenshot)?;
    let modes =
        usize::from(path.is_some()) + usize::from(use_clipboard) + usize::from(region.is_some());
    if modes > 1 {
        bail!("path、clipboard、region 只能指定一个");
    }
    let png = if let Some(p) = path {
        let abs = std::fs::canonicalize(p).with_context(|| format!("找不到图片文件: {p}"))?;
        Frame::from_file(&abs)
            .with_context(|| format!("读取图片失败: {}", abs.display()))?
            .to_png()?
    } else if let Some(r) = region {
        let full = crate::capture::capture_workspace().context("截取屏幕失败")?;
        let xf = CoordinateTransform::from_frame(&full);
        let resolved = xf.resolve_region(&r, space)?;
        crop_region(&full, &resolved)?.to_png()?
    } else {
        clipboard::paste_image_frame()
            .context("剪贴板里没有可扫描的图片（或传入 path / region）")?
            .to_png()?
    };
    let hits = crate::redact::scan_png(&png).context("扫描失败")?;
    log::info!("mcp redact scan: {} hit(s)", hits.len());
    let result = json!({
        "count": hits.len(),
        "hits": hits,
        "note": "矩形为图片像素坐标；遮挡请用不透明纯色填充，勿用模糊/马赛克"
    });
    Ok(vec![json!({"type": "text", "text": serde_json::to_string(&result)?})])
}

fn tool_upload(args: &Value) -> Result<Vec<Value>> {
    let path = get_str(args, "path")?;
    let use_clipboard = get_bool(args, "clipboard", false)?;
    let region = parse_region(args, "region")?;
    let space = parse_coordinate_space(args, CoordinateSpace::Screenshot)?;
    let do_copy = get_bool(args, "copy", true)?;
    let format = get_str(args, "format")?
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();
    if !matches!(format.as_str(), "auto" | "url" | "markdown" | "html") {
        bail!("参数 format 只能是 auto、url、markdown 或 html，收到 {format:?}");
    }
    let modes =
        usize::from(path.is_some()) + usize::from(use_clipboard) + usize::from(region.is_some());
    if modes > 1 {
        bail!("path、clipboard、region 只能指定一个");
    }

    let cfg = Config::load();
    let mut settings = crate::picgo::PicgoSettings::from_config(&cfg);
    if format != "auto" {
        settings.copy_format = format.clone();
    }
    // Upload original file / clipboard bytes verbatim so GIF animations and
    // original encodings are preserved; region captures are encoded as PNG.
    let (res, frame_w, frame_h, source) = if let Some(p) = path {
        let abs = std::fs::canonicalize(p).with_context(|| format!("找不到图片文件: {p}"))?;
        let frame =
            Frame::from_file(&abs).with_context(|| format!("读取图片失败: {}", abs.display()))?;
        let (w, h) = (frame.width, frame.height);
        let res = crate::picgo::upload_file_with_settings(&settings, &abs)
            .context("上传到图床失败")?;
        (res, w, h, format!("file:{}", abs.display()))
    } else if let Some(r) = region {
        let full = crate::capture::capture_workspace().context("截取屏幕失败")?;
        let xf = CoordinateTransform::from_frame(&full);
        let resolved = xf.resolve_region(&r, space)?;
        let frame = crop_region(&full, &resolved)?;
        let (w, h) = (frame.width, frame.height);
        let res = crate::picgo::upload_frame_with_settings(&settings, &frame)
            .context("上传到图床失败")?;
        (res, w, h, "region".to_string())
    } else {
        let (bytes, mime) = clipboard::paste_image_raw()
            .context("剪贴板里没有可上传的图片（或传入 path / region）")?;
        if bytes.is_empty() {
            bail!("剪贴板图片为空");
        }
        let frame = Frame::from_encoded(&bytes)
            .with_context(|| format!("读取剪贴板图片失败（{mime}）"))?;
        let (w, h) = (frame.width, frame.height);
        let ext = clipboard::ext_for_mime(&mime);
        let res = crate::picgo::upload_bytes_with_settings(&settings, &bytes, ext)
            .context("上传到图床失败")?;
        (res, w, h, "clipboard".to_string())
    };
    let copy_format = crate::picgo::resolve_copy_format(&settings);
    let copy_text = crate::picgo::copy_text_for_settings(&settings, &res);
    let mut copied = false;
    let mut copy_error: Option<String> = None;
    if do_copy {
        match clipboard::copy_text(&copy_text) {
            Ok(()) => copied = true,
            Err(e) => copy_error = Some(format!("{e:#}")),
        }
    }
    log::info!(
        "mcp upload ({source}) ok via {} in {} ms: copied={copied}",
        res.backend,
        res.elapsed_ms
    );
    let result = json!({
        "urls": res.urls,
        "url": res.primary_url(),
        "markdown": res.markdown,
        "html": res.html,
        "backend": res.backend,
        "elapsed_ms": res.elapsed_ms,
        "width": frame_w,
        "height": frame_h,
        "source": source,
        "copy_format": copy_format.label(),
        "copied": copied,
        "copied_text": if copied { Some(copy_text) } else { None },
        "copy_error": copy_error,
    });
    Ok(vec![
        json!({"type": "text", "text": serde_json::to_string(&result)?}),
    ])
}

fn tool_color_at(args: &Value) -> Result<Vec<Value>> {
    let x = get_i64(args, "x")?.ok_or_else(|| anyhow!("缺少参数 x"))?;
    let y = get_i64(args, "y")?.ok_or_else(|| anyhow!("缺少参数 y"))?;
    let space = parse_coordinate_space(args, CoordinateSpace::Screenshot)?;
    let frame = crate::capture::capture_workspace().context("截取屏幕失败")?;
    let xf = CoordinateTransform::from_frame(&frame);
    let (fx, fy) = xf.point_to_frame_index(x, y, space);
    if fx < 0 || fy < 0 || fx >= frame.width as i64 || fy >= frame.height as i64 {
        match space {
            CoordinateSpace::Screenshot => bail!(
                "坐标 ({x}, {y}) 超出屏幕范围 {}x{}（相对截图坐标）",
                frame.width,
                frame.height
            ),
            CoordinateSpace::Absolute => bail!(
                "绝对坐标 ({x}, {y}) 超出屏幕范围: x {}..{}，y {}..{}",
                clean_number(xf.origin_x),
                clean_number(xf.origin_x + xf.logical_w),
                clean_number(xf.origin_y),
                clean_number(xf.origin_y + xf.logical_h)
            ),
        }
    }
    let p = frame.pixel(fx, fy);
    let (abs_x, abs_y) = xf.frame_to_absolute(fx as f64, fy as f64);
    let result = json!({
        "x": fx,
        "y": fy,
        "relative": point_json(fx as f64, fy as f64),
        "absolute": point_json(abs_x, abs_y),
        "workspace_origin": point_json(xf.origin_x, xf.origin_y),
        "hex": crate::frame::hex(p),
        "hex_rgba": format!("#{:02X}{:02X}{:02X}{:02X}", p[0], p[1], p[2], p[3]),
        "r": p[0],
        "g": p[1],
        "b": p[2],
        "a": p[3],
        "image_width": frame.width,
        "image_height": frame.height,
    });
    Ok(vec![
        json!({"type": "text", "text": serde_json::to_string(&result)?}),
    ])
}

fn tool_pin(args: &Value) -> Result<Vec<Value>> {
    let path = get_str(args, "path")?;
    let use_clipboard = get_bool(args, "clipboard", false)?;
    let x = get_f64(args, "x")?;
    let y = get_f64(args, "y")?;
    let space = parse_coordinate_space(args, CoordinateSpace::Absolute)?;
    if path.is_some() && use_clipboard {
        bail!("path 和 clipboard 只能指定一个");
    }
    if x.is_some() != y.is_some() {
        bail!("x 和 y 必须同时提供");
    }

    let (origin_x, origin_y) = crate::capture::workspace_layout()
        .map(|(x, y, _, _)| (x as f64, y as f64))
        .unwrap_or((0.0, 0.0));
    let absolute = match (x, y) {
        (Some(x), Some(y)) => match space {
            CoordinateSpace::Absolute => Some((x, y)),
            CoordinateSpace::Screenshot => Some((x + origin_x, y + origin_y)),
        },
        _ => None,
    };
    let relative = absolute.map(|(ax, ay)| (ax - origin_x, ay - origin_y));

    let was_running = crate::ipc::is_running();
    let (cmd, target, queued_path) = if let Some(p) = path {
        let abs = std::fs::canonicalize(p).with_context(|| format!("找不到图片文件: {p}"))?;
        // Validate before queueing so the tool reports decode errors synchronously.
        Frame::from_file(&abs).with_context(|| format!("无法读取图片: {}", abs.display()))?;
        let abs_s = abs.to_string_lossy().to_string();
        if abs_s.contains('\n') || abs_s.contains('\r') {
            bail!("图片路径不能包含换行符");
        }
        let cmd = match absolute {
            Some((x, y)) => format!("pin-file-at {} {} {}", x, y, abs_s),
            None => format!("pin-file {}", abs_s),
        };
        (cmd, "file".to_string(), Some(abs_s))
    } else {
        if x.is_some() {
            bail!("x/y 仅在指定 path 时可用");
        }
        ("pin-clipboard".to_string(), "clipboard".to_string(), None)
    };

    crate::send_or_start(&cmd)?;
    let result = json!({
        "queued": true,
        "target": target,
        "path": queued_path,
        "x": absolute.map(|(x, _)| x),
        "y": absolute.map(|(_, y)| y),
        "relative": relative.map(|(x, y)| point_json(x, y)),
        "absolute": absolute.map(|(x, y)| point_json(x, y)),
        "daemon_started": !was_running,
    });
    Ok(vec![
        json!({"type": "text", "text": serde_json::to_string(&result)?}),
    ])
}

fn tool_history_list(args: &Value) -> Result<Vec<Value>> {
    let limit = get_u32(args, "limit")?.unwrap_or(20).clamp(1, 500) as usize;
    let all = history::list();
    let total = all.len();
    let entries: Vec<Value> = all
        .into_iter()
        .take(limit)
        .map(|e| {
            let path = history::path_of(&e);
            json!({
                "id": e.id,
                "file": e.file,
                "path": path.to_string_lossy(),
                "width": e.width,
                "height": e.height,
                "created": e.created,
                "source": e.source,
            })
        })
        .collect();
    let result = json!({"total": total, "count": entries.len(), "entries": entries});
    Ok(vec![
        json!({"type": "text", "text": serde_json::to_string(&result)?}),
    ])
}

fn tool_history_get(args: &Value) -> Result<Vec<Value>> {
    let id = get_str(args, "id")?;
    let include_image = get_bool(args, "include_image", true)?;
    let max_dimension = get_u32(args, "max_dimension")?.unwrap_or(DEFAULT_MAX_DIMENSION);
    let mut entries = history::list();
    let entry = match id {
        Some(id) => entries
            .into_iter()
            .find(|e| e.id == id)
            .ok_or_else(|| anyhow!("找不到历史记录 id={id}"))?,
        None => entries
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("历史记录为空"))?,
    };
    let frame =
        history::load(&entry).with_context(|| format!("读取历史截图 {} 失败", entry.file))?;
    let path = history::path_of(&entry);
    let preview = if include_image {
        Some(encode_preview(&frame, max_dimension)?)
    } else {
        None
    };
    let meta = json!({
        "id": entry.id,
        "file": entry.file,
        "path": path.to_string_lossy(),
        "width": frame.width,
        "height": frame.height,
        "created": entry.created,
        "source": entry.source,
        "preview_width": preview.as_ref().map(|p| p.1),
        "preview_height": preview.as_ref().map(|p| p.2),
    });
    let mut blocks = vec![json!({"type": "text", "text": serde_json::to_string(&meta)?})];
    if let Some((png, _, _)) = preview {
        blocks.push(image_block(&png));
    }
    Ok(blocks)
}

fn tool_copy_text(args: &Value) -> Result<Vec<Value>> {
    let text = get_str(args, "text")?.ok_or_else(|| anyhow!("缺少参数 text"))?;
    clipboard::copy_text(text).context("写入剪贴板失败")?;
    let result = json!({"copied": true, "chars": text.chars().count()});
    Ok(vec![
        json!({"type": "text", "text": serde_json::to_string(&result)?}),
    ])
}

fn tool_clipboard_get_text() -> Result<Vec<Value>> {
    let text = clipboard::paste_text().context("剪贴板里没有文本")?;
    Ok(vec![json!({"type": "text", "text": text})])
}

fn tool_ui_action(args: &Value) -> Result<Vec<Value>> {
    let action = get_str(args, "action")?.ok_or_else(|| anyhow!("缺少参数 action"))?;
    let cmd = match action {
        "capture" => "capture",
        "pick-color" => "pick-color",
        "history" => "history",
        "settings" => "settings",
        "pin-clipboard" => "pin-clipboard",
        "ocr-clipboard" => "ocr-clipboard",
        "qr-clipboard" => "qr-clipboard",
        "upload-clipboard" => "upload-clipboard",
        "close-popups" => "close-popups",
        other => bail!(
            "未知 action: {other}（可用: capture, pick-color, history, settings, pin-clipboard, ocr-clipboard, qr-clipboard, upload-clipboard, close-popups）"
        ),
    };
    let was_running = crate::ipc::is_running();
    crate::send_or_start(cmd)?;
    let result = json!({
        "queued": true,
        "action": action,
        "daemon_started": !was_running,
    });
    Ok(vec![
        json!({"type": "text", "text": serde_json::to_string(&result)?}),
    ])
}

fn tool_status() -> Result<Vec<Value>> {
    let cfg = Config::load();
    let history_count = history::list().len();
    let result = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "daemon_running": crate::ipc::is_running(),
        "socket_path": config::ipc_socket_path().to_string_lossy(),
        "config_path": config::config_path().to_string_lossy(),
        "data_dir": config::data_dir().to_string_lossy(),
        "history_dir": config::history_dir().to_string_lossy(),
        "history_count": history_count,
        "save_dir": cfg.save_dir_path().to_string_lossy(),
        "format": cfg.format,
        "ocr_lang": cfg.ocr_lang,
        "ocr_backend": ocr::active_backend(),
        "ocr_available": ocr::available(),
        "ocr_tessdata_dir": ocr::tessdata_dir().to_string_lossy(),
    });
    Ok(vec![
        json!({"type": "text", "text": serde_json::to_string(&result)?}),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encodes_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xff, 0xfe, 0xfd]), "//79");
    }

    #[test]
    fn tool_definitions_are_unique_and_object_schemas() {
        let defs = tool_definitions();
        assert_eq!(defs.len(), 13);
        let mut names = std::collections::HashSet::new();
        for def in defs {
            let name = def["name"].as_str().unwrap();
            assert!(name.starts_with("waypin_"), "unexpected tool name {name}");
            assert!(names.insert(name.to_string()), "duplicate tool {name}");
            assert!(def["description"].as_str().unwrap().chars().count() > 10);
            assert_eq!(def["inputSchema"]["type"], "object", "tool {name}");
            assert!(def["inputSchema"]["properties"].is_object(), "tool {name}");
        }
    }

    #[test]
    fn region_parsing_and_bounds_validation() {
        let args = json!({"region": {"x": 2, "y": 3, "width": 4, "height": 5}});
        let r = parse_region(&args, "region").unwrap().unwrap();
        assert_eq!((r.x, r.y, r.width, r.height), (2, 3, 4, 5));
        let frame = Frame::new(10, 10, vec![0; 400]).unwrap();
        let cropped = crop_region(&frame, &r).unwrap();
        assert_eq!((cropped.width, cropped.height), (4, 5));

        let bad = json!({"region": {"x": 8, "y": 0, "width": 4, "height": 5}});
        let r = parse_region(&bad, "region").unwrap().unwrap();
        assert!(crop_region(&frame, &r).is_err());
        assert!(
            parse_region(
                &json!({"region": {"x": 0, "y": 0, "width": 0, "height": 1}}),
                "region"
            )
            .is_err()
        );
        assert!(parse_region(&json!({"region": "nope"}), "region").is_err());
    }

    #[test]
    fn preview_downscales_to_max_dimension() {
        let frame = Frame::new(100, 50, vec![128; 100 * 50 * 4]).unwrap();
        let (png, w, h) = encode_preview(&frame, 20).unwrap();
        assert_eq!((w, h), (20, 10));
        let decoded = Frame::from_encoded(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (20, 10));

        let (png, w, h) = encode_preview(&frame, 0).unwrap();
        assert_eq!((w, h), (100, 50));
        let decoded = Frame::from_encoded(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (100, 50));
    }

    #[test]
    fn coordinate_transform_maps_between_relative_and_absolute() {
        // Frame is 2x logical resolution; workspace origin is (-100, 50).
        let xf = CoordinateTransform::synthetic(-100.0, 50.0, 1000.0, 500.0, 2000.0, 1000.0);
        assert_eq!(xf.frame_to_absolute(100.0, 50.0), (-50.0, 75.0));
        assert_eq!(xf.absolute_to_frame(-50.0, 75.0), (100.0, 50.0));
        assert_eq!(xf.logical_per_frame(), (0.5, 0.5));

        let r = Region {
            x: -100,
            y: 50,
            width: 100,
            height: 50,
        };
        let resolved = xf.resolve_region(&r, CoordinateSpace::Absolute).unwrap();
        assert_eq!(
            (resolved.x, resolved.y, resolved.width, resolved.height),
            (0, 0, 200, 100)
        );
        let same = xf.resolve_region(&r, CoordinateSpace::Screenshot).unwrap();
        assert_eq!(
            (same.x, same.y, same.width, same.height),
            (-100, 50, 100, 50)
        );

        assert_eq!(
            xf.point_to_frame_index(-100, 50, CoordinateSpace::Absolute),
            (0, 0)
        );
        assert_eq!(
            xf.point_to_frame_index(5, 6, CoordinateSpace::Screenshot),
            (5, 6)
        );
    }

    #[test]
    fn coordinate_space_schema_and_parser() {
        let defs = tool_definitions();
        for name in [
            "waypin_screenshot",
            "waypin_ocr",
            "waypin_color_at",
            "waypin_upload",
            "waypin_pin",
        ] {
            let def = defs.iter().find(|d| d["name"] == name).unwrap();
            let space = &def["inputSchema"]["properties"]["coordinate_space"];
            assert_eq!(space["enum"], json!(["screenshot", "absolute"]), "{name}");
        }
        assert_eq!(
            parse_coordinate_space(&json!({}), CoordinateSpace::Screenshot).unwrap(),
            CoordinateSpace::Screenshot
        );
        assert_eq!(
            parse_coordinate_space(
                &json!({"coordinate_space": "absolute"}),
                CoordinateSpace::Screenshot
            )
            .unwrap(),
            CoordinateSpace::Absolute
        );
        assert!(
            parse_coordinate_space(
                &json!({"coordinate_space": "nope"}),
                CoordinateSpace::Screenshot
            )
            .is_err()
        );
    }

    #[test]
    fn initialize_echoes_supported_protocol() {
        let res = dispatch(
            "initialize",
            &json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
        )
        .unwrap();
        assert_eq!(res["protocolVersion"], "2024-11-05");
        assert_eq!(res["serverInfo"]["name"], "waypin");
        assert!(res["capabilities"]["tools"].is_object());
        let res = dispatch("initialize", &json!({"protocolVersion": "1999-01-01"})).unwrap();
        assert_eq!(res["protocolVersion"], LATEST_PROTOCOL);
    }

    #[test]
    fn unknown_method_and_tool_errors() {
        assert_eq!(dispatch("nope", &json!({})).unwrap_err().0, -32601);
        let err = handle_tools_call(&json!({"name": "nope", "arguments": {}})).unwrap_err();
        assert_eq!(err.0, -32602);
        let err = handle_tools_call(&json!({"arguments": {}})).unwrap_err();
        assert_eq!(err.0, -32602);
    }
}
