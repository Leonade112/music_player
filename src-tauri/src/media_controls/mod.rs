//! 系统级媒体控制与物理媒体键模块（Windows SMTC）。
//!
//! 关键架构原则：
//! - 在 Windows 上创建一条专用极轻量后台 Win32 消息线程与纯隐藏顶层 `HWND`，
//!   绝不绑定到 Tauri `main` 主窗口 `HWND`；
//! - 主窗口关闭销毁释放 WebView2 内存后，SMTC 卡片、专辑封面缩略图与键盘物理媒体键
//!   依然 100% 持续在线可用；
//! - 退出程序时显式清空元数据、释放事件回调并销毁隐藏窗口线程，绝不残留系统“幽灵卡片”。

#[cfg(target_os = "windows")]
mod windows_smtc;

use std::fs;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use tauri::AppHandle;

use crate::api::client::{detect_image_mime, QqMusicClient};
use crate::core::state::{PlayerStatus, TrackSummary};
use crate::storage::db::StorageDb;

#[derive(Debug, Clone)]
pub struct SmtcTrackMeta {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub cover_path: Option<PathBuf>,
}

/// 跨平台系统级媒体控制句柄（Windows 上桥接至专用隐藏 `HWND` 的 WinRT SMTC 线程）
#[derive(Clone)]
pub struct MediaControlsHandle {
    #[cfg(target_os = "windows")]
    inner: windows_smtc::WindowsSmtcHandle,
}

