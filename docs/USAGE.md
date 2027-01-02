# WayPin 使用说明

Wayland 原生截图、标注、贴图、取色、GIF 录制工具，对标 Snipaste，针对 KDE Plasma 6 Wayland 调优。

> 📚 文档导航：[安装教程](INSTALL.md) · [使用说明](USAGE.md) · [架构](ARCHITECTURE.md) · [Agent 指南](AGENT.md)

## 安装

详细安装步骤（发行包 / 源码 / 排障）见 [INSTALL.md](INSTALL.md)。

### 依赖

- KDE Plasma 6（Wayland 会话）；其他实现 wlr-layer-shell / wlr-screencopy 的合成器亦可
- 构建依赖：Rust 1.85+、`libcairo2-dev`、`libpango1.0-dev`
- 可选：`tesseract-ocr`（OCR / 自动打码）、`curl`（PicGo HTTP 上传）、`ffmpeg`（GIF 录制必需；未安装时仅 GIF 录制不可用）
- 构建时还需要 `libpipewire-0.3-dev`（含 `libspa-0.2-dev`，PipeWire ≥ 1.0，Ubuntu 24.04+ / Debian 13+ 的 `pipewire` crate 绑定要求）；`ffmpeg` 在运行时以子进程调用

### 构建

```sh
git clone https://github.com/leebro7/waypin.git
cd waypin
cargo build --release
```

### 运行

```sh
./target/release/waypin daemon &          # 前台 daemon（托盘 + 快捷键 + IPC）
./target/release/waypin start             # 后台启动
./target/release/waypin install-desktop   # 安装 .desktop（KWin ScreenShot2 授权需要）
./target/release/waypin autostart on      # 开机自启
```

## 快捷键

### 全局（XDG Portal，可在 WaySetting 修改）

| 快捷键 | 功能 |
|---|---|
| `Ctrl+Alt+7` | 截图 |
| `Ctrl+Alt+8` | 取色 |
| `Ctrl+Alt+9` | 贴图（剪贴板内容） |
| `Ctrl+Alt+0` | 历史记录 |
| `Ctrl+Shift+1` | 录制 GIF（开始/停止） |

### 截图 overlay 内

WaySetting 设置窗口支持：**按住标题栏拖动**移动窗口、**拖拽右下角斜纹 grip** 调整大小（620×540 起，由合成器原生处理，无残影）。

| 快捷键 | 功能 |
|---|---|
| `Ctrl+D` | 自动打码敏感信息 |
| `Ctrl+O` | OCR 识别选区文字（复制到剪贴板；工具栏 OCR 按钮同效） |
| `Ctrl+U` | 上传到图床（PicGo） |
| `Ctrl+S` / `Ctrl+Shift+S` | 快捷保存 / 另存为 |
| `Ctrl+P` | 贴图 |
| `Ctrl+G` | 录制选区为 GIF（先关闭 overlay，再录制选区） |
| `Enter` / `Esc` | 复制 / 取消 |
| `G` | 矩形/椭圆填充开关 |

### 贴图窗口内

| 快捷键 | 功能 |
|---|---|
| 滚轮 | 缩放 |
| `Ctrl+O` | OCR 识别贴图文字 |
| `Ctrl+Space` / `,` `.` | GIF 动图播放暂停 / 上一帧下一帧 |
| `Ctrl+Q` | 识别二维码（截图选区 / 贴图） |
| `Ctrl+U` | 上传贴图到图床 |
| 右键菜单 | 复制/保存/编辑/OCR/上传/关闭等 20 项 |
| 双击 | 进入编辑模式（可继续标注） |

## 各功能用法

### 截图与标注

`Ctrl+Alt+7` 框选（自动吸附检测到的 UI 元素）→ 工具栏选择画笔：矩形、椭圆、箭头、直线、画笔、荧光笔、马赛克、模糊、步数标号、文字（支持 fcitx5 输入中文）。`Enter` 复制到剪贴板，`Ctrl+S` 快捷保存到默认目录。

### 隐私自动打码

