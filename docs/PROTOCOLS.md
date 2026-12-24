# WayPin 技术文档：Wayland 协议与实现要点

WayPin 直接使用 Wayland 核心协议与以下扩展，全部通过
[smithay-client-toolkit 0.21](https://docs.rs/smithay-client-toolkit/0.21) 绑定。本文记录每项协议的使用方式和踩过的坑。

## 协议依赖总览

| 协议 | 用途 | 必需性 |
|---|---|---|
| `xdg_shell` (stable) | WaySetting 设置窗口（合成器驱动的 move/resize） | 可选（缺失时回退 layer-shell） |
| `wlr_layer_shell_v1` + `wlr_layer_surface` | 截图 overlay、贴图、历史、取色窗口 | 必需 |
| `zwlr_screencopy_manager_v1` / KWin ScreenShot2 | 截屏 | 必需 |
| `zwlr_data_control_manager_v1` / `ext_data_control_manager_v1` | 剪贴板 | 必需 |
| `zwp_text_input_manager_v3` | IME（fcitx5 等） | 可选 |
| `org.freedesktop.portal.GlobalShortcuts` | 全局快捷键 | 必需（非 X11，不用 KGlobalAccel） |
| `org.freedesktop.Notifications` | 桌面通知 | 可选 |
| `org.kde.kwin.StatusNotifierItem` (ksni) | 托盘图标 | 可选 |

## layer-shell 使用规则

1. **首次 configure 前不得 attach buffer**，否则 KWin 直接断开连接（`Protocol error 0`）。
2. 窗口尺寸：设 anchor 后用 `set_size`（TOP|LEFT anchor 时 size 即内容尺寸）；不设 anchor 的 overlay 铺满整个 output。
3. `set_exclusive_zone(-1)` 表示不参与 exclusive zone 计算（overlay 不能被面板挤压）。
4. **不要用 margin 移动 layer 窗口**：KWin 不会重绘旧位置区域，肉眼可见残影。需要可移动窗口请用 xdg-shell（见下文「设置窗口」）。

## 贴图尺寸竞态栅栏（`pin.rs`）

layer-shell 窗口 resize 时，`set_size` → commit → configure 是异步的。若在收到 configure 前就 attach 新尺寸缓冲，会触发协议错误。WayPin 的方案：

```
set_size(w, h) → wl_display.sync fence (callback token 存入 pin.sync_fence)
              → 收到 callback 后才允许 attach 新尺寸 buffer
```

同一时间可能有多个未决 fence，只有最新 token 触发后才清除 `resized_configured` 标记。

## 设置窗口：layer-shell → xdg-shell 的迁移（教训）

- layer-shell 没有合成器驱动的交互式移动/缩放；用 margin 移动会在 KWin 上留下残影（旧位置区域不被重绘）。
- 且指针坐标是 **surface-local**：窗口移动后即使指针物理不动，`lx/ly` 也在变——基于「两次事件的 surface-local 差值」的拖动逻辑会让窗口加速漂移。如必须用 margin 移动，需以按下时窗口原点为基准计算工作区位移。
- 正确做法：设置窗口用 `xdg_toplevel` + CSD，拖动/缩放交给 `xdg_toplevel.move()` / `resize()`，合成器负责全部重绘。WayPin 用 sctk 的 `Window` API（`WindowHandler::configure` 收到 configure，`WindowData` 内部自动 `ack_configure`）。

## 截屏

- 优先 KWin ScreenShot2（DBus，`org.kde.KWin.ScreenShot2`），需要调用方安装带
  `X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2` 的 desktop 文件
  （`waypin install-desktop` 生成并刷新 kbuildsycoca 缓存）。
- 通过该通道**排除自身窗口**：overlay / 贴图 surface 不会出现在截图里。
  测试「截屏→分析」流程时，靶子必须是**外部**窗口（如 gwenview），用自己的贴图永远截不到。
- 非 KDE 回退 `zwlr_screencopy_manager_v1`。
- 多输出：逐 output 截取后拼成工作区画布；每 output 有独立 scale（逻辑像素 → 物理像素需乘 scale）。

## 剪贴板（data-control）

- 读：`get_mime_types_ordered` → 图像（image/png 优先）→ 文本 → text/html 回退链。
- 写文本注意：`wl-clipboard-rs` 默认在调用进程线程里服务 paste 请求，**短命进程（如 CLI）退出后剪贴板即失效**。WayPin 的方案是 fork 一个 `setsid` 独立会话的助手进程（隐藏子命令 `__clipboard-hold-text`）以 `foreground(true)` 持有选区。

## IME（text-input-v3）

- overlay / 贴图的文字工具启用 `set_enable`，带 `cursor_rectangle` 供候选窗定位；`preedit_string` 走自绘（`text.rs`）。
- 已验证 fcitx5 + rime：候选窗跟随光标、提交与 preedit 均正常。
- 贴图文字编辑结束时必须 commit 并 disable，否则候选窗残留在屏幕上。

## 全局快捷键（portal）

- 通过 `org.freedesktop.portal.GlobalShortcuts` 绑定，**不使用** KGlobalAccel 的私有 DBus 接口（不可移植，也被明确排除）。
- Portal 事件经 `hotkey:` 前缀进入命令 channel；设置窗口打开时忽略快捷键，避免抢占输入。

## 已知遗留竞态

- 「贴图后立刻 capture」曾在 KWin 上触发 layer-surface 协议错误导致 daemon 退出重启（systemd 拉起）。属罕见时序，未稳定复现；若再现，优先检查新 surface 的 configure 前置条件（见上文第 1 条）。

相关文档：[ARCHITECTURE.md](ARCHITECTURE.md) · [DEBUG.md](DEBUG.md) · [REDACT_RULES.md](REDACT_RULES.md)
