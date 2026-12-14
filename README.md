# Valkyrie 480 LCD (`valkyrie-480-lcd`)

> 简体中文 | [English](README_EN.md)

**专为 Valkyrie 480×480 水冷屏幕（`VID_374A` / `PID_A005` / `Vk-Copl-08`）打造的极致轻量、防掉线纯 Rust 开源驱动程序**——彻底替代臃肿且容易在高负载下掉驱动的官方 `Myth.Cool`。

- 常驻内存 **~28 MB** · 稳态 CPU **0%** · **零常驻 OpenGL / 零常驻显存**
- 独立最高优先级 WinUSB 线程 + 无感管道自愈，高负载烤机/游戏不断联
- 原生直读 **AMD Ryzen Zen 1~5（含 9800X3D）** 温度与功耗 + **NVIDIA NVML** GPU 完整参数
- 支持 **温度联动三态 Q 版贴纸**、自定义透明 PNG/WebP 角色、GIF 动图与 MP4/WebM 视频背景

---

## 实机效果与界面预览

### 1. 设置界面与实时正向预览

![Valkyrie 480 LCD 设置界面](docs/images/gui-preview.png)

### 2. 三态温度联动痛屏（`<60°C` 清凉微笑 · `60~78°C` 元气 Wink · `≥78°C` 红温冒汗）

![三态温度联动效果](docs/images/sakura-states.png)

---

## 为什么替代官方 Myth.Cool？

| 对比项 | 官方 Myth.Cool | **Valkyrie 480 LCD** |
| :--- | :--- | :--- |
| 后台常驻内存 | 数百 MB（含 WebView / 图形框架） | **~28 MB**（纯 Win32 托盘常驻进程） |
| 后台常驻显存 / OpenGL | 常驻 GPU 上下文 | **0 MB**（关闭设置窗立即销毁 GUI 进程） |
| 稳态 CPU 占用 | 持续轮询偏高 | **0%**（按需渲染 + 帧去重，静态仅发 10B 心跳） |
| 高负载游戏 / 烤机稳定性 | 易断联、卡死或需重启驱动 | **独立 `THREAD_PRIORITY_HIGHEST` USB 线程 + 单槽覆盖队列 + 管道原地自愈** |
| 驱动安装 | 需安装整套官方套件 | **单文件 EXE（~8 MB）**，原生 WinUSB 免装 Zadig |
| 开机自启（免 UAC 管理员） | 依赖后台服务 | 一键注册 **HighestAvailable 计划任务**（`PT0S` 无超时限制），开机静默读 CPU 温度 |

---

## 核心特性

### 1. 极致轻量双模式单文件架构
- **后台守护模式（默认常驻）**：纯 Win32 `GetMessageW` 托盘消息循环 + 硬件传感 + 软件光栅渲染 + WinUSB 推流引擎，**不加载 OpenGL 驱动和中文字体**。
- **按需设置窗口（`--gui` 子进程）**：左键点击系统托盘图标或再次双击程序时拉起设置窗，通过本机 Loopback TCP IPC（`127.0.0.1:48091`）同步状态与实时预览；关闭窗口时子进程完全退出，**100% 释放所有 OpenGL、显存与字体内存**。
- **帧去重与按需推流**：仪表盘数值未变化时不重绘、不发 460 KB 大帧，仅维持 950 ms 级 10 字节心跳保活。

### 2. 防掉线 WinUSB 通信引擎
- 直接调用 Windows 原生 WinUSB 接口（设备接口 GUID `{D6A0CF3F-3825-4BD5-BB19-AAE43828058C}`），无需替换驱动。
- 严格遵循 128 KiB 分片与 4 KiB ZLP（Zero-Length Packet）短包边界规则，单帧 480×480 BGR565（460,800 B）实测推送耗时 **~12.6 ms**。
- 遇到偶发 USB 抖动时，优先通过 `WinUsb_AbortPipe` / `WinUsb_ResetPipe` + 重新握手原地自愈；拔插或睡眠唤醒后指数退避自动重连并恢复当前画面。
- 协议细节详见 [docs/PROTOCOL.md](docs/PROTOCOL.md)。