框选后按 `Ctrl+D`（或点工具栏遮挡图标）：本地 OCR + 规则引擎识别手机号、身份证号、银行卡号、邮箱、IP、API 密钥、JWT、网址、验证码、微信号、QQ 号、订单号、密码、姓名、地址等，自动生成**不透明纯色**遮挡矩形。

- 全程本机处理，无任何数据外传
- 遮挡可手动拖动、删除（误报偏宽是故意设计，宁多勿漏）
- ⚠️ 不要用模糊/马赛克遮挡敏感信息（可被 AI 还原），WayPin 打码一律纯色填充

### 取色

`Ctrl+Alt+8` 打开放大镜：左键复制 `#RRGGBB[AA]` + `rgba()` 两行；`Shift+左键` 仅复制 HEX；`Shift+右键` 仅复制 RGB。

### 贴图

`Ctrl+Alt+9` 把剪贴板内容贴到屏幕（支持图片、GIF、颜色文本、HTML、纯文本回退链）。`waypin pin 图片.gif` 或 MCP `waypin_pin {path}` 也可以直接贴 GIF 文件。滚轮缩放，右键菜单可旋转/翻转/调透明度/继续标注/OCR/上传。

### GIF 动图

- 剪贴板 GIF 和 GIF 文件都按原帧延时循环播放；`Ctrl+Space` 播放/暂停，`,` / `.` 逐帧浏览（暂停），右键菜单同样提供帧控制
- **复制**：未修改的动图贴图 `Ctrl+C`（或右键复制）复制原始 `image/gif` 到剪贴板，粘贴到聊天/浏览器仍保持动画
- **保存**：快捷保存 `Ctrl+S` / 另存为 `Ctrl+Shift+S` 在未修改时原样写出 `.gif` 文件；另存为选择非 `.gif` 扩展名则保存当前帧静态图
- **上传**：贴图、托盘/CLI/MCP 上传 GIF 文件或剪贴板 GIF 时上传原始 GIF 字节（保留动画，不重编码成 PNG）；截图/选区上传仍是静态 PNG
- 一旦对 GIF 贴图做了标注修补、缩放、旋转或翻转，复制/保存/上传会自动改为当前渲染帧的静态图；重新贴一张可恢复动画输出

### 二维码识别

- 截图标注阶段按 `Ctrl+Q`：识别选区里的二维码，内容复制到剪贴板并弹通知
- 贴图按 `Ctrl+Q`（编辑和非编辑状态均可）
- 托盘菜单 → 识别二维码（剪贴板图片）
- 命令行：`waypin qr 图片.png` 或 `waypin qr`（读剪贴板图片），`--json` 输出内容 + 像素坐标/版本，`--open` 立即用浏览器打开 http/https 链接
- 纯 Rust 离线解码（`rqrr`），无外部依赖；支持一张图多个二维码（换行连接），小图自动 2× 放大重试
- MCP：`waypin_qr {path|clipboard|region}`；IPC：`qr-clipboard`
- **可选自动打开浏览器**：WaySetting →「截图与标注」打开「识别二维码后打开链接（浏览器）」（配置 `qr_open_url = true`，默认关闭）。仅对 `http://` / `https://` 链接生效，内容照常复制到剪贴板。打开命令 `qr_open_cmd` 默认 `xdg-open`，可改成 `firefox`、`google-chrome` 或带参数的命令（按空白分词，URL 作为最后一个参数追加，不经过 shell）；命令找不到时不阻塞，仅日志警告。

### GIF 录制

