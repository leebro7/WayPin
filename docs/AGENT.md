# WayPin Agent Guide（AI agent 阅读用）

本文档供 AI agent（Claude / OpenCode / 其他 MCP 客户端）使用 WayPin 的 MCP 工具。面向人类的使用说明见 [USAGE.md](USAGE.md)。

## 接入

```jsonc
// opencode.jsonc / claude_desktop_config.json / codex mcp 配置
{
  "mcpServers": {
    "waypin": { "command": "/path/to/waypin", "args": ["mcp"] }
  }
}
```

要求 daemon 正在运行（`waypin start`）。MCP stdio 服务与 daemon 通过 Unix socket IPC 通信；部分工具（`waypin_upload`、`waypin_redact_scan`、`waypin_qr`、`waypin_ocr` 的 path/clipboard 模式）独立于 daemon 直接执行。

## 工具速查（13 个）

| 工具 | 用途 | 关键参数 |
|---|---|---|
| `waypin_screenshot` | 截取全工作区，返回图 + 元数据 | `region`、`coordinate_space`、`save` |
| `waypin_ocr` | OCR 识别图片/屏幕区域/剪贴板图片 | `path`/`clipboard`/`region` 三选一 |
| `waypin_redact_scan` | 隐私敏感信息扫描，返回遮挡矩形 | 同上三选一 |
| `waypin_qr` | 二维码解码，返回内容与图片像素坐标 | 同上三选一；纯本地无需外部程序 |
| `waypin_upload` | 上传到用户 PicGo 图床 | 同上三选一；`format`、`copy` |
| `waypin_color_at` | 指定像素取色 | `x`、`y`、`coordinate_space` |
| `waypin_pin` | 贴图到屏幕 | `path`/`clipboard`；`x`/`y`（默认 absolute） |
| `waypin_history_list` | 列出历史截图 | `limit` |
| `waypin_history_get` | 取历史截图元数据+预览 | `id`（省略取最新） |
| `waypin_ui_action` | 触发桌面交互动作 | `action` |
| `waypin_clipboard_get_text` | 读剪贴板文本 | — |
| `waypin_copy_text` | 写文本到剪贴板 | `text` |
| `waypin_status` | daemon / 输出 / 功能状态 | — |

## 坐标系（最重要）

- **`screenshot`（默认，多数工具）**：`(0,0)` 为**全工作区截图左上角**，逻辑像素。多显示器按整个工作区拼接（本机：HDMI-A-1 `0,680 1600x900`、eDP-1 `1600,293 1920x1080`、DP-2 `3520,0 1080x1920`，工作区 `(0,0,4600,1920)`）
- **`absolute`**：桌面绝对坐标。`waypin_pin` 的 x/y 默认 absolute，其余工具默认 screenshot
- 传错值会报错；返回 JSON 里的 `coordinates` 同时给两套原点和换算比例
- 返回给模型的预览图最长边 ≤1600，**不要**用它量精确像素或读小字；精确取色用 `waypin_color_at`，小字用 `waypin_ocr {region}`

## 典型工作流

### 看屏幕上某块内容

```
waypin_screenshot {region: {x, y, width, height}}   → 先粗看
waypin_ocr {region: {...}}                          → 提取文字（小字/密集文字）
waypin_color_at {x, y}                              → 精确像素取色
```

### 截图并分享

```
waypin_screenshot {region, save: true}   → 拿到 saved_path
waypin_upload {path: saved_path}         → 返回 url/markdown/html，默认已复制链接
```

⚠️ `waypin_upload` 是**真实外传操作**（上传到用户自己的图床），仅在用户明确要求上传/分享时调用。

### 隐私检查

```
waypin_redact_scan {path: "screenshot.png"}
```

返回 `hits[]`（`label`/`text`/`x,y,w,h`，图片像素坐标）。要点：

- 全本地 OCR + 规则（手机号/身份证/银行卡/邮箱/IP/API 密钥/JWT/网址/验证码/微信号/QQ/订单/密码/姓名/地址），无外传
- **遮挡必须用不透明纯色**（PIL/ImageMagick 实心矩形即可）；勿用模糊/马赛克（可被 AI 还原）
- 规则偏保守（宁多勿漏），调用方可自行剔除明显误报

### 触发桌面交互

```
waypin_ui_action {action: "capture"}    → 打开截图框选（用户继续手动操作）
waypin_ui_action {action: "pick-color"} → 打开取色器
waypin_ui_action {action: "history"}    → 打开历史
waypin_ui_action {action: "close-popups"} → 关闭所有贴图/弹窗（会清掉用户贴图，谨慎）
```

调用立即返回 `queued: true`，**不代表操作已完成**——需要等待用户或用 `waypin_screenshot` 轮询确认。

### 自动化流程（无需真人交互）

贴图（`waypin_pin`）、上传、打码扫描、OCR、剪贴板读写都可以全自动执行；`ui_action` 打开的 GUI 界面则依赖用户操作。

## 行为边界与注意事项

1. `waypin_pin` 会在用户屏幕上叠加常驻窗口；用完应提示用户或 `close-popups` 清理
2. `close-popups` 会关闭**用户自己**贴的所有图，仅用户要求时使用
3. `waypin_upload` / `waypin_copy_text` 都有副作用（外传 / 改剪贴板），按最小惊讶原则使用
4. OCR 默认本地 tesseract；若用户配置了 `ocr_api_url` 则走远程 API（读配置，agent 无法感知）
5. 打码扫描要求 tesseract 可用；不可用时返回错误，可建议用户 `sudo apt install tesseract-ocr`
6. daemon 未运行时多数工具报错；可建议 `waypin start`
7. 历史文件路径可直接当普通文件用（`path` 参数），历史目录 `~/.local/share/waypin/history/`
8. WayPin 只保留 GIF 录制，且未暴露为 MCP 工具（首次需用户在 KDE 共享弹窗中授权）；用户明确要求时可执行 `waypin record --duration N --output /path/file.gif`，或让用户在截图 overlay 里按 `Ctrl+G` / 用全局快捷键 / 托盘启动；MP4/WebM 等完整录屏在独立的 [WayRecording](https://github.com/leebro7/WayRecording) 应用中
