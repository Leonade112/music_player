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

- **Rust 唯一事实来源与高低频隔离**：播放状态、队列、凭证与偏好统一由 Rust `AppState` 持有；前端仅作轻量展示，低频状态同步与高频进度 / 频谱推送彻底隔离，零触发主列表重渲染。
- **纯 Rust 实时音频管线**：零 HTML `<audio>`，基于 `symphonia → rubato → ringbuf → cpal / wasapi` 构建无锁音频链路，支持同采样率自动旁路、WASAPI 独占直通、余弦淡入淡出与 `rustfft` 实时频谱。
- **关闭销毁 WebView 的极致省内存**：关闭主窗口直接销毁 WebView 释放浏览器进程内存，仅留 Rust 核心、SMTC 与全局热键常驻系统托盘后台播放，唤醒时秒级重建并无感恢复现场。

| 层面 | 核心技术 | 职责 |
| :--- | :--- | :--- |
| **桌面容器** | `Tauri v2` | 窗口销毁重建、系统托盘、单实例保护与 `qmcover` 本地封面协议 |
| **前端展示** | `React 19` · `TypeScript` · `Zustand` · `@tanstack/react-virtual` | 极简浮岛 UI、高低频隔离订阅与长歌单虚拟滚动 |
| **音频引擎** | `symphonia` · `rubato` · `ringbuf` · `cpal` · `wasapi` · `rustfft` | 全格式解码、智能重采样、无锁缓冲、WASAPI 共享/独占与实时频谱 |
| **网络异步** | `tokio` · `reqwest` (`rustls-tls`) | 官方签名鉴权、扫码登录、渐进式拉流与热重载代理 |
| **存储解码** | `rusqlite` (`bundled`) · `lofty` · `flate2` · `image` | 本地 SQLite 持久化、元数据解析、QRC 逐字歌词解密与封面取色 |
| **系统原生** | `windows` · `webview2-com` | Windows SMTC 媒体控制、Win32 全局热键与最小化低内存休眠 |

<details>
<summary>查看项目目录结构</summary>

```text
.
├── docs/images/preview-home.png   # 主界面预览截图
├── src/                           # React + TypeScript 前端展示层
│   ├── components/
│   │   ├── views/                 # 推荐主页、电台、我喜欢、歌单/专辑/歌手、搜索、本地缓存
│   │   ├── NowPlayingOverlay.tsx  # 窗口级沉浸全屏播放页（封面/黑胶 + 氛围渐变）
│   │   ├── KaraokeLyricView.tsx   # QRC 逐字卡拉 OK 歌词视口
│   │   ├── PlayerBar.tsx          # 右下悬浮播放控制岛
│   │   ├── Sidebar.tsx            # 左侧导航栏（支持双击歌单随机起播）
│   │   ├── VirtualTrackList.tsx   # 虚拟滚动长列表
│   │   └── ...                    # 登录、设置、音质/歌单浮层、队列抽屉、频谱画布
│   ├── hooks/                     # 事件水合同步与应用内快捷键
│   ├── services/bridge.ts         # Tauri invoke 强类型桥接
│   ├── stores/                    # 低频 useAppStore 与高频进度/频谱隔离通道
│   ├── styles/                    # 浅色/深色主题变量与浮岛布局样式
│   └── types/protocol.ts          # 前后端共享状态协议定义
└── src-tauri/src/                 # 纯 Rust 后端与 Windows 原生集成
    ├── api/                       # 签名、扫码登录、推荐、电台漫游、搜索、歌单、取流与封面代理
    ├── audio/                     # 音频总控、渐进流音源、解码重采样、WASAPI 输出与 FFT 频谱
    ├── commands/mod.rs            # Tauri Commands 接口层
    ├── core/state.rs              # AppState 唯一事实来源与听歌行为反馈追踪
    ├── lyric/                     # QRC 3DES 解密、逐字解析与专辑封面主色调提取
    ├── media_controls/            # 独立隐藏 HWND 的 Windows SMTC 系统媒体控制
    ├── platform/                  # 窗口销毁重建、系统托盘、WebView2 低内存与 Win32 全局热键
    └── storage/                   # SQLite 迁移仓储、边听边存缓存与合规下载管理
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
