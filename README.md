# Tuns for Windows — Rust 网易云 + 本地音乐播放器

基于 [Haoskyfog/Tuns-A-Music-Player-Rebuilt-in-Rust](https://github.com/Haoskyfog/Tuns-A-Music-Player-Rebuilt-in-Rust) 的 Windows 独立版本（本仓库的 `main` 分支完整保留原版 macOS / Apple Music 实现，`windows` 分支为 Windows 独立重构版）。

用 Rust + `wgpu` + `egui` 打造：根据每首歌的专辑封面自动提取配色与动态像素风景，支持在**像素**与**磨砂**两种视觉风格之间平滑过渡，内置纯 Rust 音频解码引擎、网易云音乐扫码登录与本地音乐文件夹扫描，单文件开箱即用。

![像素风界面](https://cdn.jsdelivr.net/gh/Haoskyfog/Tuns-A-Music-Player-Rebuilt-in-Rust@main/docs/pixel.jpg)

![磨砂风界面](https://cdn.jsdelivr.net/gh/Haoskyfog/Tuns-A-Music-Player-Rebuilt-in-Rust@main/docs/frosted.jpg)

## 核心特性

- **双视觉风格**：
  - **像素风**：动态 6 色抖动像素风景、大号倒计时、逐字点阵歌词与 56 段真实音频波形。
  - **磨砂风**：专辑封面实时流动模糊背景、居中大封面与聚焦滚动双语歌词。按 **S** 无缝切换。
- **纯 Rust 网易云音乐接入**（无需 Node.js / 本地代理）：
  - 应用内二维码扫码登录，Cookie 持久化在 `%APPDATA%\tuns\session.json`。
  - 自动拉取**每日推荐**、**我喜欢的音乐**与个人歌单，支持全站搜歌、切音质（标准 / 极高 320k / 无损 FLAC）、红心同步。
  - 实时歌单刷新：切回窗口自动同步、定时静默同步、侧栏 `↻` / 右键单歌单刷新 / `F5`。
- **本地音乐文件夹并存**：
  - 自动扫描同目录或上级目录下的 `music` 文件夹（也可在左下角菜单或欢迎页点击选择任意文件夹），支持 `mp3 / flac / m4a / aac / ogg / wav`。
  - 读取内嵌封面（或同目录 `cover/folder/front.{jpg,png}`）、同名 `.lrc` 歌词，本地红心持久化在 `settings.json`，离线同样可听。
- **内置音频引擎与系统集成**：
  - `rodio` + `symphonia` 本地解码，500 MB LRU 音频缓存、下一首自动预取、可拖拽波形跳转。
  - 原生 Win11 圆角无边框窗口、音量调节与静音、重启自动停泊恢复上次听的歌曲。
  - 支持 Windows 全局媒体键（SMTC，键盘/蓝牙耳机切歌与锁屏控播）与右下角系统托盘常驻。

## 快速运行与打包（Windows）

需要 Rust stable 工具链（`x86_64-pc-windows-msvc`）与 Visual Studio C++ Build Tools：

```powershell
git clone -b windows https://github.com/MIOICE/Tuns-A-Music-Player-Rebuilt-in-Rust.git
cd Tuns-A-Music-Player-Rebuilt-in-Rust
cargo run --release
```

一键跑测试并打包独立单文件可执行程序 `dist\Tuns.exe`：

```powershell
powershell -ExecutionPolicy Bypass -File scripts\bundle.ps1
```

体验离线演示数据（不联网）：

```powershell
cargo run --release -- --demo
```

## 快捷键

| 按键 | 功能 |
| --- | --- |
| `Space` | 播放 / 暂停 |
| `←` / `→` | 快退 / 快进 5 秒 |
| `-` / `=` | 音量减小 / 增大（也可在音量按钮上滚轮或右键静音） |
| `Ctrl + F` | 搜索歌单内歌曲（按 `Enter` 搜网易云全站） |
| `F5` / `Ctrl + R` | 刷新网易云歌单与本地音乐目录 |
| `S` | 切换像素 / 磨砂风格 |
| `L` | 开关歌词 |
| `M` | 切换顺序 / 列表循环 / 单曲循环 / 随机播放 |
| `1`–`5` 或 `↑` / `↓` | 切换像素风景氛围（切歌后自动恢复跟随封面） |
| `Esc` | 退出正在播放页 / 清空搜索 |

## 致谢与说明

- 原作设计与核心渲染架构由 [Haoskyfog](https://github.com/Haoskyfog) 创作；本分支仅用于个人学习与 Windows 桌面自用体验。
- 网易云音乐接口为非官方客户端协议调用，请勿用于商业用途或高频抓取。
