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
| `zwp_tablet_manager_v2` / `zwp_tablet_tool_v2` | 数位板/手写笔绝对坐标、压感、橡皮擦笔尖与光标 | 可选 |
| `org.freedesktop.portal.GlobalShortcuts` | 全局快捷键 | 必需（非 X11，不用 KGlobalAccel） |
| `org.freedesktop.Notifications` | 桌面通知 | 可选 |
| `org.kde.kwin.StatusNotifierItem` (ksni) | 托盘图标 | 可选 |

## layer-shell 使用规则

1. **首次 configure 前不得 attach buffer**，否则 KWin 直接断开连接（`Protocol error 0`）。同理，`attach(NULL)` 取消映射（截图前隐藏贴图）后 layer surface 回到刚创建的状态：恢复时必须重新下发 `set_anchor`/`set_size`/`set_margin`/`set_exclusive_zone`/`set_keyboard_interactivity` 并 commit 一个**无 buffer** 的空帧，等新的 configure 到达后才能再 attach buffer；否则 KWin 再次以同一协议错误断开（表现为「截图后贴图全没了、daemon 重启」）。
2. 窗口尺寸：设 anchor 后用 `set_size`（TOP|LEFT anchor 时 size 即内容尺寸）；不设 anchor 的 overlay 铺满整个 output。
3. `set_exclusive_zone(-1)` 表示不参与 exclusive zone 计算（overlay 不能被面板挤压）。
4. **不要用 margin 移动 layer 窗口**：KWin 不会重绘旧位置区域，肉眼可见残影，且 surface-local 指针坐标随移动异步变化会导致拖动抖动/棘轮。可移动窗口用 xdg-shell（设置窗口，见下文）或稳定全输出画布（贴图，见下文）。

## 贴图：稳定全输出画布（`pin.rs`）

早期贴图是 pin 大小的 layer surface，靠 `set_margin` 移动、`set_size` 缩放；KWin 上用鼠标拖动会一路留下残影（旧位置不重绘），且 surface-local 指针坐标在 margin 改变后异步变化，基于它的拖动反馈会抖动/棘轮。现已改为：

- 每个贴图在所在输出上拥有一个 **全输出、固定几何** 的透明 layer-surface 画布：`anchor=TOP|LEFT`、`set_size(输出逻辑尺寸)`、`margin` 固定为 0、`exclusive_zone=-1`、`keyboard_interactivity=OnDemand`。拖到别的输出时按需创建额外输出画布（`PinCanvas`，存于 `pin.extra`）。
- 贴图位置 `x/y` 是逻辑工作区坐标；移动/缩放/旋转只改变画布缓冲区里 `draw_pin` 的偏移与尺寸，**从不改 layer margin/size**，无残影。
- 每个画布常驻 **两块复用 SHM buffer**（`CanvasBuf`，首次绘制时分配），按 `slot.has_active_buffers()` 选合成器已释放的一块；不再每个指针事件 `create_buffer`（旧实现每次分配 1080×1920×4≈8.3MB 新 slot，合成器未释放时 `SlotPool` 不断扩容/重映射，拖动卡顿且峰值到 171MB）。
- 重绘只处理**脏矩形**：每画布记录当前贴图裁剪矩形 `rect`，移动时取「旧矩形 ∪ 新矩形」，内容变化（缩放/旋转/GIF/标注）取当前矩形；只在该矩形内 cairo 绘制、拷入 buffer、`damage_buffer` 对应区域。未画到的缓冲区块由脏区重生成逻辑（`stale` 列表）保证两块 buffer 始终与当前贴图状态一致；两块都被占用时跳过本帧，用 `wl_surface.frame` 回调 / 80ms 定时器作为重试唤醒（不阻塞指针事件）。
- 指针事件坐标相对固定画布（= 输出内坐标）：`wx = canvas.ox + lx`；拖动按按下时记录的偏移 `drag = (wx - pin.x, wy - pin.y)` 求目标位置，不再依赖 surface 移动后的 surface-local 反馈，不会抖动/漂移。
- 交互区域用 `wl_surface.set_input_region` 裁到当前贴图矩形与画布的交集（passthrough 时为空区域），随每次重绘提交；画布其余透明区域点击穿透。多个贴图的重叠命中仍由各画布输入区域决定。
- 贴图尺寸变化不再触发 layer `set_size` / configure 竞态（旧的 `sync_fence` 字段与 `pin_sync_done` 保留为空操作）；IME 的 `set_cursor_rectangle` 使用相对所属画布原点的坐标（`pin.x - canvas.ox` 偏移）。
- 截图前 `hide_own_windows` 把贴图画布 `attach(NULL)` 取消映射，恢复时 `restore_own_windows` 重新下发 layer 状态 + 空 commit 等 configure，并把各 buffer 的 `stale` 标为整块输出（取消映射会丢弃合成器侧缓冲内容）；`pin_configure_canvas` 只在尺寸真正变化时清空缓冲池。

## 数位板（tablet-v2，`tablet.rs`）

- 绑定 `zwp_tablet_manager_v2`（版本 1..=2）后用 `get_tablet_seat(wl_seat)` 订阅 `tablet_added` / `tool_added` / `pad_added`；pad 事件暂不映射快捷键（对象保留忽略事件，避免和已入队的描述事件竞态）。
- `event_created_child!` 必须为 `zwp_tablet_seat_v2` 的 `tablet_added`(0)/`tool_added`(1)/`pad_added`(2)、`zwp_tablet_pad_v2` 的 `group`(0)、`zwp_tablet_pad_group_v2` 的 `ring`(1)/`strip`(2) 提供特化，否则 wayland-client 在首个事件直接 panic（`Missing event_created_child specialization`）。
- 工具事件按 `frame` 合并：`motion`(fixed → f64)、`pressure`(0..65535 → 0..1)、`down`/`up` 与 `proximity_in`/`out` 组成一帧；flush 时转成与鼠标相同的合成 `PointerEvent` 走 `dispatch_pointer_event`，因此 overlay 选区/标注、贴图拖动与贴图编辑自动获得数位板支持。
- 压感存于 `App::input_pressure`（鼠标恒为 1.0）：矩形/椭圆/箭头/直线按笔压力缩放线宽（`pressure_factor = 0.2 + 0.8p`，鼠标 p=1 保持原宽度），画笔/记号笔逐点记录 `Shape::pressures` 画变宽笔画，橡皮擦按压力缩放擦除半径。`zwp_tablet_tool_v2.type == eraser` 笔尖在按下时强制走橡皮擦工具（`App::input_eraser`）。
- 光标：首次 `proximity_in` 时创建 24×24 十字光标 surface（`paint_buffer` + commit）并调用 `tool.set_cursor(serial, Some(&cursor), 12, 12)`；KWin 只对客户自己的 surface 显示该光标。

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