WayPin 只保留 **GIF 录制**（MP4/WebM、音频、延迟开启、分应用音频等完整录屏能力在独立的 **[WayRecording](https://github.com/leebro7/WayRecording)** 应用里，不在本仓库）。录制基于 XDG Portal ScreenCast + PipeWire 采集，外部 `ffmpeg` 编码 GIF，默认 30 fps 保存到 `~/Videos/WayPin/`。

| 入口 | 操作 |
|---|---|
| 截图 overlay 内 | 选区后按 `Ctrl+G` 或点工具栏 GIF 按钮：关闭 overlay 后录制当前选区（画面不含工具栏），选区大小即 GIF 尺寸 |
| 全局快捷键（默认 `Ctrl+Shift+1`） | 开始 / 停止 GIF 录制（WaySetting「快捷键」Tab 或 `hotkey_record` 可改） |
| 托盘菜单 | 「录制 GIF」/「停止录制 GIF」（录制中动态切换） |
| CLI | `waypin record [--output 文件.gif] [--fps N] [--duration 秒] [--region X,Y,W,H] [--no-cursor]` |
| 停止 | 再按一次录制快捷键 / 托盘「停止录制 GIF」/ `waypin record --stop` / 独立 CLI 按 `Ctrl+C` |

- **首次授权**：第一次开始录制时 KDE 弹出「与 … 共享屏幕」窗口，选择要录的显示器、或「共享完整工作区」（多显示器整块工作区，单个视频流），可勾选「允许在未来会话中恢复」。选择后 WayPin 把 portal 返回的恢复令牌保存到 `~/.local/share/waypin/screencast/<app-id>.token`，之后会直接恢复同一选择、不再弹窗；删除该令牌文件可重新选择。守护进程的 app id 是 `waypin`；在终端/其他程序里运行 CLI 时 app id 跟随该程序（各自拥有独立令牌）。
- **overlay 选区 GIF**：`Ctrl+G` / 工具栏 GIF 按钮使用当前选区的工作区坐标作为录制区域；要求所选屏幕/工作区包含该选区（例如令牌恢复的是「共享完整工作区」，多显示器选区都能录；若只恢复了单个显示器而选区在其他屏幕，会提示区域不在所选屏幕）。overlay 先关闭再调用 portal，因此录到的 GIF 不会出现 overlay 的暗化蒙层或工具栏。
- **输出与配置**：默认目录 `record_dir = "~/Videos/WayPin"`，文件名沿用 `filename_template`，帧率 `record_fps`（1–120）在 `~/.config/waypin/config.toml` 配置；`hotkey_record` 可在 WaySetting「快捷键」Tab 修改。CLI `--output` 扩展名需为 `.gif`（省略扩展名会自动补 `.gif`）；`waypin config` 不再有 `record_format`（WayPin 只支持 GIF）。
- **区域录制**：`--region X,Y,W,H` 使用逻辑工作区坐标（与截图坐标系一致，例如本机整块工作区 `4600x1920`）；只录所选屏幕与区域的交集，超出部分会裁剪并告警，完全在所选屏幕外则报错。
- **录制控制**：`--duration 秒` 到点自动结束；`--fps` 默认 30（1–120）；`--no-cursor` 不把鼠标指针嵌入画面（默认嵌入，由 KDE 在流中合成）。停止时即使仍停在 portal 授权弹窗阶段也会立刻关闭弹窗并取消，不会留下空文件。
- **依赖**：录制使用 XDG Desktop Portal ScreenCast（KDE Plasma 6 自带）和系统 `ffmpeg`（需含 GIF 编码器，ffmpeg 默认自带）；没有 `ffmpeg` 时会直接报错提示安装，不影响其他功能。WayPin 只录制 GIF，不采集音频。
- **诊断**：`waypin doctor` 会显示 ffmpeg 版本、GIF 编码器状态与当前 GIF 录制配置。

### OCR 文字识别

- 贴图右键 → 识别文字（`Ctrl+O`）
- 托盘菜单 → 文字识别（剪贴板图片）
- CLI：`waypin ocr [图片路径]`（省略则读剪贴板）

默认本地 tesseract，首次使用自动下载中文语言包到 `~/.local/share/waypin/tessdata/`。

### PicGo 图床上传

前置：本机装有 [PicGo](https://github.com/Molunerfinn/PicGo)（GUI 或 Core CLI 均可）。

| 入口 | 操作 |
|---|---|
| 截图 overlay | `Ctrl+U` |
| 贴图右键菜单 | 上传到图床 |
| 历史面板 | 「上传」按钮 |
| 托盘菜单 | 上传到图床（剪贴板图片） |
| CLI | `waypin upload [file] [--format url\|markdown\|html] [--no-copy]` |
| MCP | `waypin_upload` |

后端策略 `auto`：优先 PicGo GUI HTTP 服务（36677），失败回退 PicGo-Core CLI。上传成功后按配置复制链接（`auto` 跟随 PicGo 的 `pasteStyle`）。文件路径和剪贴板上传保留原始图片编码（GIF 动画、JPEG/WebP 原质量）；仅截图/选区/打码合成图编码为 PNG。

配置（`~/.config/waypin/config.toml` 或 WaySetting「上传」Tab）：

```toml
picgo_backend = "auto"        # auto | server | cli | off
picgo_server_url = ""         # 留空 = 从 picgo_config 读 host/port
picgo_config = "~/.config/picgo/data.json"
picgo_secret = ""             # PicGo HTTP secret
upload_copy_format = "auto"   # auto | url | markdown | html
upload_timeout_secs = 60      # 5–300
```

### 历史记录

`Ctrl+Alt+0` 打开历史面板：方向键选择、`Enter` 复制、`Ctrl+P` 贴图、`Ctrl+U` 上传、`R` 回放到屏幕、`Del` 删除。历史存于 `~/.local/share/waypin/history/`。

## MCP（AI agent 接入）

```jsonc
// opencode.jsonc / claude_desktop_config.json
{
  "mcpServers": {
    "waypin": { "command": "/path/to/waypin", "args": ["mcp"] }
  }
}
```

13 个工具：`waypin_screenshot`、`waypin_ocr`、`waypin_qr`、`waypin_color_at`、`waypin_pin`、`waypin_history_list`、`waypin_history_get`、`waypin_ui_action`、`waypin_status`、`waypin_upload`、`waypin_redact_scan` 等。`region` 支持 `coordinate_space` 双坐标系（`screenshot` 相对全工作区截图 / `absolute` 桌面绝对坐标）。架构细节见 [ARCHITECTURE.md](ARCHITECTURE.md)。

## 配置

配置文件：`~/.config/waypin/config.toml`。GUI 修改入口：托盘 → 设置（WaySetting）。常用环境变量覆盖：`WAYPIN_PICGO_BACKEND/_SERVER_URL/_CONFIG/_SECRET/_CLI/_COPY_FORMAT`、`WAYPIN_OCR_API_URL/_API_KEY/_TIMEOUT`。

## 排障

| 现象 | 处理 |
|---|---|
| 快捷键无响应 | `waypin doctor`；确认 portal 服务正常、重跑 `install-desktop` |
| OCR 报「未识别到文字」 | 确认装了 `tesseract-ocr`；查看 `~/.local/share/waypin/tessdata/` |
| 上传失败 | PicGo GUI 未启动时会走 CLI 回退（首次约 2s）；`waypin config` 检查配置 |
| 剪贴板贴图失败 | 确认合成器实现 `wlr-data-control` / `ext-data-control`（KWin 支持） |
| daemon 异常 | `journalctl --user -u app-waypin -f`（systemd unit 方式运行时） |
| GIF 录制报「未找到 ffmpeg」 | 安装系统 ffmpeg：`sudo apt install ffmpeg`，再用 `waypin doctor` 确认 GIF 编码器 |
| 每次录制都弹共享弹窗 | 删除 `~/.local/share/waypin/screencast/` 下对应令牌后重新选择并允许恢复；检查该目录是否可写 |
| `--region` / overlay 选区报不在屏幕区域 | 区域使用工作区逻辑坐标；确认 portal 恢复的是包含选区的屏幕/工作区（删除令牌重新选择「共享完整工作区」） |
| 按热键没开始 GIF 录制 | 查看 `journalctl --user -u app-waypin`；确认 KDE 全局快捷键里 WayPin 的「录制 GIF（开始/停止）」绑定正确 |

## License

版权所有（All rights reserved）。仅供个人使用，未经授权不得商用或再分发。