impl MediaControlsHandle {
    pub fn start(app: AppHandle) -> Self {
        #[cfg(target_os = "windows")]
        {
            Self {
                inner: windows_smtc::WindowsSmtcHandle::start(app),
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = app;
            Self {}
        }
    }

    pub fn update_track(&self, meta: SmtcTrackMeta) {
        #[cfg(target_os = "windows")]
        self.inner.update_track(meta);
        #[cfg(not(target_os = "windows"))]
        let _ = meta;
    }

    pub fn update_cover(&self, track_id: String, cover_path: PathBuf) {
        #[cfg(target_os = "windows")]
        self.inner.update_cover(track_id, cover_path);
        #[cfg(not(target_os = "windows"))]
        let _ = (track_id, cover_path);
    }

    pub fn update_playback(
        &self,
        status: PlayerStatus,
        position_ms: u64,
        duration_ms: u64,
        can_prev: bool,
        can_next: bool,
    ) {
        #[cfg(target_os = "windows")]
        self.inner
            .update_playback(status, position_ms, duration_ms, can_prev, can_next);
        #[cfg(not(target_os = "windows"))]
        let _ = (status, position_ms, duration_ms, can_prev, can_next);
    }

    pub fn update_timeline(&self, position_ms: u64, duration_ms: u64) {
        #[cfg(target_os = "windows")]
        self.inner.update_timeline(position_ms, duration_ms);
        #[cfg(not(target_os = "windows"))]
        let _ = (position_ms, duration_ms);
    }

    pub fn shutdown(&self) {
        #[cfg(target_os = "windows")]
        self.inner.shutdown();
    }
}

/// 同步快查当前曲目是否已在本地磁盘有可用封面缓存（不发起网络请求）
pub fn existing_cached_cover_path(storage: &StorageDb, track: &TrackSummary) -> Option<PathBuf> {
    if let Some(ref album_mid) = track.album_mid {
        let safe_mid = sanitize_mid(album_mid);
        if !safe_mid.is_empty() && safe_mid != "0000000000000000" {
            let p = storage
                .covers_cache_dir()
                .join(format!("album_{safe_mid}_300.jpg"));
            if is_non_empty_file(&p) {
                return Some(p);
            }
        }
    }

    let hash = fnv1a_64(track.id.as_bytes());
    for ext in ["jpg", "png", "webp"] {
        let p = storage
            .covers_cache_dir()
            .join(format!("local_{hash:016x}.{ext}"));
        if is_non_empty_file(&p) {
            return Some(p);
        }
    }

    None
}

/// 为 SMTC 解析并落盘真实专辑封面文件（在线复用/拉取封面缓存；本地内嵌封面转存至 `covers/local_{hash}.{ext}`）
pub async fn ensure_cover_file_for_smtc(
    api_client: &QqMusicClient,
    storage: &StorageDb,
    track: &TrackSummary,
) -> Option<PathBuf> {
    if let Some(existing) = existing_cached_cover_path(storage, track) {
        return Some(existing);
    }

    // 1. 在线曲目：按 album_mid 拉取并缓存至磁盘
    if let Some(ref album_mid) = track.album_mid {
        let safe_mid = sanitize_mid(album_mid);
        if !safe_mid.is_empty() && safe_mid != "0000000000000000" {
            let cache_file = storage
                .covers_cache_dir()
                .join(format!("album_{safe_mid}_300.jpg"));
            let remote = format!(
                "https://y.gtimg.cn/music/photo_new/T002R300x300M000{safe_mid}.jpg?max_age=2592000"
            );
            if let Ok((bytes, _)) = api_client.download_image_bytes(&remote).await {
                if !bytes.is_empty() {
                    let _ = fs::create_dir_all(storage.covers_cache_dir());
                    if fs::write(&cache_file, &bytes).is_ok() {
                        let _ = storage.upsert_cache_entry(
                            &format!("album_{safe_mid}_300"),
                            "cover",
                            &cache_file.to_string_lossy(),
                            bytes.len() as u64,
                            None,
                        );
                        return Some(cache_file);
                    }
                }
            }
        }
    }

    // 2. 本地曲目内嵌封面（Base64 Data URL）：写入 covers 缓存目录供 SMTC 读取
    if let Some(ref data_url) = track.cover_data_url {
        if let Some((bytes, mime_hint)) = decode_data_url_image(data_url) {
            let (_, ext) = detect_image_mime(&bytes, &mime_hint);
            let hash = fnv1a_64(track.id.as_bytes());
            let target = storage
                .covers_cache_dir()
                .join(format!("local_{hash:016x}.{ext}"));
            let _ = fs::create_dir_all(storage.covers_cache_dir());
            if fs::write(&target, &bytes).is_ok() {
                let _ = storage.upsert_cache_entry(
                    &format!("local_cover_{hash:016x}"),
                    "cover",
                    &target.to_string_lossy(),
                    bytes.len() as u64,
                    None,
                );
                return Some(target);
            }
        }
    }

    None
}

/// 清理 Windows `\\?\` 逐字路径前缀，确保 WinRT `StorageFile::GetFileFromPathAsync` 稳定识别
pub fn clean_win32_path(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped.replace('/', "\\")
}

/// 将本地磁盘路径格式化为规范 `file:///` URI（正斜杠 + 空格/特殊字符百分号编码）
pub fn path_to_file_uri(path: &Path) -> String {
    let clean = clean_win32_path(path).replace('\\', "/");
    let trimmed = clean.trim_start_matches('/');
    let mut encoded = String::with_capacity(trimmed.len() + 16);
    encoded.push_str("file:///");
    for byte in trimmed.as_bytes() {
        match *byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'/'
            | b':' => encoded.push(*byte as char),
            other => {
                encoded.push_str(&format!("%{other:02X}"));
            }
        }
    }
    encoded
}

fn is_non_empty_file(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_file() && m.len() > 0).unwrap_or(false)
}

fn sanitize_mid(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

fn decode_data_url_image(data_url: &str) -> Option<(Vec<u8>, String)> {
    let (header, b64) = data_url.split_once(',')?;
    if !header.contains("base64") {
        return None;
    }
    let mime = header
        .strip_prefix("data:")
        .and_then(|s| s.split(';').next())
        .unwrap_or("image/jpeg")
        .to_string();
    let bytes = BASE64_STANDARD.decode(b64.trim()).ok()?;
    if bytes.is_empty() {
        None
    } else {
        Some((bytes, mime))
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_windows_path_and_file_uri_safely() {
        let p = Path::new(r"C:\Users\Test User\covers\album_001.jpg");
        let uri = path_to_file_uri(p);
        assert!(uri.starts_with("file:///C:/Users/Test%20User/covers/album_001.jpg"));
    }

    #[test]
    fn decodes_embedded_data_url_cover_cleanly() {
        let payload = BASE64_STANDARD.encode([0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a]);
        let url = format!("data:image/png;base64,{payload}");
        let (bytes, mime) = decode_data_url_image(&url).expect("decode data url");
        assert_eq!(mime, "image/png");
        assert_eq!(&bytes[..4], &[0x89, 0x50, 0x4e, 0x47]);
    }
}
