# BackgroundImage（Rust 版）

Python 版（`BackgroundImage.py` + `RoundedLabel.py` + `SystemTrayIcon.py`，PyQt5 + pynput）
的原生 Win32 重写，单文件 exe，无 Qt/Python 依赖。

## 行为（与原版一致）

- 启动后常驻托盘（柠檬图标），不显示窗口；重复启动不会出现第二个托盘图标。
- 全局热键 **Alt+-**（主键盘或小键盘的 `-` 均可）：在鼠标位置弹出 458×874
  圆角（半径 10）背景图，无边框、置顶、鼠标穿透、不抢焦点；
  位置以鼠标为中心、y 偏移 +38，并钳制在鼠标所在屏的工作区内。
  热键只监听不拦截，Alt+- 仍会传给当前程序（与 pynput 一致）。
- 显示状态下任意左键点击隐藏（点击照常传给下层程序）。
- 托盘左键切换显示/隐藏；右键菜单「重启 / 退出」。
- 资源管理器重启后托盘图标自动恢复。

## 背景图

查找顺序：命令行参数指定的图片 > exe 同目录 `image\bg.jpg` >
当前目录 `image\bg.jpg` > exe 同目录 `bg.jpg`（`bg.png` 同理）>
`D:\A s\images\bg\bg.jpg`。

图片拉伸到 458×874（Lanczos 高质量缩放），圆角外透明。
每次弹出前检查文件变化，换图后下一次弹出即生效，不用重启。
找不到图时显示深色占位图（柠檬居中）并弹气泡提示。

## 构建

Windows 上：`cargo build --release`（MSVC 工具链即可；
gnu 目标需 mingw-w64 提供 windres 编译图标资源，见 `build.rs`）。

Linux 交叉编译：

```sh
rustup target add x86_64-pc-windows-gnu
# 需安装 gcc-mingw-w64-x86-64
cargo build --release --target x86_64-pc-windows-gnu
```

产物 `target/x86_64-pc-windows-gnu/release/BackgroundImage.exe`，
只依赖 Windows 系统 DLL（user32/gdi32/shell32/kernel32/msvcrt）。

图标由 `assets/lemon.svg` 渲染为多尺寸 `assets/lemon.ico`，
经 `assets/app.rc` + windres 嵌入 exe；托盘图标与 exe 图标同源。

## 设置

托盘右键「设置」打开设置页：背景图路径、窗口宽高、圆角、不透明度、填充方式
（拉伸/裁剪填满/完整显示）、热键录制与拦截、弹出偏移与方式（跟随鼠标/上次位置/
屏幕居中）、托盘左键行为、自动隐藏、淡入淡出、边框宽与颜色、阴影、左键点击隐藏、
开机自启。保存后立即生效，配置写入 exe 同目录 `config.ini`（可手动修改，改后重启生效）。
