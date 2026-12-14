<div align="center">

# QQMusic Lite

**基于 Tauri v2 + 纯 Rust 音频引擎打造的极简、低占用、个人自用 QQ 音乐桌面客户端**

<p>
  <img src="https://img.shields.io/badge/Tauri-v2.5-24C8DB?style=flat-square&logo=tauri&logoColor=white" alt="Tauri v2" />
  <img src="https://img.shields.io/badge/Rust-2021-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust 2021" />
  <img src="https://img.shields.io/badge/React-19.1-61DAFB?style=flat-square&logo=react&logoColor=111" alt="React 19" />
  <img src="https://img.shields.io/badge/TypeScript-5.8-3178C6?style=flat-square&logo=typescript&logoColor=white" alt="TypeScript 5.8" />
  <img src="https://img.shields.io/badge/Audio-WASAPI%20Shared%20%2F%20Exclusive-1FD67A?style=flat-square" alt="Windows WASAPI" />
  <img src="https://img.shields.io/badge/SQLite-3%20(bundled)-003B57?style=flat-square&logo=sqlite&logoColor=white" alt="SQLite 3" />
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11-0078D6?style=flat-square" alt="Windows 10/11" />
</p>

<p align="center">
  <img src="./docs/images/preview-home.png" alt="QQMusic Lite 主界面预览" width="90%" />
</p>

</div>

---

## 一、 项目简介与设计边界

> [!IMPORTANT]
> **合规声明与使用边界（请务必知悉）**
>
> - 本项目为**个人电脑本地自用**的轻量化 QQ 音乐桌面客户端，以学习与日常纯净听歌为唯一目的。
> - 客户端严格通过个人官方账号扫码登录，**完全遵循账号自身所拥有的正版与绿钻/会员权益**。
> - **明确红线**：绝不破解付费墙、绝不破解 `.mflac` / `.mgg` / `.qmc` 等专有 DRM 加密文件、绝不接入任何第三方盗版或灰色音源。
> - **架构红线**：Rust 后端作为全局唯一事实来源，前端严禁使用 HTML `<audio>` / `<video>`（已在 CSP 中强制 `media-src 'none'`），且严禁前端直连任何外部音乐或图片接口。

**设计理念 —— 极致克制，回归音乐本身：**

- **浅灰底布 + 双浮岛卡片视觉**：去除冗重分割线与视觉噪音，中性灰白/深灰层次占据主体，品牌翠绿仅作交互点睛。
- **彻底去冗余**：不内置、不预留任何直播、语音房、社区动态、评论区、听书/播客、商城、弹窗广告与推广角标。
- **桌面级低占用**：关闭主窗口时直接销毁 WebView 释放浏览器进程内存，仅由纯 Rust 后端与音频管线常驻系统托盘持续播放，唤醒时瞬间重建界面并无感恢复全部现场。

---

## 二、 核心特性一览

### 1. 官方核心听歌与个性化漫游
- **真实官方扫码登录**：支持 **微信扫码** 与 **手机 QQ 扫码** 登录，本地 SQLite 持久化凭证并支持到期前自动静默续期与脱敏日志诊断。
- **个性化首页推荐**：聚合当日真实个人 **每日 30 首**（无独立封面时自动兜底采用首曲专辑封面）、**私人漫游（专属雷达）**、**推荐歌单** 与 **新歌首发**。
- **私人漫游行为反馈闭环与无限续播**：
  - 纯 Rust 实时统计每首歌曲的真实累计播放时长（暂停与拖动不虚增），自动识别 **完整聆听（`+3.0`）**、**红心喜欢（`+6.0`）**、**秒切跳过（`-2.5`）** 与主动 **不喜欢（`-10.0` + 永久屏蔽 + 5 秒撤销）**，即使主窗口已销毁至托盘依然生效。
  - **连跳换风**：连续负反馈自动刷新后续队列并规避刚跳过的歌手风格；支持 **纯挖新歌** 与 **均衡漫游** 两种发现模式切换。
  - **全局去重与严格线性前进**：漫游/电台模式下强制线性推进并提前预拉队列，杜绝重复循环；结合 SQLite `radio_seen_history` 去重池、单调递增分页与多源未使用种子并发扩散（`GetSimilarSongs`），确保源源不断的新鲜曲目。
