//! 边听边存音频缓存、封面磁盘缓存与 LRU 容量淘汰管理层。

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::audio::source::ProgressiveCacheHandle;
use crate::core::state::{QualityLevel, TrackSummary};
use crate::storage::db::StorageDb;

/// 默认最大音频缓存上限（2048 MB）
pub const DEFAULT_MAX_CACHE_MB: u64 = 2048;
/// 渐进式起播前预缓冲字节（96KB 足以覆盖 FLAC/MP3/M4A 容器头并平滑起播）
pub const PROGRESSIVE_PREBUFFER_BYTES: u64 = 96 * 1024;
/// 单个音频流分片最大读取超时（防止休眠/切换代理后僵尸半开 TCP 永久挂起）
const STREAM_CHUNK_READ_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheStats {
    pub audio_count: usize,
    pub audio_bytes: u64,
    pub cover_count: usize,
    pub cover_bytes: u64,
    pub max_cache_mb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedAudioEntryView {
    pub cache_key: String,
    pub song_mid: String,
    pub quality: String,
    pub file_path: String,
    pub size_bytes: u64,
    pub last_accessed_at: i64,
    pub track: Option<TrackSummary>,
}

struct ActiveDownloadSlot {
    cancel: CancellationToken,
    handle: Arc<ProgressiveCacheHandle>,
}

/// 管理当前正在进行中的在线流式“边听边存”下载任务（切歌时安全取消并清理半成品）
#[derive(Clone, Default)]
pub struct StreamDownloadManager {
    active: Arc<Mutex<Option<ActiveDownloadSlot>>>,
}

impl StreamDownloadManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel_active(&self) {
        if let Ok(mut guard) = self.active.lock() {
            if let Some(slot) = guard.take() {
                slot.cancel.cancel();
                slot.handle.mark_cancelled();
            }
        }
    }

    pub fn replace_active(
        &self,
        cancel: CancellationToken,
        handle: Arc<ProgressiveCacheHandle>,
    ) {
        if let Ok(mut guard) = self.active.lock() {
            if let Some(prev) = guard.replace(ActiveDownloadSlot { cancel, handle }) {
                prev.cancel.cancel();
                prev.handle.mark_cancelled();
            }
        }
    }
}

pub fn audio_cache_key(song_mid: &str, quality: QualityLevel) -> String {
    format!("{song_mid}_{}", quality_key(quality))
}

pub fn quality_key(quality: QualityLevel) -> &'static str {
    match quality {
        QualityLevel::Standard => "standard",
        QualityLevel::Hq => "hq",
        QualityLevel::Sq => "sq",
        QualityLevel::HiRes => "hires",
    }
}

pub fn audio_cache_file_path(
    storage: &StorageDb,
    song_mid: &str,
    quality: QualityLevel,
    extension: &str,
) -> PathBuf {
    let safe_mid: String = song_mid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let ext = extension.trim_start_matches('.').to_ascii_lowercase();
    let ext = if ext.is_empty() { "audio" } else { ext.as_str() };
    storage
        .audio_cache_dir()
        .join(format!("{safe_mid}_{}.{ext}", quality_key(quality)))
}

