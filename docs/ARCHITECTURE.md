# WayPin 项目架构

> 面向开发者的架构说明。使用文档见 [USAGE.md](USAGE.md)。

## 总览

WayPin 是单进程 Rust 应用：一个 daemon 承载 Wayland 事件循环（calloop），所有窗口（截图 overlay、贴图、历史、设置）由同一事件循环驱动（overlay/贴图/历史是 layer-shell surface，设置是 xdg-shell 窗口）。耗时操作（OCR、上传、打码扫描、GIF 录制）在独立线程执行，结果通过 calloop channel 送回主线程，保证 UI 永不阻塞。GIF 录制默认独立于截图 overlay：由全局快捷键、托盘或 CLI 触发，不打开截图界面；也可在截图 overlay 选区后按 `Ctrl+G` / 工具栏 GIF 按钮录制选区（先关闭 overlay，再由 daemon 后台线程录制该工作区区域）。

```mermaid
flowchart TB
    subgraph Entry["🚀 入口 (main.rs)"]
        CLI["CLI 子命令<br/>capture / pin / upload / record / ocr / config"]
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
        RecW["GIF 录屏 worker<br/>record.rs（独立线程）"]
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
    Core -->|"record / record-stop"| RecW
    CLI -->|"独立进程 record_blocking"| RecW

    subgraph Ext["🔌 外部服务"]
        KW["KWin / Wayland<br/>layer-shell, wlr-screencopy"]
        Portal["XDG Portal<br/>GlobalShortcuts"]
        Clip["wl-data-control<br/>剪贴板"]
        PicGo["PicGo GUI HTTP / CLI"]
        Tess["tesseract"]
        Notif["org.freedesktop.Notifications"]
        Tray["StatusNotifierItem (ksni)"]
        SC["ScreenCast Portal + PipeWire"]
        FF["ffmpeg 子进程<br/>GIF（palettegen/paletteuse）"]
    end

    RecW --> SC
    RecW -->|"rawvideo stdin"| FF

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
| `main.rs` | 829 | CLI 子命令表、入口分发、`waypin record`（GIF）命令行 |
| `app.rs` | 1789 | 全局状态、Wayland 协议 handler、事件循环、三组 channel、后台线程编排、GIF 录制开关 |
| `overlay.rs` | 2628 | 截图 overlay：框选、工具栏、标注会话、取色模式、`Ctrl+G` 选区 GIF 录制 |
| `pin.rs` | 3663 | 贴图：稳定全输出画布（无 margin 移动，常驻双缓冲 + 脏矩形重绘）、缩放/旋转/翻转、再编辑、输入区域裁剪 |
| `history.rs` / `history_ui.rs` | 1000 | 历史 PNG + JSON 索引；历史浏览面板 |
| `settings_ui.rs` | 2085 | WaySetting 偏好窗口（常规/截图/上传/快捷键 4 个 Tab，5 个全局热键） |
| `ui.rs` | 1095 | 自绘 UI 原语：工具栏（含鼠标/选择模式按钮）、按钮、图标（cairo 绘制，无控件库；含 GIF 录制按钮） |
| `tablet.rs` | 456 | 数位板协议（`zwp_tablet_v2`）：笔/橡皮擦事件、光标、压感传入 overlay/贴图 |
| `annotate.rs` | 1182 | 标注模型（Shape/Doc）与 cairo 渲染，overlay 与贴图共享 |
| `text.rs` | 840 | Pango + Cairo 文字排版渲染（含 IME preedit） |
| `capture.rs` | 375 | 截图后端（KWin ScreenShot2 / wlr-screencopy），自动排除自身窗口 |
| `frame.rs` | 512 | RGBA 图像缓冲，cairo surface / PNG 编解码、裁剪 |
| `detect.rs` | 316 | 截图内 UI 元素检测（框选吸附） |
| `qr.rs` | 244 | 二维码识别（`rqrr` 纯 Rust 解码，多码/2× 放大回退） |
| `redact.rs` | 405 | 隐私打码规则引擎：18 类规则 + 边界校验 + 框合并 |
| `ocr.rs` / `ocr_api.rs` | 739 | 本地 tesseract（TSV 词级坐标）+ 可插拔远程 OCR API |
| `picgo.rs` | 1333 | PicGo 上传：HTTP 服务（heartbeat/鉴权/curl）+ CLI 回退 + 链接格式化 |
| `record.rs` | 1584 | GIF 录制：Portal ScreenCast + PipeWire 采集、区域裁剪、固定时间线补帧、ffmpeg GIF 编码、恢复令牌 |
| `clipboard.rs` | 176 | wlr-data-control 剪贴板读写 + 独立会话持有助手 |
| `config.rs` | 823 | TOML 配置：加载、sanitize、持久化、GIF 录制配置 |
| `hotkeys.rs` | 257 | XDG Portal GlobalShortcuts 绑定（含 `record` 第 5 项） |
| `tray.rs` / `notify.rs` / `ipc.rs` / `save.rs` / `history.rs` | — | 托盘（含动态「录制 GIF/停止录制 GIF」）、通知、单实例 IPC、保存辅助 |
| `mcp.rs` | 1418 | MCP stdio 服务：13 个 `waypin_*` 工具（不含 GIF 录制） |
| `deploy/xiaomi-ocr/` | — | 可选远程 OCR 的 Docker 部署（ollama + bridge） |

## 关键设计

### 1. 单事件循环 + worker 线程

所有 UI 在主线程的 calloop 循环里；OCR / PicGo 上传 / 打码扫描各用专用 worker 线程，通过 `calloop::channel` 回传。channel 消息在主线程处理，因此 overlay/贴图状态永远只被 UI 线程触碰。

### 2. 打码结果经命令通道回流

打码 worker 产出的矩形以 `redact-apply {json}` 字符串形式进入命令 channel，由 `App::apply_redact` 在 UI 线程转成 `annotate::Shape`（`Tool::Rect, fill=true, 近黑纯色`）push 进 overlay 的 `Doc` —— 复用已有标注渲染/撤销/导出管线，不新增渲染路径。

### 3. 贴图：稳定全输出画布 + 常驻双缓冲

layer-shell 要求首次 configure 前不得 attach buffer；而 KWin 上用 `set_margin` 移动 layer surface 不重绘旧区域（残影）且 surface-local 指针坐标异步变化（拖动抖动/棘轮）。因此 `pin.rs` 为每个贴图创建**固定几何的全输出透明画布**（额外输出按需创建 `PinCanvas`），移动/缩放/旋转只改画布内绘制偏移，不再改 layer margin/size，旧 `sync_fence` 尺寸栅栏停用（`pin_sync_done` 保留空操作）。

每个画布常驻两块复用 SHM buffer（`CanvasBuf`），重绘只重算「旧贴图矩形 ∪ 新贴图矩形」脏区并局部 `damage_buffer`；缓冲区块用 `stale` 列表在复用前按当前贴图状态重新生成。两块都在合成器手里时跳过本帧，由 `wl_surface.frame` 回调/80ms 定时器重试唤醒。截图前贴图以 `attach(NULL)` 取消映射（避免拍进截图），恢复时按 wlr-layer-shell 规则重新下发 layer 状态 + 空 commit 等 configure 后再挂 buffer（否则 KWin 协议错误断连，见 PROTOCOLS.md）。

### 4. 截图排除自身窗口

capture 后端通过 KWin ScreenShot2 按窗口排除 WayPin 自身的 overlay/贴图 surface，保证截图中只有桌面内容。

### 5. 隐私边界

- OCR / 打码默认完全本地（tesseract 子进程）
- PicGo 上传是显式用户操作，密钥经临时 curl 配置文件传递（不进 argv）
- `picgo_secret` / `ocr_api_key` 在 `waypin config` 输出中打码

### 6. GIF 录制管线（overlay 选区 / 独立入口）

```mermaid
sequenceDiagram
    participant U as overlay Ctrl+G / 快捷键 / 托盘 / CLI
    participant O as 截图 overlay
    participant D as daemon (GIF worker 线程)
    participant P as xdg-desktop-portal ScreenCast
    participant K as KDE 共享弹窗 / KWin
    participant W as PipeWire 流
    participant F as ffmpeg 子进程
    U->>O: overlay 选区后 Ctrl+G / 工具栏 GIF 按钮
    O->>O: 记录选区工作区坐标 → close_overlay()
    O->>D: start_gif_recording(Some(region))
    U->>D: 或 record / record-stop（或独立 CLI 前台阻塞）
    D->>P: CreateSession → SelectSources(types=MONITOR, cursor_mode, persist_mode=2)
    D->>P: Start（携带 restore_token；首次由用户在 KDE 弹窗选择）
    P->>K: 无令牌/无效令牌时弹窗；有效令牌时直接恢复
    P-->>D: streams(node_id, position?, size), restore_token
    D->>P: OpenPipeWireRemote() → OwnedFd
    D->>W: pw_stream 连接 node_id（BGRx/BGRA/RGBx/RGBA）
    W-->>D: damage 帧（MemFd / MemPtr + chunk offset/size/stride）
    D->>D: 按逻辑区域裁剪；固定 FPS 时间线重发最新帧补齐时长
    D->>F: rawvideo stdin（bgr0/bgra/rgb0/rgba）
    F-->>D: GIF（palettegen/paletteuse，循环播放）