- **独立电台与全功能检索**：左侧 2×2 快捷宫格直达「电台与漫游」频道；支持 **单曲 / 歌单 / 专辑 / 歌手** 四分类分页全局搜索与本地搜索历史。
- **个人曲库与歌单管理**：完整同步「我喜欢」、自建歌单与收藏歌单；支持新建歌单、歌曲归属歌单明暗状态标识、写入防连点与云端对账回滚机制，以及**双击左侧栏任意歌单立即随机起播**。

### 2. 纯 Rust 发烧级音频管线
- **全格式原生解码**：基于 `symphonia` 解码 `FLAC`、`ALAC`、`MP3`、`AAC`、`M4A`、`OGG/Vorbis`、`WAV/PCM`，兼容 16/24/32-bit 整型与浮点音频。
- **智能重采样与旁路**：基于 `rubato` 实现高质量重采样；当源文件采样率与输出设备采样率一致时**自动旁路（Bypass）**，零额外损耗。
- **零锁实时回调架构**：通过 `ringbuf` 无锁单生产者单消费者环形队列解耦解码线程与输出回调，音频输出回调内**零 `Mutex`、零堆分配、零日志**。
- **Windows WASAPI 共享 / 独占双引擎**：默认通过 `cpal` 输出至 WASAPI 共享模式；支持在设置中一键开启 Windows `wasapi` 独占模式（Bit-Perfect 硬件直通），面对蓝牙等不支持独占的设备自动优雅回退并提示原因。
- **高级听感与长运行自愈**：
  - 播放/暂停采用平滑**余弦曲线淡入淡出**（暂停 ~280ms 渐弱、起播 ~250ms 渐强、Seek ~50ms 柔顺衔接），中途反向操作无缝接续无“啪嗒”声；
  - 独立音频输出心跳看门狗，遇到系统休眠唤醒或蓝牙/USB 声卡断连时自动重建输出流，杜绝长期运行假死；
  - 内置 `rustfft` 实时频谱分析器（2048 点 Hann 窗、40Hz–16kHz 对数划分 **30 柱**、快升慢降阻尼平滑）。

### 3. 边听边存与本地曲库
- **渐进式流式缓存（边听边存）**：自研 `ProgressiveCacheSource` 边下边解边播，支持音质自动顺延降级与多 CDN 容错；已缓存曲目再次播放零流量秒开，并支持 SQLite 记录与 LRU 上限自动清理。
- **官方音质合规下载**：优先复用已完整的本地缓存，按 `{歌手} - {歌名}.{ext}` 规范保存至本地下载目录，支持一键定位文件所在文件夹。
- **本地无损曲库导入**：支持按钮选择文件/文件夹及 **Tauri v2 系统原生拖拽导入**，由 `lofty` 解析标题、歌手、专辑、采样率、位深与内嵌封面（自动跳过 `.mflac`/`.mgg` 等专有加密格式）。

### 4. 沉浸式全屏播放与 QRC 逐字歌词
- **官方 QRC 逐字歌词**：纯 Rust 实现定制 3DES-EDE 解密与 `flate2` zlib 解压，精确解析毫秒级逐字时间轴、翻译（`trans`）与罗马音（`roma`），并持久化缓存至 SQLite，支持无 QRC 老歌自动降级 LRC 及本地 `.lrc`/内嵌歌词读取。
- **卡拉 OK 居中歌词视口**：平滑逐字扫色高亮、翻译/罗马音即时开关、手动滚轮浏览与自动回正、点击任意歌词行精确跳转进度。
- **封面主色调动态氛围背景**：使用 Rust `image` 库从真实专辑封面提取暗调协调调色板，驱动全屏覆盖层缓慢流动的多层弥散渐变背景；支持一键切换 **圆角方形封面 / 经典旋转黑胶唱臂** 两种模式。

