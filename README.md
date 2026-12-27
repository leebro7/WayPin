# WayPin

Wayland 原生截图、标注、贴图、取色、GIF 录制工具，对标 Snipaste，针对 KDE Plasma 6 Wayland 深度调优。纯 Rust 实现（smithay-client-toolkit + cairo/pango），无 X11 依赖。

> 📖 **文档**
>
> 使用：[安装教程](docs/INSTALL.md) · [使用说明](docs/USAGE.md) · [Agent 指南](docs/AGENT.md)
>
> 技术：[项目架构](docs/ARCHITECTURE.md) · [Wayland 协议要点](docs/PROTOCOLS.md) · [打码规则引擎](docs/REDACT_RULES.md) · [PicGo 集成协议](docs/PICGO.md) · [调试指南](docs/DEBUG.md)

## 功能

- **截图标注**：框选、矩形/椭圆/箭头/画笔/荧光笔、纯色填充、马赛克、模糊、步数标号、文字（支持 fcitx5 IME 候选窗）、UI 元素智能吸附、Shift 约束
- **贴图（Pin）**：剪贴板/文件贴屏、缩放旋转翻转、贴图后继续标注、文字编辑、透明度调节、贴图尺寸协议竞态修复（`wl_display.sync` 栅栏）
- **GIF 动图**：剪贴板或文件 GIF 贴图逐帧播放（`,` / `.` 切帧、`Ctrl+Space` 播放/暂停），复制/保存/上传保留原始 GIF 动画
- **取色器**：放大镜取色，复制 `#RRGGBB[AA]` + `rgba()`；`Shift+左键` 仅复制 HEX、`Shift+右键` 仅复制 RGB
- **GIF 录制**：截图 overlay 里选区后按 `Ctrl+G` 或点工具栏 GIF 按钮，把当前选区录成 GIF（先关闭 overlay 再录制，画面不含工具栏）；也可用全局快捷键（默认 `Ctrl+Shift+1`，开始/停止）、托盘「录制 GIF / 停止录制 GIF」或 `waypin record` 录制整屏。XDG Portal ScreenCast + PipeWire 采集，外部 `ffmpeg` 编码 GIF；支持 `--region` 裁切、帧率、限时、无光标、`--stop`。WayPin 只保留 GIF 录制；MP4/WebM/音频等完整录屏在独立的 [WayRecording](https://github.com/leebro7/WayRecording) 应用
- **隐私自动打码**：本地 Tesseract 词级 OCR + 正则规则识别手机号/身份证/银行卡/邮箱/IP/API 密钥/JWT/网址/验证码/微信号/QQ/订单号/密码/姓名/地址等，一键生成不透明纯色遮挡矩形（全程本机，无外传）
- **OCR 文字识别**：本地 tesseract（自动下载中文语言包），可配置远程 OCR API
- **二维码识别**：纯 Rust 解码（`rqrr`，本地离线），截图选区 `Ctrl+Q`、贴图 `Ctrl+Q`、托盘或 `waypin qr`，识别后自动复制内容；可选自动用浏览器打开 http/https 链接（WaySetting 开关，命令默认 `xdg-open`，可自定义）
- **PicGo 图床上传**：截图/贴图/历史/托盘/CLI/MCP 六入口一键上传，HTTP 服务优先、PicGo-Core CLI 回退，按 PicGo `pasteStyle` 自动复制 URL/Markdown/HTML
- **历史记录**：回放、贴图、复制、上传
- **MCP 服务**：`waypin mcp` 提供 13 个 `waypin_*` 工具，供 AI agent 调用（截图/OCR/取色/贴图/上传/打码扫描/双坐标系）
- **全局快捷键**：通过 XDG Desktop Portal（GlobalShortcuts），不抢占鼠标，不用 uinput

## 快捷键

| 全局 | 功能 |
|---|---|
| `Ctrl+Alt+7` | 截图 |
| `Ctrl+Alt+8` | 取色 |
| `Ctrl+Alt+9` | 贴图（剪贴板） |
| `Ctrl+Alt+0` | 历史记录 |
| `Ctrl+Shift+1` | 录制 GIF（开始/停止） |

截图 overlay 内：`Ctrl+G` 录制选区为 GIF、`Ctrl+U` 上传图床、`Ctrl+D` 自动打码、`Ctrl+S` 另存、`Enter` 复制、`Ctrl+P` 贴图。完整列表见 WaySetting（托盘 → 设置）。

## 构建

依赖：Rust 1.85+（edition 2024）、cairo/pango 开发库、PipeWire ≥ 1.0 开发库（`libpipewire-0.3-dev`，仅构建时；Ubuntu 24.04+ / Debian 13+）、`ffmpeg`（GIF 录制运行时依赖）、tesseract-ocr（OCR/打码可选）、curl（PicGo HTTP 上传）。

```sh
cargo build --release
./target/release/waypin daemon &   # 或用 systemd user unit
```

KDE 下 KWin ScreenShot2 授权需要安装 desktop 文件：

```sh
./target/release/waypin install-desktop
```

## CLI

```sh
waypin upload [file] [--format url|markdown|html] [--no-copy]  # 上传图床（文件/剪贴板 GIF 保留动画）
waypin redact-scan [file]                                       # 隐私打码扫描（输出 JSON 遮挡框）
waypin ocr [file]                                               # 文字识别
waypin qr [file] [--json] [--open]                              # 识别二维码，--open 用浏览器打开链接
waypin record [--output f.gif] [--fps 30] [--duration 秒]       # 录制 GIF（整屏；Ctrl+C 或 --stop 停止）
              [--region X,Y,W,H] [--no-cursor]
waypin record --stop                                            # 停止守护进程或独立 CLI 的 GIF 录制
waypin config                                                   # 打印配置（密钥打码）
waypin mcp                                                      # MCP stdio 服务
waypin doctor                                                   # 环境诊断
```

## 配置

`~/.config/waypin/config.toml`（WaySetting GUI 可改大部分项）。上传相关：

```toml
picgo_backend = "auto"        # auto | server | cli | off
picgo_server_url = ""         # 空 = 从 picgo_config 读 host/port
picgo_config = "~/.config/picgo/data.json"
upload_copy_format = "auto"   # auto | url | markdown | html
upload_timeout_secs = 60
```

GIF 录制相关（也可在 WaySetting「快捷键」Tab 修改录制快捷键）：

```toml
hotkey_record = "CTRL+SHIFT+1"   # 开始/停止 GIF 录制
record_dir = "~/Videos/WayPin"   # 默认输出目录（.gif）
record_fps = 30                  # GIF 帧率 1–120
```

首次录制时 KDE 会弹出屏幕共享授权窗（选择显示器或「共享完整工作区」）；选择结果由 portal 的恢复令牌记住，保存在 `~/.local/share/waypin/screencast/<app-id>.token`，之后的录制会自动恢复、不再弹窗。删除对应令牌文件即可重新选择。

环境变量覆盖：`WAYPIN_PICGO_BACKEND/_SERVER_URL/_CONFIG/_SECRET/_CLI/_COPY_FORMAT`、`WAYPIN_OCR_API_URL` 等。

## MCP

```jsonc
// opencode.jsonc / claude_desktop_config.json
{ "mcpServers": { "waypin": { "command": "/path/to/waypin", "args": ["mcp"] } } }
```

工具：`waypin_screenshot`、`waypin_ocr`、`waypin_color_at`、`waypin_pin`、`waypin_history_list/get`、`waypin_ui_action`、`waypin_status`、`waypin_upload`、`waypin_redact_scan`、`waypin_qr` 等。`region` 支持双坐标系（相对全工作区截图 / 桌面绝对坐标）。详见[使用说明](docs/USAGE.md)。

## 隐私

- 自动打码与 OCR 默认完全本地（tesseract）；仅在显式配置 `ocr_api_url` 时才外传文字图片
- PicGo 上传是用户显式触发的操作，上传目标为用户自己配置的图床
- 打码遮挡使用不透明纯色填充（模糊/马赛克可被 AI 还原，纯色不可逆）

## License

版权所有（All rights reserved）。仅供个人使用，未经授权不得商用或再分发。
