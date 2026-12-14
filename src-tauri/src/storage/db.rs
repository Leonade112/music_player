//! SQLite 数据库连接与本地缓存/下载目录管理。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use tauri::{AppHandle, Manager};

use crate::storage::migrations::run_migrations;

#[derive(Clone)]
pub struct StorageDb {
    conn: Arc<Mutex<Connection>>,
    audio_cache_dir: PathBuf,
    covers_cache_dir: PathBuf,
    downloads_dir: PathBuf,
}

impl StorageDb {
    /// 在 Tauri 标准应用数据目录初始化 SQLite，并创建音频/封面缓存及本地下载目录
    pub fn open_for_app(app: &AppHandle) -> Result<Self, String> {
        let data_dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("获取应用数据目录失败: {e}"))?;
        let cache_dir = app
            .path()
            .app_cache_dir()
            .map_err(|e| format!("获取应用缓存目录失败: {e}"))?;

        fs::create_dir_all(&data_dir)
            .map_err(|e| format!("创建应用数据目录失败: {e}"))?;

        let audio_cache_dir = cache_dir.join("audio");
        let covers_cache_dir = cache_dir.join("covers");
        let downloads_dir = data_dir.join("downloads");
        fs::create_dir_all(&audio_cache_dir)
            .map_err(|e| format!("创建音频缓存目录失败: {e}"))?;
        fs::create_dir_all(&covers_cache_dir)
            .map_err(|e| format!("创建封面缓存目录失败: {e}"))?;
        fs::create_dir_all(&downloads_dir)
            .map_err(|e| format!("创建本地下载目录失败: {e}"))?;

        let db_path = data_dir.join("qqmusic-lite.db");
        Self::open_at_path(&db_path, audio_cache_dir, covers_cache_dir, downloads_dir)
    }

    pub fn open_at_path(
        db_path: &Path,
        audio_cache_dir: PathBuf,
        covers_cache_dir: PathBuf,
        downloads_dir: PathBuf,
    ) -> Result<Self, String> {
        let conn = Connection::open(db_path)
            .map_err(|e| format!("打开 SQLite 数据库 {} 失败: {e}", db_path.display()))?;
        run_migrations(&conn)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            audio_cache_dir,
            covers_cache_dir,
            downloads_dir,
        })
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("创建内存 SQLite 数据库失败: {e}"))?;
        run_migrations(&conn)?;
        let temp = std::env::temp_dir().join("qqmusic-lite-test");
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            audio_cache_dir: temp.join("audio"),
            covers_cache_dir: temp.join("covers"),
            downloads_dir: temp.join("downloads"),
        })
    }

    pub fn with_conn<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&Connection) -> Result<T, rusqlite::Error>,
    {
        let guard = self
            .conn
            .lock()
            .map_err(|_| "SQLite 连接锁异常".to_string())?;
        f(&guard).map_err(|e| format!("SQLite 查询/写入失败: {e}"))
    }

    pub fn audio_cache_dir(&self) -> &Path {
        &self.audio_cache_dir
    }

    pub fn covers_cache_dir(&self) -> &Path {
        &self.covers_cache_dir
    }

    pub fn downloads_dir(&self) -> &Path {
        &self.downloads_dir
    }

    /// 优雅退出前强制执行 SQLite WAL 截断刷盘，防止意外残留 `-wal` / `-shm`
    pub fn checkpoint_wal(&self) {
        if let Err(err) = self.with_conn(|conn| conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")) {
            eprintln!("[storage] wal_checkpoint failed on shutdown: {err}");
        }
    }
}
