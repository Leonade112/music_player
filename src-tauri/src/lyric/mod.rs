//! Step 5 歌词引擎与专辑封面主色调提取模块：
//!
//! - `decrypt`: 纯 Rust QQ 音乐 QRC 自定义 3DES-EDE ECB 解密与 zlib 解压
//! - `parser`: QRC XML 解包、毫秒级逐字时间轴、LRC 降级与翻译/罗马音对齐
//! - `fetch`: 官方 `GetPlayLyricInfo` 拉取、传统 LRC 兜底、本地 `.lrc`/内嵌歌词与 SQLite 缓存
//! - `palette`: 基于 `image` crate 的封面主色调 48x48 快速量化提取与护眼深色限幅

pub mod decrypt;
pub mod fetch;
pub mod palette;
pub mod parser;
