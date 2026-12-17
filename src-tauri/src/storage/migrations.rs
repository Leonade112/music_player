//! SQLite 表结构初始化与版本化迁移。

use rusqlite::Connection;

const SCHEMA_VERSION: i32 = 6;

const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS app_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS auth_credentials (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    login_type TEXT,
    musicid INTEGER,
    str_musicid TEXT,
    musickey TEXT,
    refresh_key TEXT,
    refresh_idx TEXT,
    openid TEXT,
    unionid TEXT,
    encrypt_uin TEXT,
    nick TEXT,
    avatar_url TEXT,
    vip_level INTEGER,
    is_green_vip INTEGER,
    extra_json TEXT,
    expires_at INTEGER,
    updated_at INTEGER
);

CREATE TABLE IF NOT EXISTS local_tracks (
    path TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    artist TEXT NOT NULL,
    album TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    sample_rate INTEGER,
    bit_depth INTEGER,
    format TEXT,
    cover_data_url TEXT,
    added_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS recent_plays (
    track_id TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    played_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS cache_entries (
    cache_key TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    file_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    quality TEXT,
    last_accessed_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_recent_plays_played_at ON recent_plays(played_at DESC);
CREATE INDEX IF NOT EXISTS idx_cache_entries_lru ON cache_entries(kind, last_accessed_at ASC);
"#;

const MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS downloaded_tracks (
    song_mid TEXT PRIMARY KEY,
    track_id TEXT NOT NULL,
    title TEXT NOT NULL,
    artist TEXT NOT NULL,
    album TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    quality TEXT NOT NULL,
    file_path TEXT NOT NULL,
    file_size INTEGER NOT NULL,
    cover_url TEXT,
    payload_json TEXT NOT NULL,
    downloaded_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_downloaded_tracks_at ON downloaded_tracks(downloaded_at DESC);
"#;

const MIGRATION_V3: &str = r#"
CREATE TABLE IF NOT EXISTS lyric_cache (
    song_mid TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS cover_palettes (
    palette_key TEXT PRIMARY KEY,
    primary_hex TEXT NOT NULL,
    secondary_hex TEXT NOT NULL,
    accent_hex TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS user_playlist_tracks (
    dir_id INTEGER NOT NULL,
    song_mid TEXT NOT NULL,
    PRIMARY KEY (dir_id, song_mid)
);

CREATE INDEX IF NOT EXISTS idx_user_playlist_tracks_mid ON user_playlist_tracks(song_mid);
"#;

const MIGRATION_V4: &str = r#"
CREATE TABLE IF NOT EXISTS radio_feedback_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    song_mid TEXT NOT NULL,
    song_id INTEGER,
    title TEXT NOT NULL,
    artist TEXT NOT NULL,
    singer_mid TEXT,
    action TEXT NOT NULL,
    listened_ms INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_radio_feedback_created ON radio_feedback_events(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_radio_feedback_action ON radio_feedback_events(action, created_at DESC);

CREATE TABLE IF NOT EXISTS radio_disliked_tracks (
    song_mid TEXT PRIMARY KEY,
    song_id INTEGER,
    title TEXT NOT NULL,
    artist TEXT NOT NULL,
    singer_mid TEXT,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_radio_disliked_created ON radio_disliked_tracks(created_at DESC);
"#;

const MIGRATION_V5: &str = r#"
CREATE TABLE IF NOT EXISTS radio_seen_history (
    song_mid TEXT PRIMARY KEY,
    seen_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_radio_seen_history_at ON radio_seen_history(seen_at DESC);
"#;

const MIGRATION_V6: &str = r#"
CREATE TABLE IF NOT EXISTS track_loudness (
    track_key TEXT PRIMARY KEY,
    integrated_lufs REAL NOT NULL,
    sample_peak REAL NOT NULL,
    source TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

pub fn run_migrations(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;",
    )
    .map_err(|e| format!("初始化 SQLite PRAGMA 失败: {e}"))?;

    let current_version: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap_or(0);

    if current_version < 1 {
        conn.execute_batch(MIGRATION_V1)
            .map_err(|e| format!("执行 SQLite 迁移 v1 失败: {e}"))?;
    }

    if current_version < 2 {
        conn.execute_batch(MIGRATION_V2)
            .map_err(|e| format!("执行 SQLite 迁移 v2 失败: {e}"))?;
    }

    if current_version < 3 {
        conn.execute_batch(MIGRATION_V3)
            .map_err(|e| format!("执行 SQLite 迁移 v3 失败: {e}"))?;
    }

    if current_version < 4 {
        conn.execute_batch(MIGRATION_V4)
            .map_err(|e| format!("执行 SQLite 迁移 v4 失败: {e}"))?;
    }

    if current_version < 5 {
        conn.execute_batch(MIGRATION_V5)
            .map_err(|e| format!("执行 SQLite 迁移 v5 失败: {e}"))?;
    }

    if current_version < 6 {
        conn.execute_batch(MIGRATION_V6)
            .map_err(|e| format!("执行 SQLite 迁移 v6 失败: {e}"))?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(|e| format!("更新 SQLite user_version 失败: {e}"))?;
    }

    Ok(())
}
