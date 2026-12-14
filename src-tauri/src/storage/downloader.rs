//! 独立合规本地下载管理器（严格遵循当前已登录个人官方账号权益，绝不破解加密格式）。
//!
//! 流程：
//! 1. 优先复用本地已 100% 完整落盘的同音质边听边存音频缓存（零流量秒级拷贝）；
//! 2. 否则携带个人官方凭证通过 `CgiGetVkey`（支持过期自动静默续期一次）获取官方非加密直链；
//! 3. 流式写入 `{target}.part` 并实时推送 `app://download-status` 进度事件；
//! 4. 写完关闭句柄后再重命名为 `{歌手} - {歌名}.{ext}`，并持久化到 SQLite `downloaded_tracks` 表。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::api::client::QqMusicClient;
use crate::api::media::{
    open_first_playable_candidate, quality_fallback_chain, resolve_official_media_candidates,
    TrackQualityHints,
};
use crate::core::state::{AppState, QualityLevel, TrackSummary};
use crate::storage::cache::audio_cache_key;
use crate::storage::db::StorageDb;
use crate::storage::repo::DownloadedTrackRecord;

pub const EVENT_DOWNLOAD_STATUS: &str = "app://download-status";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatusEvent {
    pub song_mid: String,
    pub track_id: String,
    pub status: String, // "downloading" | "completed" | "failed"
    pub progress: f32,
    pub file_path: Option<String>,
    pub quality: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Default)]
pub struct DownloadManager {
    active: Arc<Mutex<HashMap<String, f32>>>,
}

impl DownloadManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_song_mids(&self) -> Vec<String> {
        self.active
            .lock()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// 启动单曲异步下载（幂等去重：同曲目正在下载时忽略重复触发）
    pub fn enqueue_download(
        &self,
        app: AppHandle,
        state: AppState,
        api_client: QqMusicClient,
        storage: StorageDb,
        track: TrackSummary,
        requested_quality: QualityLevel,
    ) -> Result<bool, String> {
        let Some(song_mid) = track.song_mid.clone().filter(|s| !s.trim().is_empty()) else {
            return Err("该曲目不是在线歌曲，无法执行在线下载".to_string());
        };

        {
            let mut guard = self
                .active
                .lock()
                .map_err(|_| "下载管理器状态锁异常".to_string())?;
            if guard.contains_key(&song_mid) {
                return Ok(false);
            }
            guard.insert(song_mid.clone(), 0.0);
        }

        emit_download_event(
            &app,
            DownloadStatusEvent {
                song_mid: song_mid.clone(),
                track_id: track.id.clone(),
                status: "downloading".to_string(),
                progress: 0.02,
                file_path: None,
                quality: None,
                error: None,
            },
        );

        let mgr = self.clone();
        tauri::async_runtime::spawn(async move {
            let result = run_download_job(
                &app,
                &state,
                &api_client,
                &storage,
                &track,
                &song_mid,
                requested_quality,
            )
            .await;

            if let Ok(mut guard) = mgr.active.lock() {
                guard.remove(&song_mid);
            }

            match result {
                Ok(record) => {
                    state.refresh_downloaded_mids(&app);
                    emit_download_event(
                        &app,
                        DownloadStatusEvent {
                            song_mid: song_mid.clone(),
                            track_id: track.id.clone(),
                            status: "completed".to_string(),
                            progress: 1.0,
                            file_path: Some(record.file_path.clone()),
                            quality: Some(record.quality.clone()),
                            error: None,
                        },
                    );
                    state.emit_toast(
                        &app,
                        "success",
                        format!("已下载《{}》（{}）", track.title, record.quality.to_uppercase()),
                    );
                }
                Err(err) => {
                    emit_download_event(
                        &app,
                        DownloadStatusEvent {
                            song_mid: song_mid.clone(),
                            track_id: track.id.clone(),
                            status: "failed".to_string(),
                            progress: 0.0,
                            file_path: None,
                            quality: None,
                            error: Some(err.clone()),
                        },
                    );
                    state.emit_toast(
                        &app,
                        "warning",
                        format!("下载《{}》失败：{err}", track.title),
                    );
                }
            }
        });

        Ok(true)
    }
}

