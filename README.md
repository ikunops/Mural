# Mural — Rust 动态视频壁纸

用 Rust 写的 Windows 动态视频壁纸工具。把任意本地视频设为桌面壁纸，
渲染在**桌面图标之下**，图标照常点击、拖拽。

## 下载

[**Mural-v0.1.2-win64.zip**](https://github.com/ikunops/Mural/releases/latest/download/Mural-v0.1.2-win64.zip) — 47 MB，解压即用，无需安装。

> 需要 Windows 10 1809+ / Windows 11 (x64)

## 特性

- **mpv 内核渲染**：全格式（MP4/MKV/WebM/AVI/MOV/FLV/WMV...），D3D11VA 硬件解码
- **WorkerW 桌面嵌入**：与 Wallpaper Engine / Lively 同款方案，视频在图标后循环播放
- **资源占用低**：主程序 332KB；硬解播放时 CPU ~7%（整机 12 核）、GPU 视频解码引擎 ~5%、内存 ~130MB
- **自动暂停**：全屏应用/游戏（D3D 独占全屏）自动暂停，笔记本拔电自动暂停，恢复后继续播
- **托盘控制**：右下角托盘图标——选视频、暂停/播放、音量（默认静音）、速度（0.5x~2x）、开机自启、退出
- **配置持久化**：`%APPDATA%\mural\config.json` 记住上次视频和设置

## 使用

```powershell
cd mural/target/release
./mural.exe
```

首次启动后右键托盘图标 →「选择视频」→ 播放开始。之后每次启动自动恢复播放。

## 构建

需要 Rust (stable-x86_64-pc-windows-gnu 或 msvc) 和 libmpv 开发包：

1. 从 [mpv-player-windows/libmpv](https://sourceforge.net/projects/mpv-player-windows/files/libmpv/)
   下载 `mpv-dev-x86_64-*.7z`（含 `libmpv-2.dll`、`libmpv.dll.a`、`include/`）
2. 放到 `mural/libs/mpv/` 下
3. `cargo build --release`
4. 把 `libmpv-2.dll` 复制到 `target/release/`（exe 旁）即可运行

## 项目结构

```
src/
├── main.rs        入口：单实例 → 嵌入 → 播放 → 托盘事件循环
├── wallpaper.rs   WorkerW 查找与 SetParent 嵌入（0x052C 技巧）
├── player.rs      libmpv2 封装（wid 嵌入渲染、属性控制）
├── power.rs       全屏检测（SHQueryUserNotificationState）+ 电池状态轮询
├── tray.rs        托盘菜单（tray-icon + winit 消息泵）
├── autostart.rs   开机自启（HKCU\...\Run 注册表）
└── config.rs      配置持久化（serde JSON）
```

## 技术要点

- **桌面嵌入**：`SendMessageTimeoutW(Progman, 0x052C)` 让 Explorer 拆分出壁纸层
  WorkerW；枚举找到持 `SHELLDLL_DefView` 的图标层，其兄弟 WorkerW 即挂载点，
  `SetParent` 把自绘窗口钉进去。
- **视频渲染**：mpv `wid=<HWND>` 嵌入模式 + `hwdec=auto-safe`（d3d11va），
  解码/缩放/呈现全部交给 mpv，程序本体不碰 D3D。
- **暂停策略**：`SHQueryUserNotificationState` 检测全屏（QUNS_BUSY /
  QUNS_RUNNING_D3D_FULL_SCREEN / QUNS_PRESENTATION_MODE / QUNS_APP）；
  `GetSystemPowerStatus` 检测电池。2 秒轮询，手动暂停优先于自动恢复。

## 已知限制（V1）

- 仅主显示器（多屏每屏独立视频是 V2 计划）
- Windows 10 1809+ / Windows 11
- 音频默认关闭（壁纸静音是常态；可在托盘开音量，但需同时把 `audio` 属性改为 `auto`）

## 许可证

本项目采用 **GPL-3.0-or-later** 许可。详见 [LICENSE](LICENSE)。

这意味着你可以自由使用、修改和分发，但衍生作品必须以相同许可开源。
