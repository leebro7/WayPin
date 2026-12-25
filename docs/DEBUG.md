# WayPin 技术文档：调试指南

## 日志

daemon 日志进 journal（systemd user unit）：

```sh
journalctl --user -u app-waypin -f          # 实时
journalctl --user -u app-waypin --since "-5 min"
```

应用自身用 `env_logger`，`RUST_LOG=debug` 可看更多（临时前台跑：`RUST_LOG=debug waypin daemon`）。

## 诊断

```sh
waypin doctor     # 会话类型 / daemon / desktop 授权 / 输出列表
waypin config     # 打印配置（secret/key 自动打码）
waypin status     # MCP 工具也有同名 waypin_status
```

## Debug IPC（无 GUI 自动化测试通道）

`waypin debug <args…>` 向 daemon 注入模拟事件，**无需注入真实键鼠**。命令表：

### overlay

| 命令 | 作用 |
|---|---|
| `debug ov-start x y w h` | 在已打开的 overlay 中设定选区（工作区逻辑坐标），进入标注阶段 |
| `debug ov-pointer action wx wy` | 模拟指针（`x y` / `down` / `up` 等） |
| `debug ov-key spec` | 模拟按键（如 `enter`、`ctrl+s`） |
| `debug ov-mods spec` | 设置修饰键 `none` / `shift` / `ctrl`（**用完设回 none**，否则后续测试带残键） |
| `debug ov-type text` | 注入文本到文字工具 |
| `debug ov-toolbar name` | 点工具栏按钮（`pin` / `copy` / `upload` / `redact` / `save` …；需先有选区） |
| `debug ov-autoredact` | 触发隐私打码扫描（等价 Ctrl+D） |
| `debug ov-key ctrl+q` | 识别选区二维码（等价 Ctrl+Q）；debug 键名支持 `q` |
| `debug ov-state` | 打印 overlay 状态：phase / sel / tool / shapes（含每个 shape 的几何与 fill） |

### 贴图（pin）

| 命令 | 作用 |
|---|---|
| `debug pins` | 列出所有贴图（位置/尺寸/缩放/shapes） |
| `debug pin-pointer i action wx wy` | 模拟贴图指针事件 |
| `debug pin-key i spec` / `debug pin-mods spec` | 按键 / 修饰键 |
| `debug pin-toolbar i name` | 点贴图工具栏按钮 |
| `debug pin-edit i` / `debug pin-exit i` | 进入/退出编辑 |
| `debug pin-copy i` / `pin-save i` / `pin-save-as i` | 复制 / 保存 |
| `debug pin-zoom i f` / `pin-rotate i deg` | 缩放 / 旋转 |
| `debug pin-upload i` | 上传贴图到图床 |
| `debug pin-reset i` | 重置贴图变换 |

示例（截图 → 自动打码全流程）：

```sh
waypin capture; sleep 1
waypin debug ov-start 100 100 200 150
waypin debug ov-autoredact; sleep 3
waypin debug ov-state        # shapes=6 fill=true …
```

## 二维码识别测试

测试素材可直接用 `qrencode` 生成（仓库内置 `tests/data/qr_hello.png`，内容 `https://github.com/leebro7/WayPin`）：

```sh
qrencode -s 8 -m 4 -o /tmp/qr.png "https://example.com"
waypin qr /tmp/qr.png                 # 纯文件解码
waypin qr /tmp/qr.png --json          # 含 x/y/width/height/version
wl-copy --type image/png < /tmp/qr.png && waypin qr   # 剪贴板图片
```

e2e（daemon）：把图片用外部看图程序全屏显示（如 `gwenview --fullscreen /tmp/qr.png`，WayPin 截图会排除自身窗口），`waypin capture` → `waypin debug ov-start 0 0 4600 1920` → `waypin debug ov-key ctrl+q` → 剪贴板应为二维码内容；`debug ov-key esc` 关闭 overlay。

MCP：`waypin_qr {path|clipboard|region}` 返回 `count/text/codes[]` JSON。