async fn run_download_job(
    app: &AppHandle,
    state: &AppState,
    api_client: &QqMusicClient,
    storage: &StorageDb,
    track: &TrackSummary,
    song_mid: &str,
    requested_quality: QualityLevel,
) -> Result<DownloadedTrackRecord, String> {
    let downloads_dir = storage.downloads_dir().to_path_buf();
    fs::create_dir_all(&downloads_dir).map_err(|e| format!("创建下载目录失败: {e}"))?;

    // 1. 若本地已有目标或更高音质的完整音频缓存，直接零流量复制
    for q in quality_fallback_chain(requested_quality) {
        if q != requested_quality {
            break;
        }
        let cache_key = audio_cache_key(song_mid, q);
        if let Ok(Some(cached_path)) = storage.get_valid_audio_cache_path(&cache_key) {
            let src = PathBuf::from(&cached_path);
            let ext = src
                .extension()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(default_ext_for_quality(q))
                .to_string();
            let target = build_unique_download_path(&downloads_dir, &track.artist, &track.title, &ext);
            let src_clone = src.clone();
            let target_clone = target.clone();
            let size = tauri::async_runtime::spawn_blocking(move || {
                fs::copy(&src_clone, &target_clone)
                    .map_err(|e| format!("复制本地缓存到下载目录失败: {e}"))
            })
            .await
            .map_err(|e| format!("下载复制任务异常: {e}"))??;

            return persist_download_record(storage, track, song_mid, q, &target, size);
        }
    }

    // 2. 通过官方 UrlGetVkey / CgiGetVkey 解析全档位候选直链（串行化防并发过期静默续期重试一次）
    let mut cred = state.current_credential();
    if let Some(ref c) = cred {
        if c.is_near_expiry() && c.can_refresh() {
            if let Ok(refreshed) = state
                .refresh_credential_serialized(api_client, false)
                .await
            {
                cred = Some(refreshed);
            }
        }
    }

    let hints = TrackQualityHints::from_track(track);
    let candidates = match resolve_official_media_candidates(
        api_client,
        cred.as_ref(),
        song_mid,
        track.media_mid.as_deref(),
        requested_quality,
        hints,
    )
    .await
    {
        Ok(list) => list,
        Err(first_err) => {
            if first_err.auth_expired {
                if let Some(ref c) = cred {
                    if c.can_refresh() {
                        if let Ok(refreshed) = state
                            .refresh_credential_serialized(api_client, true)
                            .await
                        {
                            resolve_official_media_candidates(
                                api_client,
                                Some(&refreshed),
                                song_mid,
                                track.media_mid.as_deref(),
                                requested_quality,
                                hints,
                            )
                            .await
                            .map_err(|e| e.message)?
                        } else {
                            return Err(first_err.message);
                        }
                    } else {
                        return Err(first_err.message);
                    }
                } else {
                    return Err(first_err.message);
                }
            } else {
                return Err(first_err.message);
            }
        }
    };

    // 3. 逐档探测真实 HTTP 200 音频流（跳过 404/403 候选），流式写入临时 .part 文件
    let (resolved, mut response) = open_first_playable_candidate(api_client, &candidates).await?;

    let target = build_unique_download_path(
        &downloads_dir,
        &track.artist,
        &track.title,
        &resolved.extension,
    );
    let part_path = target.with_extension(format!("{}.part", resolved.extension));

    let total_bytes = response.content_length().unwrap_or(0);

    let mut file = File::create(&part_path).map_err(|e| format!("创建下载临时文件失败: {e}"))?;
    let mut downloaded: u64 = 0;
    let mut last_emitted_pct: u32 = 2;

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("下载音频流中断: {e}"))?
    {
        if chunk.is_empty() {
            continue;
        }
        if let Err(err) = file.write_all(&chunk) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(format!("写入下载文件失败: {err}"));
        }
        downloaded += chunk.len() as u64;

        if let Some(raw_pct) = (downloaded.saturating_mul(100)).checked_div(total_bytes) {
            let pct = raw_pct.min(99) as u32;
            if pct >= last_emitted_pct + 5 {
                last_emitted_pct = pct;
                emit_download_event(
                    app,
                    DownloadStatusEvent {
                        song_mid: song_mid.to_string(),
                        track_id: track.id.clone(),
                        status: "downloading".to_string(),
                        progress: (pct as f32) / 100.0,
                        file_path: None,
                        quality: None,
                        error: None,
                    },
                );
            }
        }
    }

    if let Err(err) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(format!("刷新下载缓冲区失败: {err}"));
    }
    drop(file);

    if downloaded == 0 {
        let _ = fs::remove_file(&part_path);
        return Err("下载内容为空".to_string());
    }

    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    fs::rename(&part_path, &target).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        format!("保存最终下载文件失败: {e}")
    })?;

    persist_download_record(
        storage,
        track,
        song_mid,
        resolved.actual_quality,
        &target,
        downloaded,
    )
}