### 5. 极致省内存与桌面原生体验
- **WebView 销毁与秒级重建**：点击关闭按钮时销毁主窗口以释放全部 WebView2 渲染进程内存，后台仅留 Rust 核心常驻托盘继续播歌；从托盘唤醒时秒重建窗口并从 Rust `AppState` 无感水合进度、歌词、主题与路由。
- **Windows 最小化低内存优化**：最小化主窗口时调用 WebView2 `TrySuspend` / 内存休眠接口，降低常驻显存与内存开销。
- **Windows SMTC 系统媒体控制**：通过独立常驻隐藏 `HWND` 线程绑定 WinRT `ISystemMediaTransportControls`，在系统音量面板与锁屏界面展示歌名、歌手、专辑、**真实专辑封面缩略图**与进度条，响应键盘物理媒体键，**关闭主窗口后依然 100% 在线**。
- **细节与性能打磨**：内置热重载网络代理（跟随系统 / 直连 / 自定义 HTTP 或 SOCKS5）、`@tanstack/react-virtual` 虚拟滚动（轻松承载数千首长歌单）、浅色/深色双主题、本地 `qmcover` 自定义协议封面磁盘缓存代理。

---

## 三、 系统架构与技术栈

### 架构总览

本项目严格坚持 **Rust 后端为唯一事实来源（Single Source of Truth）**，并将**低频业务状态**（`app://state-changed`）与**高频帧推送**（`app://playback-tick`、`app://spectrum-frame`）彻底隔离，确保播放进度与实时频谱刷新零触发主列表或侧边栏的 React 重渲染。

```mermaid
flowchart TB
    subgraph FE["前端展示层 (React 19 + TypeScript + Zustand)"]
        UI["双浮岛主界面 / 沉浸全屏播放页 / 虚拟滚动列表"]
        LowStore["useAppStore (低频快照投影)"]
        HighStore["usePlaybackTickStore & spectrumBus (高频隔离订阅)"]
        UI --> LowStore
        UI --> HighStore
    end

    subgraph IPC["Tauri v2 通信与协议桥接"]
        Cmd["Tauri Commands (invoke)"]
        Evt["低频状态事件 / 高频进度与频谱事件"]
        Proto["自定义协议 qmcover:// (封面本地磁盘代理)"]
    end

    subgraph CORE["Rust 核心状态与业务层 (Single Source of Truth)"]
        State["core/state.rs (AppState 全局事实来源 + 行为追踪)"]
        Api["api/* (zzc_sign 签名 / 扫码登录 / 推荐 / 电台 / 搜索 / 歌单 / 取流)"]
        Lyric["lyric/* (纯 Rust QRC 3DES 解密 / 逐字解析 / 封面主色调提取)"]
        Storage["storage/* (rusqlite WAL 持久化 / 边听边存缓存 / 下载管理)"]
        Native["platform/* & media_controls/* (窗口销毁重建 / 托盘 / Win32 全局热键 / 独立 HWND SMTC)"]
    end

    subgraph AUDIO["纯 Rust 四段式实时音频引擎 (零 HTML audio)"]
        Src["source.rs (本地文件 / ProgressiveCacheSource 渐进流)"]
        Dec["decoder.rs (symphonia 解码 -> rubato 智能重采样)"]
        Ring["ringbuf (无锁 SPSC 环形队列)"]
        Out["output.rs (cpal 共享 / wasapi 独占 + 余弦淡入淡出 + 看门狗)"]
        Fft["spectrum.rs (rustfft 2048 点 -> 30 柱对数频谱)"]
        Src --> Dec --> Ring --> Out
        Dec --> Fft
    end

    FE -- "用户操作指令" --> Cmd --> State
    State --> Evt --> FE
    Proto -. "零外联安全封面" .-> FE
    State <--> Api
    State <--> Lyric
    State <--> Storage
    State <--> Native
    State -- "无阻塞控制通道" --> Src
    Out -. "真实播放帧计数" .-> State
    Fft -. "高频频谱帧" .-> Evt
```

