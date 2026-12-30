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
| `debug ov-pointer action wx wy` | 模拟指针（`x y` / `down` / `up` 等）；`action` 支持 `press` / `move` / `release` / `right` |
| `debug ov-pen action wx wy pressure` | 模拟数位板笔事件（`pressure` 为 0..1），用于验证压感笔画/线宽/橡皮半径 |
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

## GIF 录制测试

WayPin 0.3.0 起只保留 GIF 录制（overlay 选区 / 快捷键 / 托盘 / CLI）；MP4/WebM/音频等完整录屏在独立应用 wayrecording。

```sh
# CLI 整屏 GIF（首次会弹 KDE 共享弹窗，选显示器或「共享完整工作区」）
RUST_LOG=info,waypin=debug,zbus=warn waypin record --duration 1 --fps 15 --output /tmp/rec.gif
ffprobe -v error -show_entries format=duration:stream=codec_name,width,height,r_frame_rate,nb_frames -of default=nw=1 /tmp/rec.gif

# 区域裁剪（工作区逻辑坐标；需落在所选屏幕/工作区内）
waypin record --duration 1 --region 100,800,320,200 --output /tmp/rec_region.gif

# 不限时录制，随后停止（CLI 会写 $XDG_RUNTIME_DIR/waypin-record-<uid>.pid）
(waypin record --output /tmp/rec_stop.gif &); sleep 2; waypin record --stop

# 错误路径
waypin record --output /tmp/nope.mp4          # 仅保留 GIF 录制，扩展名需为 .gif
PATH=/nonexistent /usr/bin/timeout 5 /abs/path/waypin record --duration 1 --output /tmp/nope.gif  # 缺 ffmpeg
waypin record --duration 1 --region 9000,9000,100,100 --output /tmp/nope.gif                       # 区域在屏幕外
```

- **overlay 选区 GIF**：`waypin capture` 打开 overlay → `waypin debug ov-start <x> <y> <w> <h>` 设选区（逻辑工作区坐标）→ `waypin debug ov-key ctrl+g`（等价 overlay 内 `Ctrl+G` / 工具栏 GIF 按钮；`waypin debug ov-toolbar gif` 也可）。日志出现 `GIF record selection region=(...)`，随后 overlay 关闭、daemon 启动 GIF 录制，输出尺寸等于选区大小且画面不含 overlay 工具栏。**测试时确保 overlay 下方只有合成页面（如全屏 kiosk 的测试页），录完立即删除测试 GIF，避免保留桌面内容。**
- **恢复令牌**：首次选择屏幕后 portal 返回恢复令牌，保存在 `~/.local/share/waypin/screencast/<app-id>.token`；删除该目录下 `.token` 可强制重新弹窗。app id 取自 cgroup 的 systemd unit（daemon 是 `app-waypin.service` → `waypin`；从终端/IDE 里跑 CLI 则跟随那个程序的 app id，例如 `ai.opencode.desktop` 或 `default`），所以守护进程与不同终端各自记住自己的屏幕选择。overlay 选区 GIF 由 daemon 录制，使用 `waypin.token` 对应的屏幕/工作区。
- **daemon 录制**（不走 CLI）：

```sh
python3 -c 'import socket;s=socket.socket(socket.AF_UNIX);s.connect("/run/user/1000/waypin/ipc.sock");s.sendall(b"record\n");print(s.recv(32))'
# 观察 journal 出现 "record: capturing …" 后停止：
python3 -c 'import socket;s=socket.socket(socket.AF_UNIX);s.connect("/run/user/1000/waypin/ipc.sock");s.sendall(b"record-stop\n");print(s.recv(32))'
```

  托盘菜单项在录制期间会从「录制 GIF」切为「停止录制 GIF」；共享弹窗尚未确认时 `record-stop` 会通过 `Session.Close` 关闭弹窗并取消录制，journal 出现 `recording cancelled: 录制已取消`，不产生输出文件。
- **自动化点击 KDE 共享弹窗（仅测试用，不进产品）**：KDE 弹窗是 AT-SPI 可访问的 Qt 应用 `xdg-desktop-portal-kde`，frame 名称形如「与 WayPin 共享屏幕」/「与  共享屏幕」，内部 `button` 名称为 `笔记本屏幕`、`Lenovo Group Limited LEN TE20-14 (HDMI-A-1)`、`Dell Inc. DELL P2312H (DP-2)`、`共享完整工作区` 等，可用 python `gi.repository.Atspi` 的 `Atspi.Action.do_action(btn, 0)` 触发。点击「共享完整工作区」得到一个 `4600x1920` 的单一流（此时 portal 不返回 `position`，按工作区原点 `(0,0)` 处理）。
- **实测（2026-12-27，KDE 6.6.7 / ffmpeg 8.0.1 / WayPin 0.3.0）**：CLI 区域 GIF `320x200`、15 fps、15 帧、1.00 s；overlay 选区 `(1700,400,800,500)` 经 `Ctrl+G` 录制得到 `800x500`、30 fps、49 帧、1.63 s，画面只含选区内容（overlay 已在录制前关闭）。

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
| GIF 录制只有几帧/时长极短（KWin 只按 damage 推帧，必须按目标帧率固定时间线补发最新帧） | 见上文「GIF 录制测试」 |
| 共享完整工作区流没有 `position` 属性（按 `(0,0)` 处理）；恢复到「共享完整工作区」后用 `--region` / overlay 选区也能裁剪 | 见上文「GIF 录制测试」 |
| 取消录制时关闭 portal 会话可立即关掉共享弹窗，但只能在 Start 等待期间关闭；不要在 OpenPipeWireRemote 期间并发关闭（可能卡住 portal 后端） | `record.rs` `PendingSessionGuard` |
| 强行杀掉正在录屏的客户端后，下一次 portal 调用可能卡顿 15–30 秒（等后端清理） | 尽量用 `record-stop` / `--stop` 正常停止 |
| 贴图用鼠标拖动后出现长串残影/抖动（切换焦点才恢复）：layer-shell margin 移动在 KWin 不重绘旧区域且 surface-local 坐标异步反馈 | 贴图已改为固定全输出画布，只改画布内绘制偏移；不要再用 margin 移动贴图（见 PROTOCOLS.md） |
| 截图后贴图消失、daemon 日志 `Protocol error: a buffer has been attached to a layer surface prior to the first layer_surface.configure event`：`hide_own_windows` 的 `attach(NULL)` 取消映射后 layer surface 回到初始状态，`restore_own_windows` 直接重挂 buffer 被 KWin 断连（systemd 拉起新进程，旧贴图全丢） | 恢复时重设 anchor/size/margin/exclusive/keyboard + 空 commit 等新 configure 再绘制；贴图/工具栏/菜单/历史/设置都要处理（见 PROTOCOLS.md 规则 1） |
| 数位板守护进程启动即 panic `Missing event_created_child specialization for event opcode 0 of zwp_tablet_seat_v2` | 为 seat/pad/pad_group 的 new_id 事件实现 `wayland_client::event_created_child!`（见 PROTOCOLS.md「数位板」） |
| 贴图拖动「一卡一卡」且 RSS 峰到 171MB：上一版每次 motion 都 `SlotPool::create_buffer` 新建 8MB 输出级 slot，旧 buffer 未释放时池不断扩容/remap | 改为每画布常驻双缓冲 `CanvasBuf` + 脏矩形重绘/局部 damage；压测 240 次移动 CPU 约 0.05s（见 PROTOCOLS.md「贴图：稳定全输出画布」） |

相关：[ARCHITECTURE.md](ARCHITECTURE.md) · [PROTOCOLS.md](PROTOCOLS.md)
