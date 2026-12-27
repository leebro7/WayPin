# WayPin 安装教程

三种安装方式按推荐顺序排列：发行包（deb / AppImage）→ 源码构建 → 开发者安装。

## 前置条件

- **系统**：KDE Plasma 6（Wayland 会话）。其他实现 `wlr-layer-shell`、`wlr-screencopy`、`wlr-data-control`、`xdg-shell` 的合成器（Hyprland、Sway 等）大部分功能可用
- **架构**：x86_64
- **可选组件**：
  - `tesseract-ocr` + 中文语言包 —— 文字识别 / 隐私自动打码（未安装时自动下载语言包到 `~/.local/share/waypin/tessdata/`）
  - `curl` —— PicGo HTTP 上传
  - `ffmpeg` —— GIF 录制（GIF 编码；不装只影响 GIF 录制，不影响截图/贴图/OCR）
  - [PicGo](https://github.com/Molunerfinn/PicGo)（GUI 或 Core CLI）—— 图床上传

## 方式一：发行包（推荐）

到 [Releases](https://github.com/leebro7/WayPin/releases) 下载最新版本。

### deb（Ubuntu / Debian / KDE neon）

```sh
sudo apt install ./waypin_*_amd64.deb
```

### AppImage（任意发行版）

```sh
chmod +x WayPin-*_x86_64.AppImage
sudo mv WayPin-*_x86_64.AppImage /opt/waypin.AppImage   # 可选：放到固定路径
```

AppImage 自带全部动态库（cairo/pango/xkbcommon/pipewire 等），无需安装依赖；GIF 录制仍调用系统的 `ffmpeg`（`sudo apt install ffmpeg`）。

安装后跳转到[「安装后配置」](#安装后配置)。

## 方式二：源码构建

```sh
# 构建依赖（Ubuntu 24.04+ / Debian 13+；需要 PipeWire ≥ 1.0 的开发头文件）
sudo apt install git cargo libcairo2-dev libpango1.0-dev \
                 pkg-config libxkbcommon-dev \
                 libpipewire-0.3-dev libspa-0.2-dev

git clone https://github.com/leebro7/WayPin.git
cd WayPin
cargo build --release
```

二进制产物：`target/release/waypin`（单文件，建议拷到 PATH 里）：

```sh
sudo cp target/release/waypin /usr/local/bin/
```

Rust 版本需 ≥ 1.85（edition 2024）；rustup 安装：

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

## 安装后配置（必做）

### 1. KWin 截图授权

KDE 的 KWin ScreenShot2 接口要求调用方有已安装的 desktop 文件：

```sh
waypin install-desktop    # 安装 .desktop 并刷新 KDE 服务缓存
```

提示「未找到 kbuildsycoca6」时手动执行 `kbuildsycoca6 --noincremental` 或注销重登。

### 2. 启动守护进程

```sh
waypin daemon &      # 前台调试
# 或
waypin start         # 后台启动
waypin autostart on  # 开机自启（生成 systemd user unit）
```

### 3. 环境诊断

```sh
waypin doctor
```

输出会话类型、daemon 状态、desktop 文件授权检查、`ffmpeg` GIF 编码器与 GIF 录制配置等。

### 4. GIF 录制（可选）

装配 `ffmpeg`。截图 overlay 选区后按 `Ctrl+G` 或点工具栏 GIF 按钮录制选区；也可以按全局快捷键（默认 `Ctrl+Shift+1`）或托盘「录制 GIF」录制整屏。首次会弹出 KDE 屏幕共享授权窗，选择显示器或「共享完整工作区」并允许共享即可；之后 WayPin 用 portal 恢复令牌自动恢复该选择。输出默认在 `~/Videos/WayPin/`，配置项 `record_dir` / `record_fps` / `hotkey_record` 见 [USAGE.md](USAGE.md#gif-录制)。

## 卸载

```sh
waypin autostart off
sudo dpkg -r waypin                          # deb
sudo rm /opt/waypin.AppImage /usr/local/bin/waypin   # AppImage / 源码
rm -rf ~/.config/waypin ~/.local/share/waypin        # 配置与历史（谨慎）
```

## 常见安装问题

| 问题 | 处理 |
|---|---|
| `wlr_layer_shell_v1 unavailable` | 你在 X11 会话或合成器不支持 layer-shell；WayPin 仅支持 Wayland |
| 截图全黑 / 无响应 | 未做 KWin 授权（见上文第 1 步），或非 Plasma 环境 |
| 快捷键不生效 | Portal 服务异常，`waypin doctor` 检查； Plasma 会话注销重登 |
| AppImage 启动报缺库 | 确认下载的是官方 Release 产物（已捆绑依赖），不要用 `--appimage-extract` 后的裸二进制 |
| GIF 录制报「未找到 ffmpeg」/ 编码器缺失 | `sudo apt install ffmpeg`，`waypin doctor` 查看 GIF 编码器状态 |
| 每次录制都弹共享弹窗 | 删除 `~/.local/share/waypin/screencast/` 下对应 `.token` 文件后重新选择屏幕并允许恢复 |