### 技术栈清单

| 层级 | 核心依赖 | 版本 | 用途说明 |
| :--- | :--- | :--- | :--- |
| **桌面框架** | Tauri / `tauri-plugin-single-instance` | `2.x` | 跨语言桌面容器、单实例保护、系统托盘、自定义协议 |
| **前端视图** | React / TypeScript / Vite | `19.1` / `5.8` / `6.3` | 轻量极简浮岛 UI 与快速构建 |
| **状态与列表** | Zustand / `@tanstack/react-virtual` / Lucide | `5.0` / `3.14` / `0.511` | 高低频隔离状态订阅、千首歌单虚拟滚动、线性图标 |
| **音频解码与处理** | `symphonia` / `rubato` / `ringbuf` / `rustfft` / `lofty` | `0.5` / `0.16` / `0.4` / `6` / `0.22` | 无损解码、智能重采样、无锁缓冲、FFT 频谱、元数据 |
| **音频输出** | `cpal` / `wasapi` | `0.15` / `0.18` | 跨平台共享输出与 Windows WASAPI 独占 Bit-Perfect |
| **网络与异步** | `tokio` / `reqwest` (`rustls-tls`) / `sha1` | `1` / `0.12` / `0.10` | 异步并发、零 OpenSSL 依赖 HTTPS 与代理热切换 |
| **持久化与解码** | `rusqlite` (`bundled`) / `flate2` / `image` | `0.32` / `1.1` / `0.25` | 静态内嵌 SQLite WAL 存储、QRC 解压、封面取色 |
| **Windows 原生** | `windows` / `windows-core` / `webview2-com` | `0.62` / `0.62` / `0.39` | SMTC 媒体面板、Win32 全局热键、WebView2 低内存挂起 |

<details>
<summary><strong>展开查看核心源码目录树（src/ 与 src-tauri/src/）</strong></summary>

```text
.
├── docs/
│   └── images/
│       └── preview-home.png          # 主界面预览图
├── src/                              # React + TypeScript 前端展示层
│   ├── components/
│   │   ├── views/                    # 推荐主页、电台漫游、我喜欢、歌单/专辑/歌手详情、搜索、本地与缓存
│   │   ├── AudioSettingsModal.tsx    # 输出设备、WASAPI 独占、网络代理与全局快捷键设置浮层
│   │   ├── CoverImage.tsx            # qmcover 协议封面组件（支持有序备用封面降级）
│   │   ├── CreatePlaylistModal.tsx   # 新建官方自建歌单弹窗
│   │   ├── DragDropOverlay.tsx       # Tauri v2 原生拖拽导入覆盖层
│   │   ├── KaraokeLyricView.tsx      # 毫秒级 QRC 逐字卡拉 OK 滚动歌词视口
│   │   ├── LoginModal.tsx            # 微信 / 手机 QQ 官方扫码登录弹窗
│   │   ├── NowPlayingOverlay.tsx     # 窗口级沉浸全屏播放页（封面/黑胶 + 氛围渐变）
│   │   ├── PlaybackProgress.tsx      # 高频隔离进度条（seq 防闪回）
│   │   ├── PlayerBar.tsx             # 右下悬浮播放控制岛
│   │   ├── PlaylistPickerPopover.tsx # 歌单明暗归属选择浮层
│   │   ├── QualitySelectorPopover.tsx# 音质二级选择菜单
│   │   ├── QueueDrawer.tsx           # 播放队列抽屉
│   │   ├── Sidebar.tsx               # 无边框左侧导航栏（支持双击歌单随机起播）
│   │   ├── SpectrumCanvas.tsx        # 高频隔离 30 柱实时频谱画布
│   │   ├── TitleBar.tsx              # 融合式顶栏（前进/后退、胶囊搜索、窗口控制）
│   │   ├── TrackActionMenu.tsx       # 曲目右键/更多操作菜单与二级歌单菜单
│   │   └── VirtualTrackList.tsx      # 虚拟滚动长列表组件
│   ├── hooks/
│   │   ├── useBackendSync.ts         # Tauri 事件订阅与水合同步
│   │   └── useGlobalShortcuts.ts     # 应用内快捷键监听
│   ├── services/bridge.ts            # Tauri invoke 强类型桥接层
│   ├── stores/                       # 低频 useAppStore + 高频 usePlaybackTickStore / spectrumBus / useLyricStore
│   ├── styles/                       # 浅色/深色主题变量与浮岛布局样式
│   └── types/protocol.ts             # 前后端共享协议类型定义
└── src-tauri/                        # 纯 Rust 后端与原生桌面集成
    ├── Cargo.toml
    ├── tauri.conf.json
    └── src/
        ├── api/                      # QQ 音乐协议签名、扫码登录、推荐、电台漫游、搜索、歌单读写、取流与封面代理
        ├── audio/                    # 四段式纯 Rust 音频引擎（engine/source/decoder/output/spectrum/metadata）
        ├── commands/mod.rs           # 暴露给前端的全部 Tauri Commands
        ├── core/state.rs             # AppState 唯一事实来源、播放队列、行为反馈追踪与状态广播
        ├── lyric/                    # QRC 自定义 3DES 解密、逐字解析、歌词获取与封面调色板提取
        ├── media_controls/           # 独立隐藏 HWND 的 Windows SMTC 系统媒体控制
        ├── platform/                 # 窗口销毁重建、系统托盘、WebView2 低内存优化、Win32 全局热键
        └── storage/                  # SQLite 建表迁移、仓储接口、渐进式缓存与合规下载管理器
```

