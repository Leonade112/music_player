//! Step 3 & Step 4 本地 SQLite 持久化、边听边存缓存与合规下载管理层。
//!
//! - `migrations`: WAL 模式与全量表结构迁移（含 `recent_plays` / `cache_entries` / `downloaded_tracks`）
//! - `db`: Tauri 应用数据目录 SQLite 连接与 `audio` / `covers` / `downloads` 目录初始化
//! - `repo`: 用户偏好设置、单账号登录凭证、设备标识、本地曲库、已下载记录、最近播放、搜索历史与缓存元数据仓储
//! - `cache`: 渐进式“边听边存”下载调度、LRU 淘汰与孤儿半成品清理
//! - `downloader`: 独立合规本地下载任务调度、命名净化与系统资源管理器定位

pub mod cache;
pub mod db;
pub mod downloader;
pub mod migrations;
pub mod repo;
