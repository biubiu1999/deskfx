# DeskFX

轻量级 Windows 桌面美化工具，使用纯 Rust + 原生 Win32 / Direct3D 11 / GDI+ / Media Foundation / WinHTTP 实现，无 WebView2、Electron 或重型 GUI 框架依赖，资源占用低。

## 核心功能

1. **动态壁纸**
   - 支持视频（Media Foundation 硬件/软件解码）、静态图片（WIC 解码）、纯色背景。
   - 支持填充（Fill）、适应（Fit）、拉伸（Stretch）缩放模式及自定义帧率上限。
   - 嵌入桌面 `WorkerW` 图层（位于桌面图标之后），支持全屏/最大化应用时自动暂停解码省电。
2. **任务栏美化**
   - 支持 5 种风格：系统默认（Normal）、全透明（Clear）、磨砂模糊（Blur）、亚克力（Acrylic）、纯色不透明（Opaque）。
   - 支持按显示器独立检测最大化窗口并自动切换为不透明；程序退出时自动还原系统任务栏。
3. **桌面小部件**
   - **记事本（Note）**：桌面便签，双击或右键「编辑内容...」修改标题与多行正文。
   - **图标分类盒（Folder）**：类似 Fences 的桌面图标收纳盒，支持直接从桌面/资源管理器拖入文件、快捷方式或文件夹，自动读取系统真实图标，单击启动，点击标题栏右侧 `▾`/`▸` 或双击标题栏折叠/展开，右键可增删条目、重命名或清空（移出不会删除原文件）。
   - **其他部件**：数字/模拟时钟、天气（WinHTTP HTTPS 获取）、待办清单等。
   - 静态部件（记事本/图标分类盒）空闲时不做定时器重绘，零额外 CPU 占用。

---

## 环境要求与编译运行

### 环境要求

- 操作系统：Windows 10 / Windows 11（x64）
- 工具链：Rust stable（`x86_64-pc-windows-msvc`）及 Visual Studio C++ Build Tools

### 编译与运行

```powershell
# 发布版编译（启用 LTO + strip，体积小、性能高）
cargo build --release

# 启动程序
.\target\release\deskfx.exe
```

编译产物为单个可执行文件 `target\release\deskfx.exe`，可直接复制到任意固定目录（如 `D:\Tools\DeskFX\deskfx.exe`）独立运行，无需附带其他 DLL。

---

## 目录结构

```text
src/
├── main.rs            # 程序入口、DPI 感知、单实例/初始化
├── app.rs             # 应用状态协调（壁纸、任务栏、托盘、小部件、设置面板）
├── config.rs          # 配置模型与原子持久化（%APPDATA%\DeskFX\config.json）
├── logger.rs          # 轻量文件日志（%APPDATA%\DeskFX\deskfx.log）
├── wallpaper.rs       # 动态壁纸线程调度、WorkerW 宿主挂载与全屏省电暂停
├── taskbar.rs         # 任务栏风格应用（SetWindowCompositionAttribute）与退出恢复
├── tray.rs            # 系统托盘图标与右键快捷菜单
├── panel.rs           # 原生深色 Win32 设置面板
├── media/
│   ├── mod.rs
│   ├── video.rs       # Media Foundation 视频帧解码
│   └── image.rs       # WIC 静态图片解码
├── render/
│   ├── mod.rs
│   └── d3d.rs         # Direct3D 11 渲染管线与纹理上传
├── widget/
│   ├── mod.rs
│   ├── window.rs      # 分层窗口、拖拽、拖放（WM_DROPFILES）、右键菜单与编辑弹窗
│   ├── surface.rs     # GDI+ 抗锯齿绘制与系统文件图标提取（SHGetFileInfoW）
│   ├── kinds.rs       # 各类小部件（记事本、图标分类盒、时钟、天气、待办）绘制与命中测试
│   └── weather.rs     # WinHTTP 天气查询
└── win/
    └── mod.rs         # Win32 底层封装（WorkerW 定位、全屏/分屏最大化检测、开机自启）
```

---

## 数据文件与排错

| 文件 | 路径 | 说明 |
| --- | --- | --- |
| 配置文件 | `%APPDATA%\DeskFX\config.json` | 壁纸、任务栏、小部件与常规设置（JSON 格式，可手动备份或删除重置） |
| 运行日志 | `%APPDATA%\DeskFX\deskfx.log` | 启动信息、壁纸/任务栏状态及错误日志，排查问题时优先查看 |
| 开机自启 | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DeskFX` | 勾选「开机自动启动」时写入的当前 `exe` 路径 |