/// 启动渐进式流式下载任务（直接消费已验证 HTTP 200 的音频流响应），写入最终路径并在 100% 校验完整后入库 SQLite + 执行 LRU 淘汰
#[allow(clippy::too_many_arguments)]
pub fn spawn_progressive_download(
    download_mgr: &StreamDownloadManager,
    storage: StorageDb,
    mut resp: reqwest::Response,
    song_mid: String,
    quality: QualityLevel,
    extension: String,
    track_meta: Option<TrackSummary>,
) -> Result<Arc<ProgressiveCacheHandle>, String> {
    let target_path = audio_cache_file_path(&storage, &song_mid, quality, &extension);
    if let Some(parent) = target_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    // 预先创建空文件，确保 Decoder 打开只读句柄时文件已就位
    let mut writer = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .read(true)
        .open(&target_path)
        .map_err(|e| format!("创建音频缓存文件失败: {e}"))?;

    let content_len = resp.content_length().unwrap_or(0);
    let handle = ProgressiveCacheHandle::new(target_path.clone(), extension, content_len);
    let cancel = CancellationToken::new();
    download_mgr.replace_active(cancel.clone(), handle.clone());

    let cache_key = audio_cache_key(&song_mid, quality);
    let handle_bg = handle.clone();
    let quality_str = quality_key(quality).to_string();

    tauri::async_runtime::spawn(async move {
        let download_res: Result<u64, String> = async {
            let mut total_written: u64 = 0;

            loop {
                if handle_bg.cancelled.load(Ordering::Acquire) {
                    return Err("cancelled".to_string());
                }

                let next_chunk = tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err("cancelled".to_string());
                    }
                    timed = tokio::time::timeout(STREAM_CHUNK_READ_TIMEOUT, resp.chunk()) => {
                        match timed {
                            Ok(chunk_res) => chunk_res,
                            Err(_) => {
                                return Err(format!(
                                    "音频流接收超时（{}s 无数据）",
                                    STREAM_CHUNK_READ_TIMEOUT.as_secs()
                                ));
                            }
                        }
                    }
                };

                match next_chunk {
                    Ok(Some(bytes)) => {
                        if !bytes.is_empty() {
                            writer
                                .write_all(&bytes)
                                .map_err(|e| format!("写入音频缓存失败: {e}"))?;
                            total_written += bytes.len() as u64;
                            handle_bg.advance_downloaded(total_written);
                        }
                    }
                    Ok(None) => break,
                    Err(err) => return Err(format!("音频流读取失败: {err}")),
                }
            }

            writer
                .flush()
                .map_err(|e| format!("刷盘音频缓存失败: {e}"))?;

            if content_len > 0 && total_written < content_len {
                return Err(format!(
                    "音频流不完整 ({total_written}/{content_len} bytes)"
                ));
            }
            if total_written == 0 {
                return Err("音频流为空".to_string());
            }

            Ok(total_written)
        }
        .await;

        // 释放写文件句柄后再决定登记入库或清理半成品
        drop(writer);

        match download_res {
            Ok(final_bytes) => {
                handle_bg.mark_completed(final_bytes);
                let _ = storage.upsert_cache_entry(
                    &cache_key,
                    "audio",
                    &target_path.to_string_lossy(),
                    final_bytes,
                    Some(&quality_str),
                );
                if let Some(track) = track_meta {
                    let _ = storage.save_cached_track_meta(&cache_key, &track);
                }
                let max_mb = storage.get_cache_limit_mb().unwrap_or(DEFAULT_MAX_CACHE_MB);
                let _ = storage.enforce_audio_lru_limit(max_mb * 1024 * 1024, Some(&cache_key));
            }
            Err(err) => {
                if err == "cancelled" || cancel.is_cancelled() {
                    handle_bg.mark_cancelled();
                } else {
                    eprintln!("[cache/audio] stream download aborted: {err}");
                    handle_bg.mark_failed();
                }
                // 延迟短暂等待解码器释放读句柄，随后尽力清理不完整残留（即使被占用也会在下次启动由孤儿清理回收）
                tokio::time::sleep(std::time::Duration::from_millis(180)).await;
                let _ = fs::remove_file(&target_path);
            }
        }
    });

    Ok(handle)
}

/// 清理音频缓存目录中未登记在 `cache_entries` 的孤儿半成品文件
pub fn cleanup_orphan_audio_files(storage: &StorageDb) {
    let Ok(known_paths) = storage.list_known_cache_paths("audio") else {
        return;
    };
    let known_set: HashSet<String> = known_paths
        .into_iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();

    if let Ok(entries) = fs::read_dir(storage.audio_cache_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let norm = path.to_string_lossy().to_ascii_lowercase();
                if !known_set.contains(&norm) {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
}