测试自动打开浏览器但不想真的弹窗：把 `qr_open_cmd` 指向记录参数的小脚本（如 `qr_open_cmd = "/tmp/opencode/mock_open.sh"`），CLI 用 `waypin qr x.png --open`，daemon 路径设 `qr_open_url = true` 后跑 `qr-clipboard`，查看脚本日志里的 URL。注意 `qr_open_cmd` 按空白拆词调 `Command`，不经过 shell。

## GIF 动图测试

生成多帧 GIF（示例用 PIL）：

```python
from PIL import Image
frames=[Image.new("RGB",(80,60),c) for c in [(220,60,60),(60,180,90),(60,90,220)]]
frames[0].save("/tmp/anim.gif", save_all=True, append_images=frames[1:],
               duration=[100,200,300], loop=0, disposal=2)
```

- `waypin pin /tmp/anim.gif` → `waypin debug pins` 日志应出现 `gif_frames=3 gif_index=... gif_playing=true gif_source_len=...`，隔 0.3s 再查 `gif_index` 会变化（播放中）
- `waypin debug pin-key 0 ctrl+space` 暂停、`comma`/`period` 切帧
- 复制：`waypin debug pin-copy 0` → `wl-paste --type image/gif | sha256sum` 与源文件一致
- 快捷保存：`waypin debug pin-save 0` → `~/Pictures/WayPin/WayPin_*.gif`（测试后清理）
- 上传：mock PicGo 日志 `/upload` 的 `list` 应为 `.gif` 路径（CLI `waypin upload x.gif`、MCP `waypin_upload {clipboard:true|path}`）
- 修改过的 GIF 贴图（标注/缩放/旋转/翻转）复制、保存、上传走当前渲染帧静态图

## 打码扫描调试

```sh
WAYPIN_REDACT_DEBUG=1 RUST_LOG=info waypin redact-scan img.png
# stderr 逐词打印: text (x,y,w,h) conf
```

排查顺序：OCR 词对不对（中文乱码 = 语言包/configs 问题，见 PROTOCOLS.md）→ 行拼接对不对 → 规则/边界 → 坐标映射。

## PicGo 上传调试

本地 mock server（协议见 [PICGO.md](PICGO.md)）：

```sh
# 临时把 daemon 指向 mock，避免真实上传
systemctl --user set-environment XDG_CONFIG_HOME=/tmp/mockcfg
systemctl --user restart app-waypin
# 测完必须恢复：
systemctl --user unset-environment XDG_CONFIG_HOME && systemctl --user restart app-waypin
```

CLI 直测（不影响 daemon 配置）：

```sh
WAYPIN_PICGO_BACKEND=server \
WAYPIN_PICGO_SERVER_URL=http://127.0.0.1:18999/ok \
WAYPIN_PICGO_SECRET=xxx \
waypin upload test.png --no-copy
```

⚠️ daemon 用真实配置时 `upload-clipboard` / 工具栏上传会**真实上传**到用户图床，测试用 mock 或加 `--no-copy`。

## 已知坑速查

| 坑 | 见 |
|---|---|
| layer-shell configure 前 attach buffer → 协议错误崩溃 | PROTOCOLS.md |
| margin 移动窗口残影；surface-local 指针漂移 | PROTOCOLS.md |
| CLI 短命进程剪贴板失效 | PICGO.md |
| PicGo CLI exit 0 但失败；错误日志在 stdout | PICGO.md |
| tessdata 缺 `configs/tsv` → TSV 静默降级纯文本 | REDACT_RULES.md / PROTOCOLS.md |
| CJK 单字分词导致正则失配 | REDACT_RULES.md |
| Rust regex 无 lookaround | REDACT_RULES.md |
| WayPin 截图排除自身窗口（拿自己贴图当测试靶永远截不到） | PROTOCOLS.md |

相关：[ARCHITECTURE.md](ARCHITECTURE.md) · [PROTOCOLS.md](PROTOCOLS.md)