fn persist_download_record(
    storage: &StorageDb,
    track: &TrackSummary,
    song_mid: &str,
    quality: QualityLevel,
    target: &Path,
    file_size: u64,
) -> Result<DownloadedTrackRecord, String> {
    let quality_tag = match quality {
        QualityLevel::HiRes => "hiRes",
        QualityLevel::Sq => "sq",
        QualityLevel::Hq => "hq",
        QualityLevel::Standard => "standard",
    };

    let mut stored_track = track.clone();
    stored_track.actual_quality = Some(quality);
    stored_track.file_path = Some(target.to_string_lossy().to_string());
    stored_track.is_cached = true;

    storage.upsert_downloaded_track(
        song_mid,
        &stored_track,
        quality_tag,
        &target.to_string_lossy(),
        file_size,
    )
}

fn default_ext_for_quality(q: QualityLevel) -> &'static str {
    match q {
        QualityLevel::HiRes | QualityLevel::Sq => "flac",
        QualityLevel::Hq | QualityLevel::Standard => "mp3",
    }
}

fn emit_download_event(app: &AppHandle, payload: DownloadStatusEvent) {
    if app.get_webview_window("main").is_some() {
        let _ = app.emit(EVENT_DOWNLOAD_STATUS, &payload);
    }
}

/// 清理 Windows/跨平台非法文件名字符，避免保留设备名与超长路径
pub fn sanitize_filename_component(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    let mut safe: String = trimmed.chars().take(72).collect();
    if safe.is_empty() {
        safe = "未知".to_string();
    }

    let upper = safe.to_ascii_uppercase();
    let is_reserved = matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        safe.push('_');
    }
    safe
}

pub fn build_unique_download_path(dir: &Path, artist: &str, title: &str, ext: &str) -> PathBuf {
    let safe_artist = sanitize_filename_component(artist);
    let safe_title = sanitize_filename_component(title);
    let safe_ext = ext
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();
    let final_ext = if safe_ext.is_empty() {
        "mp3".to_string()
    } else {
        safe_ext.to_ascii_lowercase()
    };

    let base_name = format!("{safe_artist} - {safe_title}");
    let first = dir.join(format!("{base_name}.{final_ext}"));
    if !first.exists() {
        return first;
    }

    for idx in 1..=99 {
        let candidate = dir.join(format!("{base_name} ({idx}).{final_ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    first
}

/// 在系统文件管理器中打开下载目录或定位指定文件
pub fn reveal_in_file_manager(target: &Path, select_file: bool) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        if select_file && target.is_file() {
            cmd.arg(format!("/select,{}", target.display()));
        } else {
            let dir = if target.is_dir() {
                target
            } else {
                target.parent().unwrap_or(target)
            };
            let _ = fs::create_dir_all(dir);
            cmd.arg(dir);
        }
        cmd.spawn()
            .map_err(|e| format!("打开资源管理器失败: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        if select_file && target.is_file() {
            cmd.arg("-R").arg(target);
        } else {
            cmd.arg(target);
        }
        cmd.spawn().map_err(|e| format!("打开访达失败: {e}"))?;
        Ok(())
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let dir = if target.is_dir() {
            target
        } else {
            target.parent().unwrap_or(target)
        };
        std::process::Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map_err(|e| format!("打开文件管理器失败: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_windows_illegal_filename_characters() {
        assert_eq!(sanitize_filename_component("周杰伦 / 梁心颐"), "周杰伦 _ 梁心颐");
        assert_eq!(sanitize_filename_component("A:B*C?D\"E<F>G|H."), "A_B_C_D_E_F_G_H");
        assert_eq!(sanitize_filename_component("CON"), "CON_");
        assert_eq!(sanitize_filename_component("   "), "未知");
    }
}