</details>

---

## 四、 快捷键速查表

### 系统级全局快捷键（Windows 全局生效，主窗口销毁至托盘也可用）

> 由纯 Rust 独立 Win32 `RegisterHotKey` 消息线程托管，支持在左下角 **设置 -> 全局快捷键** 中一键开关、实时查看占用状态、自定义改键、恢复默认，以及在关闭冲突软件后点击 **「重新注册」** 立即抢回热键。

| 默认快捷键 | 功能说明 | 说明 |
| :--- | :--- | :--- |
| `Ctrl + Alt + F5` | 播放 / 暂停 | 同步联动 SMTC 系统面板与托盘菜单 |
| `Ctrl + Alt + →` | 下一首 | 私人漫游模式下实时计入听歌/秒切反馈 |
| `Ctrl + Alt + ←` | 上一首 | 同步切歌与更新系统媒体信息 |

### 应用内快捷键（主窗口获焦且未处于文本输入时生效）

| 快捷键 | 功能说明 | 备注 |
| :--- | :--- | :--- |
| `Space` | 播放 / 暂停 | 焦点位于输入框时自动忽略 |
| `Ctrl + →` | 下一首 | 与 `Ctrl + Alt + →` 严格互斥，避免重复触发 |
| `Ctrl + ←` | 上一首 | 与 `Ctrl + Alt + ←` 严格互斥，避免重复触发 |
| `Ctrl + ↑` / `Ctrl + ↓` | 音量 `+5%` / `-5%` | 实时同步至 Rust 音频引擎 |
| `Ctrl + F` | 快速聚焦顶部搜索框 | 若当前处于全屏播放页会自动平滑收起 |
| `Esc` | 按层级逐层关闭浮层 | 依次关闭右键菜单 → 弹窗 → 队列抽屉 → 全屏播放页 |

---

## 五、 本地开发与生产构建指南（Windows）

### 1. 环境准备
- **Rust 工具链**：最新 Stable Rust（需安装 `x86_64-pc-windows-msvc` 目标）
- **C/C++ 编译环境**：Visual Studio Build Tools（勾选「使用 C++ 的桌面开发」，供 `ring`、`libsqlite3-sys`、`vswhom-sys` 编译与链接）
- **Node.js**：Node.js 18+（含 `npm` / `npx`）
- **运行环境**：Windows 10 / 11 内置的 Microsoft Edge WebView2 Runtime

### 2. 安装依赖与开发模式运行