```

- **入口**：全局快捷键/托盘走 `app.rs::toggle_recording` → `start_gif_recording(None)`；截图 overlay 内 `Ctrl+G` 或工具栏 GIF 按钮走 `overlay.rs::overlay_record_gif_selection`：把选区（逻辑工作区坐标）交给 `start_gif_recording(Some(region))`，**先关闭 overlay** 再启动后台线程，因此 GIF 中不会出现 overlay 的暗化蒙层/工具栏。CLI `waypin record` 前台阻塞（`record_blocking`），只接受 `.gif` 输出。
- **应用身份与恢复令牌**：portal 按调用方 cgroup 的 systemd unit 推导 app id。daemon 由 `systemd-run --unit=app-waypin` 启动，因此 app id 为 `waypin`；恢复令牌按 app id 存于 `~/.local/share/waypin/screencast/<app-id>.token`，录制后自动更新。overlay 选区 GIF 由 daemon 线程录制，使用 `waypin` 令牌对应的屏幕/工作区（需要包含选区）。
- **固定帧率时间线**：KWin 只在画面变化（damage）时推帧；采集端按 `1/fps` 固定节拍写出最新一帧，保证静止画面也有正确帧率与时长；`--duration` 换算为 `round(duration*fps)` 帧后自动结束。
- **取消语义**：等待 `Start`（弹窗阶段）期间，停止请求会通过另一条 D-Bus 调用 `Session.Close`，portal 以 response code 1 结束 Start 并关闭 KDE 弹窗；该取消只在 Start 等待窗口内生效，避免与 `OpenPipeWireRemote` 并发关闭会话导致后端卡死。
- **编码交给外部 ffmpeg**：WayPin 只保留 GIF（`gif` 编码器 + `palettegen/paletteuse`；不引入 Rust 编码依赖，不采集音频）；失败时删除半成品文件并回报 stderr。MP4/WebM/音频/延迟/分应用音频等完整录屏由独立应用 **[WayRecording](https://github.com/leebro7/WayRecording)** 承担，不在本仓库。
- **编译/运行依赖**：编译期需要 `libpipewire-0.3-dev`（含 `libspa-0.2-dev`，`pipewire` crate 通过 bindgen 生成绑定）；运行时动态链接 `libpipewire-0.3.so.0`，并通过 `PATH` 调用系统 `ffmpeg`。