### 3. 全套实时硬件传感
- **AMD Ryzen（Zen 1 ~ Zen 5 / 9800X3D）**：内嵌签名 [PawnIO](https://pawnio.eu/) `AMDFamily17.bin` 模块，直读 SMN `0x00059800` Tctl 精准温度（带 `Global\Access_PCI` 互斥锁，兼容其他监控软件）与 MSR `0xC001029B` 封装功耗；亦支持 **HWiNFO64 共享内存（`Global\HWiNFO_SENS_SM2`）** 自动兜底。
- **NVIDIA GPU**：动态加载系统 `nvml.dll`，直读温度、占用率、核心频率、显存（已用 / 总量）与实时功耗。
- **Windows 原生 CPU / 内存**：通过 PDH `% Processor Performance` 计算真实动态睿频 MHz，通过 `GetSystemTimes` 与 `GlobalMemoryStatusEx` 读取占用率与内存。

### 4. 二次元痛屏与自定义媒体
- **内置三态温度联动 Q 版花嫁贴纸** + 等宽字体 `JetBrains Mono`（数字跳动零抖动）。
- **完全自由定制**：支持替换任意透明底 PNG / WebP 角色贴纸，调节位置（左侧 / 右侧 C 位）与缩放（60%~140%）；提供 3 套配色/布局主题及纯净背景模式。
- **动态背景**：支持静态图片（PNG/JPG/WebP/BMP）、GIF 动图，以及 MP4 / WebM / MKV 循环视频（通过 `ffmpeg` 无黑框管道流式解码）。
- **物理方向与预览解耦**：水冷头装反（如倒置 180°）时，旋转与镜像翻转仅作用于发往硬件的 BGR565 像素流，桌面预览窗始终保持 0° 正向阅读。

### 5. 系统托盘右键菜单与开机自启
- 右键托盘图标即可快捷完成：**打开设置界面**、**开关屏幕显示**、**重新连接水冷屏**、**开机自启动（最高权限）**、**以管理员身份重启**、**退出驱动**。
- 在管理员权限下开启自启会自动写入最高权限计划任务 `Valkyrie480Driver`（下次开机免 UAC 直接静默拉起），并自动清理旧的普通权限注册表启动项。

---

## 快速上手

### 运行前提
1. **彻底退出官方 `Myth.Cool`**（WinUSB 设备同一时间仅允许一个进程独占打开）。
2. **（推荐，AMD CPU 读温度）安装 [PawnIO](https://pawnio.eu/)**（免费开源签名内核驱动，用于替代高风险的旧版 WinRing0），安装后以管理员身份运行本程序即可直读 Ryzen 温度与功耗。
3. **（可选，视频背景）** 若需播放 MP4/WebM/MKV 循环视频，确保系统 `PATH` 中有 `ffmpeg`，或在设置界面指定 `ffmpeg.exe` 路径。

### 运行方式
1. 将编译好的 `valkyrie-480.exe` 放到任意固定目录（例如 `D:\Valkyrie480\valkyrie-480.exe`）。
2. 首次运行建议右键 **「以管理员身份运行」**（或在打开后右键托盘菜单点 **「以管理员身份重启」**）。
3. 右键系统托盘图标勾选 **「开机自启动 (最高权限)」**，之后每次开机自动静默运行在托盘，无需再次确认 UAC。
4. 配置文件保存在 `%APPDATA%\ezgame\valkyrie-480\config\config.toml`。

### 命令行参数

| 参数 | 说明 |
| :--- | :--- |
| `valkyrie-480.exe` | 启动后台守护进程；若配置未勾选“启动时不自动弹设置窗口”，同时打开设置界面 |
| `valkyrie-480.exe --minimized` | 纯后台托盘静默启动（开机自启默认参数） |
| `valkyrie-480.exe --gui` | 仅启动按需设置与预览窗口（连接已有后台进程，关闭即退出） |
| `valkyrie-480.exe --probe 5` | 命令行实机探针模式（持续 5 秒输出 USB 推帧与传感数据，无 GUI） |

---

## 从源码编译

环境要求：Windows 10/11 x64 + Rust 工具链（MSVC）+ Visual Studio C++ Build Tools。

```powershell
# 克隆仓库
git clone https://github.com/acbetter/valkyrie-480-lcd.git
cd valkyrie-480-lcd

# 运行单元测试（含三态渲染校验）
cargo test

# 编译 Release 单文件可执行程序（输出在 target\release\valkyrie-480.exe）
cargo build --release
```

如需本地导出三态预览图进行视觉检查：

```powershell
$env:VK_PREVIEW_OUT = ".\preview_out"
cargo test test_render_sakura_states -- --nocapture
```

---

## 适配硬件清单

目前已实机验证通过：
- **Valkyrie 480×480 AIO LCD**（`USB\VID_374A&PID_A005`，设备名 `Vk-Copl-08`，WinUSB GUID `{D6A0CF3F-3825-4BD5-BB19-AAE43828058C}`）

如果你的瓦尔基里水冷屏拥有相同的 `VID_374A` / `PID_A005` 及 480×480 分辨率，通常可直接开箱使用；不同 PID 或分辨率欢迎提 Issue 附上 USB 描述符与协议抓包共同适配。

---

## 开源许可与致谢

- 本项目源代码基于 **MIT License** 开源，详见 [LICENSE](LICENSE)。
- 随项目嵌入的第三方组件许可说明详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)：
  - `assets/pawnio/AMDFamily17.bin`、`assets/pawnio/IntelMSR.bin` 来自 [namazso/PawnIO.Modules](https://github.com/namazso/PawnIO.Modules) v0.2.12（`LGPL-2.1-or-later`）。
  - `assets/fonts/JetBrainsMono-{Bold,SemiBold}.ttf` 来自 [JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)（`SIL Open Font License 1.1`）。
- 硬件 USB 协议参考自社区开源项目 [syntensa/libre-panel](https://github.com/syntensa/libre-panel)（`docs/protocol/valkyrie.md`）。
- 本项目为社区独立开源驱动，与 Valkyrie / Myth.Cool 官方无隶属关系。
