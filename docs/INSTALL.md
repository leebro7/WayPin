# WayPin 安装教程

三种安装方式按推荐顺序排列：发行包（deb / AppImage）→ 源码构建 → 开发者安装。

## 前置条件

- **系统**：KDE Plasma 6（Wayland 会话）。其他实现 `wlr-layer-shell`、`wlr-screencopy`、`wlr-data-control`、`xdg-shell` 的合成器（Hyprland、Sway 等）大部分功能可用
- **架构**：x86_64
- **可选组件**：
  - `tesseract-ocr` + 中文语言包 —— 文字识别 / 隐私自动打码（未安装时自动下载语言包到 `~/.local/share/waypin/tessdata/`）
  - `curl` —— PicGo HTTP 上传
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

AppImage 自带全部动态库（cairo/pango/xkbcommon 等），无需安装依赖。

安装后跳转到[「安装后配置」](#安装后配置)。

## 方式二：源码构建

```sh
# 构建依赖（Ubuntu 22.04+ / Debian）
sudo apt install git cargo libcairo2-dev libpango1.0-dev \
                 pkg-config libxkbcommon-dev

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

输出会话类型、daemon 状态、desktop 文件授权检查等。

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
