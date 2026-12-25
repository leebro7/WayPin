# WayPin 项目架构

> 面向开发者的架构说明。使用文档见 [USAGE.md](USAGE.md)。

## 总览

WayPin 是单进程 Rust 应用：一个 daemon 承载 Wayland 事件循环（calloop），所有窗口（截图 overlay、贴图、历史、设置）都是 layer-shell surface，由同一事件循环驱动。耗时操作（OCR、上传、打码扫描）在独立线程执行，结果通过 calloop channel 送回主线程，保证 UI 永不阻塞。

```mermaid
flowchart TB
    subgraph Entry["🚀 入口 (main.rs)"]
        CLI["CLI 子命令<br/>capture / pin / upload / redact-scan / ocr / config"]
        Daemon["daemon 事件循环"]
        MCPSrv["MCP stdio 服务"]
    end

    CLI -->|"Unix socket IPC (ipc.rs)"| Daemon
    MCPSrv -->|"ui_action 命令 / 直接调用"| Daemon

    subgraph Core["⚙️ 核心 (app.rs)"]
        Loop["calloop 事件循环"]
        ChCmd["命令 channel"]
        ChOcr["OCR channel"]
        ChUp["上传 channel"]
        Loop --- ChCmd
        Loop --- ChOcr
        Loop --- ChUp
    end

    subgraph Surfaces["🖼️ Layer-shell 窗口"]
        Overlay["overlay.rs<br/>截图/标注 overlay"]
        Pin["pin.rs<br/>贴图窗口"]
        Hist["history_ui.rs<br/>历史面板"]
        Set["settings_ui.rs<br/>WaySetting 设置"]
    end

    subgraph Workers["🧵 后台线程"]
        OcrW["OCR worker<br/>ocr.rs + ocr_api.rs"]
        UpW["上传 worker<br/>picgo.rs"]
        RdW["打码 worker<br/>redact.rs"]
    end

    ChCmd --> Overlay
    ChCmd --> Pin
    ChCmd --> Hist
    ChCmd --> Set
    OcrW --> ChOcr
    UpW --> ChUp
    RdW -->|"redact-apply JSON"| ChCmd

    Overlay --> OcrW
    Overlay --> RdW
    Overlay --> UpW
    Pin --> OcrW
    Pin --> UpW
    Hist --> UpW

    subgraph Ext["🔌 外部服务"]
        KW["KWin / Wayland<br/>layer-shell, wlr-screencopy"]
        Portal["XDG Portal<br/>GlobalShortcuts"]
        Clip["wl-data-control<br/>剪贴板"]
        PicGo["PicGo GUI HTTP / CLI"]
        Tess["tesseract"]
        Notif["org.freedesktop.Notifications"]
        Tray["StatusNotifierItem (ksni)"]
    end

    Core --> KW
    Core --> Portal
    Core --> Clip
    Core --> Tray
    Core --> Notif
    OcrW --> Tess
    UpW --> PicGo
```

## 模块职责

| 模块 | 行数 | 职责 |
|---|---|---|
| `main.rs` | 620 | CLI 子命令表、入口分发 |
| `app.rs` | 1500 | 全局状态、Wayland 协议 handler、事件循环、三组 channel、后台线程编排 |
| `overlay.rs` | 2560 | 截图 overlay：框选、工具栏、标注会话、取色模式 |
| `pin.rs` | 3010 | 贴图：独立小窗、缩放/旋转/翻转、再编辑、尺寸竞态栅栏 |
| `history.rs` / `history_ui.rs` | 960 | 历史 PNG + JSON 索引；历史浏览面板 |
| `settings_ui.rs` | 1870 | WaySetting 偏好窗口（常规/截图/上传/快捷键 4 个 Tab） |
| `ui.rs` | 1060 | 自绘 UI 原语：工具栏、按钮、图标（cairo 绘制，无控件库） |
| `annotate.rs` | 1180 | 标注模型（Shape/Doc）与 cairo 渲染，overlay 与贴图共享 |
| `text.rs` | 840 | Pango + Cairo 文字排版渲染（含 IME preedit） |
| `capture.rs` | 375 | 截图后端（KWin ScreenShot2 / wlr-screencopy），自动排除自身窗口 |
| `frame.rs` | 510 | RGBA 图像缓冲，cairo surface / PNG 编解码、裁剪 |
| `detect.rs` | 320 | 截图内 UI 元素检测（框选吸附） |
| `qr.rs` | 二维码识别（`rqrr` 纯 Rust 解码，多码/2× 放大回退） |
| `redact.rs` | 400 | 隐私打码规则引擎：18 类规则 + 边界校验 + 框合并 |
| `ocr.rs` / `ocr_api.rs` | 740 | 本地 tesseract（TSV 词级坐标）+ 可插拔远程 OCR API |
| `picgo.rs` | 1310 | PicGo 上传：HTTP 服务（heartbeat/鉴权/curl）+ CLI 回退 + 链接格式化 |
| `clipboard.rs` | 160 | wlr-data-control 剪贴板读写 + 独立会话持有助手 |
| `config.rs` | 740 | TOML 配置：加载、sanitize、持久化 |
| `hotkeys.rs` | 250 | XDG Portal GlobalShortcuts 绑定 |
| `tray.rs` / `notify.rs` / `ipc.rs` / `save.rs` / `history.rs` | — | 托盘、通知、单实例 IPC、保存辅助 |
| `mcp.rs` | 1330 | MCP stdio 服务：13 个 `waypin_*` 工具 |
| `deploy/xiaomi-ocr/` | — | 可选远程 OCR 的 Docker 部署（ollama + bridge） |

## 关键设计

### 1. 单事件循环 + worker 线程

所有 UI 在主线程的 calloop 循环里；OCR / PicGo 上传 / 打码扫描各用专用 worker 线程，通过 `calloop::channel` 回传。channel 消息在主线程处理，因此 overlay/贴图状态永远只被 UI 线程触碰。

### 2. 打码结果经命令通道回流

打码 worker 产出的矩形以 `redact-apply {json}` 字符串形式进入命令 channel，由 `App::apply_redact` 在 UI 线程转成 `annotate::Shape`（`Tool::Rect, fill=true, 近黑纯色`）push 进 overlay 的 `Doc` —— 复用已有标注渲染/撤销/导出管线，不新增渲染路径。

### 3. 贴图尺寸竞态栅栏

layer-shell 要求首次 configure 前不得 attach buffer。`pin.rs` 在每次 `set_size` 后发 `wl_display.sync` fence（`sync_fence` token），仅在栅栏触发后才提交缓冲，消除 resize 竞态。

### 4. 截图排除自身窗口

capture 后端通过 KWin ScreenShot2 按窗口排除 WayPin 自身的 overlay/贴图 surface，保证截图中只有桌面内容。

### 5. 隐私边界

- OCR / 打码默认完全本地（tesseract 子进程）
- PicGo 上传是显式用户操作，密钥经临时 curl 配置文件传递（不进 argv）
- `picgo_secret` / `ocr_api_key` 在 `waypin config` 输出中打码