> [!TIP]
> 在 Windows PowerShell 中，若遇到脚本执行策略限制（`npm.ps1` / `npx.ps1` 无法加载），直接改用 `npm.cmd` / `npx.cmd` 即可；若默认终端未加载 MSVC 环境变量，请先在「x64 Native Tools Command Prompt for VS」中运行，或通过 `vcvars64.bat` 导入编译环境。

```powershell
# 1. 安装前端依赖
npm.cmd install

# 2. 启动前后端联调开发模式（Vite 热更新 + Rust 后端）
npx.cmd tauri dev
```

### 3. 生产 Release 构建（关键提示）

> [!WARNING]
> **切勿直接执行裸 `cargo build --release` 来生成独立运行程序！**
> 裸 Cargo 构建不会启用 Tauri CLI 的 `custom-protocol` 前端资源内嵌流程，会导致双击运行 `.exe` 时尝试访问 `http://localhost:1420` 而白屏报错。请始终通过 Tauri CLI 构建：

```powershell
# 方式 A：构建独立免安装的 Release 可执行文件（自动编译前端 dist 并完整内嵌进单个 .exe）
npx.cmd tauri build --no-bundle

# 方式 B：构建完整 Windows 安装包（NSIS / MSI）与独立可执行文件
npx.cmd tauri build
```

构建完成后，独立可执行文件位于仓库相对路径：

```text
src-tauri/target/release/qqmusic-lite.exe
```

### 4. 常用代码质量与测试校验命令

```powershell
# 前端 TypeScript 类型检查
npx.cmd tsc --noEmit

# Rust 编译检查、严格 Clippy 扫描与全部单元测试
cargo check --manifest-path src-tauri/Cargo.toml
cargo clippy --all-targets --manifest-path src-tauri/Cargo.toml -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml
```

---

## 六、 开源参考与致谢

本项目在音频引擎分层、桌面交互美学与协议数据结构梳理过程中，受益于以下优秀的开源库与开源项目，在此一并致谢：

- **核心 Rust / 桌面生态**：[Tauri](https://github.com/tauri-apps/tauri)、[Symphonia](https://github.com/pdeljanov/Symphonia)、[Rubato](https://github.com/HEnquist/rubato)、[Ringbuf](https://github.com/agerasev/ringbuf)、[CPAL](https://github.com/RustAudio/cpal)、[wasapi-rs](https://github.com/HEnquist/wasapi-rs)、[RustFFT](https://github.com/ejmahler/RustFFT)、[Lofty](https://github.com/Serial-ATA/lofty-rs)、[rusqlite](https://github.com/rusqlite/rusqlite)、[reqwest](https://github.com/seanmonstar/reqwest)、[Souvlaki](https://github.com/Sinono3/souvlaki)（系统媒体控制窗口消息循环架构思路）
- **同类开源客户端与协议参考**：[luren-dc/QQMusicApi](https://github.com/luren-dc/QQMusicApi)、[AynaLivePlayer/miaosic](https://github.com/AynaLivePlayer/miaosic)、[YAQMC](https://github.com/YAQMC)、[danny19862025/pulse-music-player](https://github.com/danny19862025/pulse-music-player)、[lostf1sh/rustune](https://github.com/lostf1sh/rustune)、[qier222/YesPlayMusic](https://github.com/qier222/YesPlayMusic)、[SPlayer-Dev/SPlayer](https://github.com/SPlayer-Dev/SPlayer)

---

## 免责声明

1. 本项目仅用于个人技术学习、桌面架构研究与本人电脑本地日常听歌，与腾讯公司及 QQ 音乐官方无任何从属、合作或授权关系。
2. 所有音乐曲目、专辑封面、歌词及相关内容版权均归原著作权人及官方平台所有；本软件仅在登录用户本人官方账号的前提下按官方接口规范请求对应权益内的标准资源，不提供任何绕过付费、解密受保护内容或盗版分发能力。
3. 请勿将本项目用于任何商业用途或违反相关服务条款与法律法规的行为，因不当使用产生的一切后果由使用者自行承担。
