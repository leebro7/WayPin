# WayPin 使用说明

Wayland 原生截图、标注、贴图、取色工具，对标 Snipaste，针对 KDE Plasma 6 Wayland 调优。

> 📚 文档导航：[安装教程](INSTALL.md) · [使用说明](USAGE.md) · [架构](ARCHITECTURE.md) · [Agent 指南](AGENT.md)

## 安装

详细安装步骤（发行包 / 源码 / 排障）见 [INSTALL.md](INSTALL.md)。

### 依赖

- KDE Plasma 6（Wayland 会话）；其他实现 wlr-layer-shell / wlr-screencopy 的合成器亦可
- 构建依赖：Rust 1.85+、`libcairo2-dev`、`libpango1.0-dev`
- 可选：`tesseract-ocr`（OCR / 自动打码）、`curl`（PicGo HTTP 上传）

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

### 截图 overlay 内

WaySetting 设置窗口支持：**按住标题栏拖动**移动窗口、**拖拽右下角斜纹 grip** 调整大小（620×540 起，由合成器原生处理，无残影）。

| 快捷键 | 功能 |
|---|---|
| `Ctrl+D` | 自动打码敏感信息 |
| `Ctrl+U` | 上传到图床（PicGo） |
| `Ctrl+S` / `Ctrl+Shift+S` | 快捷保存 / 另存为 |
| `Ctrl+P` | 贴图 |
| `Enter` / `Esc` | 复制 / 取消 |
| `G` | 矩形/椭圆填充开关 |

### 贴图窗口内

| 快捷键 | 功能 |
|---|---|
| 滚轮 | 缩放 |
| `Ctrl+O` | OCR 识别贴图文字 |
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

`Ctrl+Alt+9` 把剪贴板内容贴到屏幕（支持图片、GIF、颜色文本、HTML、纯文本回退链）。滚轮缩放，右键菜单可旋转/翻转/调透明度/继续标注/OCR/上传。

### 二维码识别

- 截图标注阶段按 `Ctrl+Q`：识别选区里的二维码，内容复制到剪贴板并弹通知
- 贴图按 `Ctrl+Q`（编辑和非编辑状态均可）
- 托盘菜单 → 识别二维码（剪贴板图片）
- 命令行：`waypin qr 图片.png` 或 `waypin qr`（读剪贴板图片），`--json` 输出内容 + 像素坐标/版本，`--open` 立即用浏览器打开 http/https 链接
- 纯 Rust 离线解码（`rqrr`），无外部依赖；支持一张图多个二维码（换行连接），小图自动 2× 放大重试
- MCP：`waypin_qr {path|clipboard|region}`；IPC：`qr-clipboard`
- **可选自动打开浏览器**：WaySetting →「截图与标注」打开「识别二维码后打开链接（浏览器）」（配置 `qr_open_url = true`，默认关闭）。仅对 `http://` / `https://` 链接生效，内容照常复制到剪贴板。打开命令 `qr_open_cmd` 默认 `xdg-open`，可改成 `firefox`、`google-chrome` 或带参数的命令（按空白分词，URL 作为最后一个参数追加，不经过 shell）；命令找不到时不阻塞，仅日志警告。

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

后端策略 `auto`：优先 PicGo GUI HTTP 服务（36677），失败回退 PicGo-Core CLI。上传成功后按配置复制链接（`auto` 跟随 PicGo 的 `pasteStyle`）。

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

## License

版权所有（All rights reserved）。仅供个人使用，未经授权不得商用或再分发。
