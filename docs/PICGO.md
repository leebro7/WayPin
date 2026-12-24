# WayPin 技术文档：PicGo 集成协议（`picgo.rs`）

## 后端选择

`picgo_backend`（配置 / `WAYPIN_PICGO_BACKEND`）：

| 值 | 行为 |
|---|---|
| `auto`（默认） | PicGo GUI HTTP 探测成功 → HTTP 上传；否则回退 CLI |
| `server` | 仅 HTTP，失败即报错 |
| `cli` | 仅 PicGo-Core CLI |
| `off` | 禁用上传 |

`auto` 回退失败时报错同时给出两段原因：`HTTP 服务不可用（原因）；CLI 回退失败（原因）`。

## PicGo GUI HTTP 协议（server）

- 地址：`picgo_server_url`；为空时从 `picgo_config`（默认 `~/.config/picgo/data.json`）读 `settings.server.host/port`（默认 `localhost:36677`）。host 为 `0.0.0.0` / `::` 时探测改连 `127.0.0.1`。
- 探活：`GET <base>/heartbeat` → 200 `{"success":true,"result":"alive"}`（免鉴权）。
- 上传：`POST <base>/upload`，JSON body `{"list": ["/abs/path/a.png", …]}`。
  - 鉴权：`Authorization: Bearer <secret>` 或 `x-picgo-secret: <secret>`（secret 来自 `picgo_secret` / `WAYPIN_PICGO_SECRET` / PicGo `settings.server.key`）。
  - 成功 200：`{"success":true,"result":["url1",…],"items":[{"imgUrl":…}]}` —— 解析兼容数组 / `result` 为字符串 / 多行 / `items[].imgUrl`。
  - 失败：401（鉴权错误）/ 400（无图片）/ 500（上传失败），读取 `message` 拼进错误。
- 传输用 `curl` 子进程：密钥经临时配置文件（`-K`）传递，**不出现在 argv / 日志**；`--connect-timeout` + `--max-time` 双超时；`-w "\n%{http_code}"` 解析状态码；响应非法 JSON 报错。

## PicGo-Core CLI 协议（cli）

- 探测顺序：`picgo_cli_path` → PATH → `~/.config/picgo/node_modules/.bin/picgo` → `~/.local/bin` → `~/.npm-global/bin` → nvm 各版本 bin。子进程 PATH 用 `cli_path_env` 主动补齐（systemd 环境 PATH 往往不含 nvm）。
- 命令：`picgo upload <abs path>`（`-c` 需绝对路径）。
- **坑**：CLI 的 WARN/ERROR/堆栈全部写 **stdout** 且**退出码恒为 0**。成功判定只能依赖 `strip_ansi` 后提取 `[PicGo SUCCESS]:` 后的 URL；提取不到 URL 即失败。
- 传不存在的文件会回落读剪贴板——WayPin 永远先写 0600 临时 PNG（`TempFile` RAII 自动清理）再传路径。
- 子进程超时（`upload_timeout_secs`，5–300s，默认 60）到点 kill；stdout/stderr 用独立线程读取避免管道满阻塞。
- 刚写完的脚本/二进制 spawn 可能 `ETXTBSY`，spawn 处带 25×10ms 重试。

## 链接格式与复制

| `upload_copy_format` | 剪贴板内容 |
|---|---|
| `auto`（默认） | 跟随 PicGo `settings.pasteStyle`：`markdown` → `![](url)`，`html` → `<img src="url"/>`，其它 → 纯 URL |
| `url` | 纯 URL（多图换行连接） |
| `markdown` | 每图一行 `![](url)` |
| `html` | 每图一行 `<img src="url"/>` |

`encodeOutputURL=true`（PicGo 设置）时 URL 中文路径做百分号编码。

## 配置优先级

每个字段：`WAYPIN_PICGO_*` 环境变量 > `~/.config/waypin/config.toml` > 内置默认。
环境变量全集：`WAYPIN_PICGO_BACKEND / _SERVER_URL(别名 _URL) / _CONFIG / _SECRET / _CLI / _COPY_FORMAT`。
注意：**上传超时没有环境变量**，只能改 `upload_timeout_secs`。

## 短命进程剪贴板

CLI（`waypin upload`）成功后用 `copy_text_detached`：fork `setsid` 助手进程跑隐藏子命令 `__clipboard-hold-text`，`foreground(true)` 持有选区。**不要**改回普通 `copy_text`——CLI 进程一退出剪贴板就没了。

## 线程模型

daemon 侧上传跑在专用 worker 线程（`waypin-picgo`），结果经 `upload_channel` 回主线程 `finish_upload`（写剪贴板 + 通知）；`upload_busy` 防并发。CLI / MCP 路径是同步直调，复制剪贴板同样走 detached 助手（MCP 的服务进程是长命的，普通 copy 也可用）。

相关：[ARCHITECTURE.md](ARCHITECTURE.md) · [DEBUG.md](DEBUG.md)
