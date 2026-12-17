use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, State, WebviewWindow};

use crate::api::auth::{QrAuthManager, QrSessionStartResult};
use crate::api::client::{NetworkProxyConfig, QqMusicClient};
use crate::api::credential::{LoginType, StoredCredentialRecord};
use crate::api::library::{
    fetch_album_detail, fetch_playlist_detail, fetch_singer_detail, fetch_track_identity_by_mid,
    fetch_user_library, playlist_add_songs, playlist_create, playlist_remove_songs,
    resolve_track_write_identity, verify_track_in_cloud_playlist, AlbumDetailData,
    PlaylistDetailData, ResolvedSongIdentity, SingerDetailData,
};
use crate::api::radio::{
    fetch_radio_directory, fetch_radio_tracks, RadioDirectoryData, RoamFetchContext,
    PERSONAL_ROAM_RADIO_ID, PERSONAL_ROAM_RADIO_NAME,
};
use crate::api::recommend::{fetch_home_recommendations, fetch_roam_tracks, HomeRecommendData};
use crate::api::search::{fetch_hot_search_keys, search_desktop, SearchKind, SearchPageResult};
use crate::audio::engine::{AudioOutputConfig, AudioPipelineInfo};
use crate::audio::loudness::LoudnessNormConfig;
use crate::audio::metadata::{parse_local_track, scan_import_paths};
use crate::audio::output::{AudioDeviceInfo, TrackFadeConfig};
use crate::core::state::{
    AppSnapshot, AppState, PlayMode, QualityLevel, SeekResult, ThemeMode, TrackSummary, UiRoute,
};
use crate::lyric::parser::LyricDocument;
use crate::platform::{hotkey::GlobalHotkeyManager, win_memory, window};
use crate::storage::cache::{CacheStats, CachedAudioEntryView, StreamDownloadManager};
use crate::storage::db::StorageDb;
use crate::storage::downloader::{reveal_in_file_manager, DownloadManager};
use crate::storage::repo::{DislikedTrackRecord, DownloadedTrackRecord, RoamDiscoveryMode};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalImportResult {
    pub snapshot: AppSnapshot,
    pub imported_count: usize,
    pub skipped_encrypted_count: usize,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchMetaPayload {
    pub hot_keys: Vec<String>,
    pub history: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadedListPayload {
    pub tracks: Vec<DownloadedTrackRecord>,
    pub active_song_mids: Vec<String>,
    pub downloads_dir: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePlaylistCommandResult {
    pub snapshot: AppSnapshot,
    pub dir_id: Option<i64>,
    pub playlist_id: Option<String>,
    pub name: String,
}

/// 获取完整的低频应用状态快照（用于前端挂载与 WebView 销毁重建后的瞬间水合）
#[tauri::command]
pub fn get_app_snapshot(state: State<'_, AppState>) -> AppSnapshot {
    state.snapshot()
}

#[tauri::command]
pub fn player_toggle_play(app: AppHandle, state: State<'_, AppState>) -> AppSnapshot {
    state.toggle_play(&app)
}

#[tauri::command]
pub fn player_next(app: AppHandle, state: State<'_, AppState>) -> AppSnapshot {
    state.next_track(&app, false)
}

#[tauri::command]
pub fn player_prev(app: AppHandle, state: State<'_, AppState>) -> AppSnapshot {
    state.prev_track(&app)
}

#[tauri::command]
pub fn player_seek(position_ms: u64, app: AppHandle, state: State<'_, AppState>) -> SeekResult {
    state.seek(position_ms, &app)
}

#[tauri::command]
pub fn player_set_volume(volume: f32, app: AppHandle, state: State<'_, AppState>) -> AppSnapshot {
    state.set_volume(volume, &app)
}

#[tauri::command]
pub fn player_set_play_mode(
    play_mode: PlayMode,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_play_mode(play_mode, &app)
}

#[tauri::command]
pub fn player_set_quality(
    quality: QualityLevel,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_quality(quality, &app)
}

#[tauri::command]
pub fn player_play_track(
    track_id: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.play_track_by_id(&track_id, &app)
}

/// 将指定曲目列表设为当前播放队列并从 `start_index` 起播（歌单/专辑/歌手/搜索/漫游通用）
#[tauri::command]
pub fn player_play_queue(
    tracks: Vec<TrackSummary>,
    start_index: usize,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.play_queue_tracks(tracks, start_index, &app)
}

#[tauri::command]
pub fn player_play_next(
    track: TrackSummary,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.insert_next_in_queue(track, &app)
}

#[tauri::command]
pub async fn player_toggle_like(
    track_id: Option<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, String> {
    Ok(state.toggle_like(track_id, &app).await)
}

#[tauri::command]
pub async fn player_toggle_like_track(
    track: TrackSummary,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, String> {
    Ok(state.toggle_like_track_summary(track, &app).await)
}

/// 标记当前播放歌曲为“不喜欢”（写入永久屏蔽清单 + -10.0 负反馈 + 平滑淡出切下一首 + 5秒可撤销 Toast）
#[tauri::command]
pub fn player_dislike_current(app: AppHandle, state: State<'_, AppState>) -> AppSnapshot {
    state.dislike_current_track(&app)
}

#[tauri::command]
pub fn radio_undislike_track(
    song_mid: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, String> {
    state.undislike_track(&song_mid, &app)
}

#[tauri::command]
pub fn radio_list_disliked(storage: State<'_, StorageDb>) -> Result<Vec<DislikedTrackRecord>, String> {
    storage.list_disliked_tracks()
}

#[tauri::command]
pub fn radio_reset_feedback(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, String> {
    state.reset_radio_feedback(&app)
}

#[tauri::command]
pub fn app_set_roam_discovery_mode(
    mode: RoamDiscoveryMode,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_roam_discovery_mode(mode, &app)
}

/* ==================== 音频设备与试音 ==================== */

#[tauri::command]
pub fn audio_list_devices(state: State<'_, AppState>) -> Vec<AudioDeviceInfo> {
    state.list_output_devices()
}

#[tauri::command]
pub fn audio_get_pipeline_info(state: State<'_, AppState>) -> AudioPipelineInfo {
    state.pipeline_info()
}

#[tauri::command]
pub fn audio_set_output_config(
    config: AudioOutputConfig,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_output_config(config, &app)
}

#[tauri::command]
pub fn audio_set_loudness_config(
    config: LoudnessNormConfig,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_loudness_config(config, &app)
}

#[tauri::command]
pub fn audio_set_track_fade_config(
    config: TrackFadeConfig,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_track_fade_config(config, &app)
}

#[tauri::command]
pub fn app_set_show_chorus_marker(
    enabled: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_show_chorus_marker(enabled, &app)
}

#[tauri::command]
pub fn audio_play_test_tone(app: AppHandle, state: State<'_, AppState>) -> AppSnapshot {
    state.play_builtin_test_tone(&app)
}

#[tauri::command]
pub fn audio_reset_engine(app: AppHandle, state: State<'_, AppState>) -> AppSnapshot {
    state.reset_audio_engine(&app)
}

/* ==================== 本地曲库导入（按钮 + 原生拖拽）与缓存管理 ==================== */

#[tauri::command]
pub fn local_get_tracks(state: State<'_, AppState>) -> Vec<TrackSummary> {
    state.local_tracks()
}

#[tauri::command]
pub fn local_remove_track(
    path: String,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.remove_local_track_by_path(&path, &app)
}

#[tauri::command]
pub async fn local_import_files(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<LocalImportResult, String> {
    let picked = tauri::async_runtime::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("选择音频文件")
            .add_filter(
                "音频文件",
                &["flac", "mp3", "wav", "m4a", "aac", "ogg", "alac", "aiff"],
            )
            .pick_files()
    })
    .await
    .map_err(|e| format!("打开文件对话框失败: {e}"))?;

    let Some(paths) = picked else {
        return Ok(LocalImportResult {
            snapshot: state.snapshot(),
            imported_count: 0,
            skipped_encrypted_count: 0,
            message: String::new(),
        });
    };

    import_paths_internal(paths, &app, state.inner()).await
}

#[tauri::command]
pub async fn local_import_folder(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<LocalImportResult, String> {
    let picked = tauri::async_runtime::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("选择本地音乐文件夹")
            .pick_folder()
    })
    .await
    .map_err(|e| format!("打开文件夹对话框失败: {e}"))?;

    let Some(folder) = picked else {
        return Ok(LocalImportResult {
            snapshot: state.snapshot(),
            imported_count: 0,
            skipped_encrypted_count: 0,
            message: String::new(),
        });
    };

    import_paths_internal(vec![folder], &app, state.inner()).await
}

/// 供 Tauri v2 原生拖放（`onDragDropEvent`）提交本地文件与文件夹路径
#[tauri::command]
pub async fn local_import_paths(
    paths: Vec<String>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<LocalImportResult, String> {
    let path_bufs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    import_paths_internal(path_bufs, &app, state.inner()).await
}

async fn import_paths_internal(
    paths: Vec<PathBuf>,
    app: &AppHandle,
    state: &AppState,
) -> Result<LocalImportResult, String> {
    let (parsed, skipped_encrypted_count, skipped_exts) =
        tauri::async_runtime::spawn_blocking(move || {
            let scan = scan_import_paths(&paths);
            let parsed = scan
                .supported_files
                .into_iter()
                .filter_map(|p| parse_local_track(&p).ok())
                .collect::<Vec<_>>();
            (parsed, scan.skipped_encrypted_count, scan.skipped_encrypted_exts)
        })
        .await
        .map_err(|e| format!("扫描并解析本地音频失败: {e}"))?;

    let (snapshot, imported_count) = state.add_local_tracks(parsed, app);

    let message = if skipped_encrypted_count > 0 {
        let sample_ext = skipped_exts
            .first()
            .map(String::as_str)
            .unwrap_or(".mflac");
        format!(
            "已导入 {imported_count} 首本地音频；已跳过 {skipped_encrypted_count} 个专有加密格式文件（如 {sample_ext}），本项目遵循官方正版边界不破解加密文件，您可直接在在线曲库通过个人绿钻账号收听并边听边存"
        )
    } else if imported_count > 0 {
        format!("已导入 {imported_count} 首本地音频")
    } else {
        "未发现新的可导入开放格式音频文件".to_string()
    };

    Ok(LocalImportResult {
        snapshot,
        imported_count,
        skipped_encrypted_count,
        message,
    })
}

#[tauri::command]
pub fn cache_get_stats(storage: State<'_, StorageDb>) -> Result<CacheStats, String> {
    storage.get_cache_stats()
}

#[tauri::command]
pub fn cache_list_audio(storage: State<'_, StorageDb>) -> Result<Vec<CachedAudioEntryView>, String> {
    storage.list_cached_audio_entries()
}

#[tauri::command]
pub fn cache_set_limit_mb(
    limit_mb: u64,
    storage: State<'_, StorageDb>,
) -> Result<CacheStats, String> {
    storage.set_cache_limit_mb(limit_mb)?;
    storage.get_cache_stats()
}

#[tauri::command]
pub fn cache_clear(
    kind: Option<String>,
    storage: State<'_, StorageDb>,
    dl_mgr: State<'_, StreamDownloadManager>,
) -> Result<CacheStats, String> {
    if kind.is_none() || kind.as_deref() == Some("audio") {
        dl_mgr.cancel_active();
    }
    storage.clear_cache(kind.as_deref())
}

/* ==================== 合规本地下载管理 ==================== */

#[tauri::command]
pub fn download_start(
    track: TrackSummary,
    quality: Option<QualityLevel>,
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
    storage: State<'_, StorageDb>,
    download_mgr: State<'_, DownloadManager>,
) -> Result<bool, String> {
    let target_quality = quality.unwrap_or_else(|| state.current_quality());
    download_mgr.enqueue_download(
        app,
        state.inner().clone(),
        api_client.inner().clone(),
        storage.inner().clone(),
        track,
        target_quality,
    )
}

#[tauri::command]
pub fn download_list(
    storage: State<'_, StorageDb>,
    download_mgr: State<'_, DownloadManager>,
) -> Result<DownloadedListPayload, String> {
    let tracks = storage.list_downloaded_tracks(true)?;
    Ok(DownloadedListPayload {
        tracks,
        active_song_mids: download_mgr.active_song_mids(),
        downloads_dir: storage.downloads_dir().to_string_lossy().to_string(),
    })
}

#[tauri::command]
pub fn download_delete(
    song_mid: String,
    delete_file: bool,
    app: AppHandle,
    state: State<'_, AppState>,
    storage: State<'_, StorageDb>,
) -> Result<AppSnapshot, String> {
    storage.delete_downloaded_track(&song_mid, delete_file)?;
    state.refresh_downloaded_mids(&app);
    Ok(state.snapshot())
}

#[tauri::command]
pub fn download_open_folder(
    file_path: Option<String>,
    storage: State<'_, StorageDb>,
) -> Result<(), String> {
    if let Some(fp) = file_path.filter(|s| !s.trim().is_empty()) {
        let p = PathBuf::from(fp);
        reveal_in_file_manager(&p, true)
    } else {
        reveal_in_file_manager(storage.downloads_dir(), false)
    }
}

/* ==================== 在线推荐 / 搜索 / 个人曲库 / 详情 ==================== */

#[tauri::command]
pub async fn online_get_home_recommend(
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<HomeRecommendData, String> {
    let mut cred = state.current_credential();
    if let Some(ref c) = cred {
        if c.is_near_expiry() && c.can_refresh() {
            if let Ok(refreshed) = state
                .refresh_credential_serialized(api_client.inner(), false)
                .await
            {
                cred = Some(refreshed);
            }
        }
    }
    let liked = state.liked_song_mids_set();
    let exclude_roam = state.recent_roam_mids_set();
    let feedback = state.load_roam_feedback_profile();
    let discovery_mode = state.roam_discovery_mode();
    let avoid_artists = state.recent_negative_artists_set();
    let familiar_pool = if discovery_mode == RoamDiscoveryMode::Balanced {
        state.sample_familiar_tracks(12)
    } else {
        Vec::new()
    };
    let seed_ids = state.sample_seed_song_ids(8);
    let recent_play_seeds = state.sample_recent_play_seed_ids(8);
    let used_seeds = state.used_seed_ids_set();

    let roam_ctx = RoamFetchContext {
        liked_mids: &liked,
        exclude_mids: &exclude_roam,
        feedback: &feedback,
        discovery_mode,
        avoid_artists: &avoid_artists,
        familiar_pool: &familiar_pool,
        fallback_seed_ids: &seed_ids,
        recent_play_seed_ids: &recent_play_seeds,
        used_seed_ids: &used_seeds,
    };

    Ok(fetch_home_recommendations(api_client.inner(), cred.as_ref(), &roam_ctx).await)
}

#[tauri::command]
pub async fn online_start_roam(
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<AppSnapshot, String> {
    radio_play_station_internal(
        PERSONAL_ROAM_RADIO_ID,
        PERSONAL_ROAM_RADIO_NAME.to_string(),
        &app,
        state.inner(),
        api_client.inner(),
    )
    .await
}

#[tauri::command]
pub async fn radio_get_directory(
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<RadioDirectoryData, String> {
    let cred = state.current_credential();
    let liked = state.liked_song_mids_set();
    let exclude = state.recent_roam_mids_set();
    let feedback = state.load_roam_feedback_profile();
    let discovery_mode = state.roam_discovery_mode();
    let avoid_artists = state.recent_negative_artists_set();
    let familiar_pool = if discovery_mode == RoamDiscoveryMode::Balanced {
        state.sample_familiar_tracks(12)
    } else {
        Vec::new()
    };
    let seed_ids = state.sample_seed_song_ids(8);
    let recent_play_seeds = state.sample_recent_play_seed_ids(8);
    let used_seeds = state.used_seed_ids_set();

    let roam_ctx = RoamFetchContext {
        liked_mids: &liked,
        exclude_mids: &exclude,
        feedback: &feedback,
        discovery_mode,
        avoid_artists: &avoid_artists,
        familiar_pool: &familiar_pool,
        fallback_seed_ids: &seed_ids,
        recent_play_seed_ids: &recent_play_seeds,
        used_seed_ids: &used_seeds,
    };

    Ok(fetch_radio_directory(api_client.inner(), cred.as_ref(), &roam_ctx).await)
}

#[tauri::command]
pub async fn radio_play_station(
    radio_id: u64,
    radio_name: String,
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<AppSnapshot, String> {
    radio_play_station_internal(radio_id, radio_name, &app, state.inner(), api_client.inner()).await
}

/// 以首页/电台页已经展示给用户的曲目批次直接开启无限漫游（所见即所得，避免丢弃当前卡片歌曲重拉另一批）
#[tauri::command]
pub fn radio_play_batch(
    radio_id: u64,
    radio_name: String,
    tracks: Vec<TrackSummary>,
    start_index: Option<usize>,
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<AppSnapshot, String> {
    if tracks.is_empty() {
        return Err("当前漫游批次为空，请刷新重试".to_string());
    }
    let idx = start_index.unwrap_or(0).min(tracks.len() - 1);
    let first_title = tracks[idx].title.clone();
    let snapshot = state.play_radio_queue_at(radio_id, radio_name.clone(), tracks, idx, &app);
    state.emit_toast(&app, "info", format!("已开启「{radio_name}」· 《{first_title}》"));
    Ok(snapshot)
}

#[tauri::command]
pub async fn radio_refresh_roam(
    exclude_mids: Option<Vec<String>>,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<Vec<TrackSummary>, String> {
    if let Some(mids) = exclude_mids {
        state.record_roam_mids(mids);
    }
    let mut cred = state.current_credential();
    let liked = state.liked_song_mids_set();
    let exclude = state.recent_roam_mids_set();
    let feedback = state.load_roam_feedback_profile();
    let discovery_mode = state.roam_discovery_mode();
    let avoid_artists = state.recent_negative_artists_set();
    let familiar_pool = if discovery_mode == RoamDiscoveryMode::Balanced {
        state.sample_familiar_tracks(12)
    } else {
        Vec::new()
    };
    let seed_ids = state.sample_seed_song_ids(8);
    let recent_play_seeds = state.sample_recent_play_seed_ids(8);
    let used_seeds = state.used_seed_ids_set();

    let roam_ctx = RoamFetchContext {
        liked_mids: &liked,
        exclude_mids: &exclude,
        feedback: &feedback,
        discovery_mode,
        avoid_artists: &avoid_artists,
        familiar_pool: &familiar_pool,
        fallback_seed_ids: &seed_ids,
        recent_play_seed_ids: &recent_play_seeds,
        used_seed_ids: &used_seeds,
    };

    let first = fetch_radio_tracks(
        api_client.inner(),
        cred.as_ref(),
        PERSONAL_ROAM_RADIO_ID,
        PERSONAL_ROAM_RADIO_NAME,
        &roam_ctx,
        false,
        16,
    )
    .await;

    let (tracks, consumed_seeds) = match first {
        Ok(res) if res.auth_expired => {
            if let Ok(refreshed) = state
                .refresh_credential_serialized(api_client.inner(), true)
                .await
            {
                cred = Some(refreshed);
                fetch_roam_tracks(api_client.inner(), cred.as_ref(), &roam_ctx, false).await?
            } else {
                return Err("账号登录态已过期，请刷新登录态或重新扫码".to_string());
            }
        }
        Ok(res) if !res.tracks.is_empty() => (res.tracks, res.consumed_seed_ids),
        Ok(_) => return Err("暂时没有更多新的漫游曲目，请稍后重试".to_string()),
        Err(err) => return Err(err),
    };

    state.record_used_seed_ids(&consumed_seeds);
    state.record_roam_tracks(&tracks);
    Ok(tracks)
}

async fn radio_play_station_internal(
    radio_id: u64,
    radio_name: String,
    app: &AppHandle,
    state: &AppState,
    api_client: &QqMusicClient,
) -> Result<AppSnapshot, String> {
    let mut cred = state.current_credential();
    if let Some(ref c) = cred {
        if c.is_near_expiry() && c.can_refresh() {
            if let Ok(refreshed) = state.refresh_credential_serialized(api_client, false).await {
                cred = Some(refreshed);
            }
        }
    }

    let liked = state.liked_song_mids_set();
    let exclude = state.recent_roam_mids_set();
    let feedback = state.load_roam_feedback_profile();
    let discovery_mode = state.roam_discovery_mode();
    let avoid_artists = state.recent_negative_artists_set();
    let familiar_pool = if discovery_mode == RoamDiscoveryMode::Balanced {
        state.sample_familiar_tracks(12)
    } else {
        Vec::new()
    };
    let seed_ids = state.sample_seed_song_ids(8);
    let recent_play_seeds = state.sample_recent_play_seed_ids(8);
    let used_seeds = state.used_seed_ids_set();

    let roam_ctx = RoamFetchContext {
        liked_mids: &liked,
        exclude_mids: &exclude,
        feedback: &feedback,
        discovery_mode,
        avoid_artists: &avoid_artists,
        familiar_pool: &familiar_pool,
        fallback_seed_ids: &seed_ids,
        recent_play_seed_ids: &recent_play_seeds,
        used_seed_ids: &used_seeds,
    };

    let first = fetch_radio_tracks(
        api_client,
        cred.as_ref(),
        radio_id,
        &radio_name,
        &roam_ctx,
        false,
        16,
    )
    .await;

    let (tracks, consumed_seeds) = match first {
        Ok(res) if res.auth_expired => {
            if let Ok(refreshed) = state.refresh_credential_serialized(api_client, true).await {
                let retry = fetch_radio_tracks(
                    api_client,
                    Some(&refreshed),
                    radio_id,
                    &radio_name,
                    &roam_ctx,
                    false,
                    16,
                )
                .await?;
                (retry.tracks, retry.consumed_seed_ids)
            } else {
                return Err("账号登录态已过期，请刷新登录态后重试".to_string());
            }
        }
        Ok(res) => (res.tracks, res.consumed_seed_ids),
        Err(err) => return Err(err),
    };

    if tracks.is_empty() {
        return Err(format!("暂未获取到「{radio_name}」的推荐曲目，请稍后重试"));
    }

    state.record_used_seed_ids(&consumed_seeds);
    let first_title = tracks[0].title.clone();
    let snapshot = state.play_radio_queue(radio_id, radio_name.clone(), tracks, app);
    state.emit_toast(app, "info", format!("已开启「{radio_name}」· 《{first_title}》"));
    Ok(snapshot)
}

#[tauri::command]
pub async fn online_search(
    query: String,
    kind: SearchKind,
    page: u32,
    page_size: u32,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
    storage: State<'_, StorageDb>,
) -> Result<SearchPageResult, String> {
    if page <= 1 && !query.trim().is_empty() {
        let _ = storage.push_search_history(&query);
    }
    let cred = state.current_credential();
    let liked = state.liked_song_mids_set();
    search_desktop(
        api_client.inner(),
        cred.as_ref(),
        &query,
        kind,
        page,
        page_size,
        &liked,
    )
    .await
}

#[tauri::command]
pub async fn online_get_search_meta(
    api_client: State<'_, QqMusicClient>,
    storage: State<'_, StorageDb>,
) -> Result<SearchMetaPayload, String> {
    let history = storage.load_search_history().unwrap_or_default();
    let hot_keys = fetch_hot_search_keys(api_client.inner()).await;
    Ok(SearchMetaPayload { hot_keys, history })
}

#[tauri::command]
pub fn online_clear_search_history(storage: State<'_, StorageDb>) -> Result<(), String> {
    storage.clear_search_history()
}

#[tauri::command]
pub async fn online_sync_user_library(
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<AppSnapshot, String> {
    sync_user_library_internal(&app, state.inner(), api_client.inner()).await
}

pub async fn sync_user_library_internal(
    app: &AppHandle,
    state: &AppState,
    api_client: &QqMusicClient,
) -> Result<AppSnapshot, String> {
    let Some(cred) = state.current_credential() else {
        return Ok(state.snapshot());
    };
    let lib = fetch_user_library(api_client, &cred).await?;
    let snapshot = state.apply_user_library(lib, app);
    spawn_playlist_membership_indexer(state.clone(), api_client.clone());
    Ok(snapshot)
}

/// 后台礼貌式索引当前账号所有自建歌单的曲目归属（跳过与 SQLite 缓存曲目数一致的歌单，控制请求间隔）
fn spawn_playlist_membership_indexer(state: AppState, api_client: QqMusicClient) {
    if !state.try_begin_membership_indexing() {
        return;
    }

    tauri::async_runtime::spawn(async move {
        struct Guard(AppState);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.end_membership_indexing();
            }
        }
        let _guard = Guard(state.clone());

        let targets = state.created_playlists_for_indexing();
        let liked = state.liked_song_mids_set();
        for (playlist_id, dir_id, expected_count) in targets {
            if state.is_quitting() {
                break;
            }
            let Some(cred) = state.current_credential() else {
                break;
            };
            if state.playlist_membership_count(dir_id) == Some(expected_count) {
                continue;
            }
            let Ok(disstid) = playlist_id.trim().parse::<u64>() else {
                continue;
            };
            if let Ok(detail) =
                fetch_playlist_detail(&api_client, Some(&cred), disstid, &liked).await
            {
                let mids: HashSet<String> = detail
                    .tracks
                    .into_iter()
                    .filter_map(|t| t.song_mid)
                    .filter(|m| !m.trim().is_empty())
                    .collect();
                state.set_playlist_membership(dir_id, mids);
            }
            tokio::time::sleep(Duration::from_millis(160)).await;
        }
    });
}

#[tauri::command]
pub fn online_get_favorites(state: State<'_, AppState>) -> Vec<TrackSummary> {
    state.favorites_tracks()
}

#[tauri::command]
pub fn library_get_recent_plays(storage: State<'_, StorageDb>) -> Vec<TrackSummary> {
    storage.load_recent_plays(100).unwrap_or_default()
}

#[tauri::command]
pub async fn online_get_playlist_detail(
    playlist_id: String,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<PlaylistDetailData, String> {
    if playlist_id == "pl-local-all" {
        let local = state.local_tracks();
        return Ok(PlaylistDetailData {
            id: playlist_id,
            title: "本地精选".to_string(),
            description: "已导入的本地无损与高品质曲目合集".to_string(),
            creator: "本地曲库".to_string(),
            cover_url: None,
            total_count: local.len(),
            tracks: local,
        });
    }

    let disstid = playlist_id
        .trim()
        .parse::<u64>()
        .map_err(|_| "无效的歌单编号".to_string())?;
    let cred = state.current_credential();
    let liked = state.liked_song_mids_set();
    let detail = fetch_playlist_detail(api_client.inner(), cred.as_ref(), disstid, &liked).await?;

    if let Some(dir_id) = state.owned_playlist_dir_id(&playlist_id) {
        let mids: HashSet<String> = detail
            .tracks
            .iter()
            .filter_map(|t| t.song_mid.clone())
            .filter(|m| !m.trim().is_empty())
            .collect();
        state.set_playlist_membership(dir_id, mids);
    }

    Ok(detail)
}

#[tauri::command]
pub async fn online_get_album_detail(
    album_mid: String,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<AlbumDetailData, String> {
    let cred = state.current_credential();
    let liked = state.liked_song_mids_set();
    fetch_album_detail(api_client.inner(), cred.as_ref(), &album_mid, &liked).await
}

#[tauri::command]
pub async fn online_get_singer_detail(
    singer_mid: String,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<SingerDetailData, String> {
    let cred = state.current_credential();
    let liked = state.liked_song_mids_set();
    fetch_singer_detail(api_client.inner(), cred.as_ref(), &singer_mid, &liked).await
}

/* ==================== 官方歌单写操作（新建 / 添加歌曲 / 移除歌曲） ==================== */

#[tauri::command]
pub async fn online_playlist_create(
    name: String,
    initial_track: Option<TrackSummary>,
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<CreatePlaylistCommandResult, String> {
    let Some(cred) = state.current_credential() else {
        return Err("请先扫码登录个人 QQ 音乐账号后再新建歌单".to_string());
    };

    let created = playlist_create(api_client.inner(), &cred, &name).await?;
    let mut snapshot = sync_user_library_internal(&app, state.inner(), api_client.inner())
        .await
        .unwrap_or_else(|_| state.snapshot());

    // 若新建歌单同时指定了初始歌曲（如“+ 新建歌单并添加”），立刻把歌曲写入该歌单
    let resolved_dir_id = created.dir_id.or_else(|| {
        snapshot
            .playlists
            .iter()
            .find(|p| !p.is_collected && p.name == created.name)
            .and_then(|p| p.dir_id)
    });

    if let (Some(dir_id), Some(track)) = (resolved_dir_id, initial_track) {
        if let Ok(identity) = resolve_track_identity(api_client.inner(), Some(&cred), &track).await
        {
            if playlist_add_songs(api_client.inner(), &cred, dir_id, &[identity])
                .await
                .is_ok()
            {
                if let Some(ref mid) = track.song_mid {
                    state.mark_song_in_playlist(dir_id, mid, true);
                }
                snapshot = sync_user_library_internal(&app, state.inner(), api_client.inner())
                    .await
                    .unwrap_or(snapshot);
                state.emit_toast(
                    &app,
                    "success",
                    format!("已新建歌单「{}」并添加《{}》", created.name, track.title),
                );
            } else {
                state.emit_toast(&app, "success", format!("已新建歌单「{}」", created.name));
            }
        } else {
            state.emit_toast(&app, "success", format!("已新建歌单「{}」", created.name));
        }
    } else {
        if let Some(dir_id) = resolved_dir_id {
            state.set_playlist_membership(dir_id, HashSet::new());
        }
        state.emit_toast(&app, "success", format!("已新建歌单「{}」", created.name));
    }

    Ok(CreatePlaylistCommandResult {
        snapshot,
        dir_id: resolved_dir_id,
        playlist_id: created.playlist_id,
        name: created.name,
    })
}

#[tauri::command]
pub async fn online_playlist_add_song(
    dir_id: i64,
    playlist_name: String,
    track: TrackSummary,
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<AppSnapshot, String> {
    modify_owned_playlist_song(
        dir_id,
        &playlist_name,
        &track,
        true,
        &app,
        state.inner(),
        api_client.inner(),
    )
    .await
}

#[tauri::command]
pub async fn online_playlist_remove_song(
    dir_id: i64,
    playlist_name: String,
    track: TrackSummary,
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<AppSnapshot, String> {
    modify_owned_playlist_song(
        dir_id,
        &playlist_name,
        &track,
        false,
        &app,
        state.inner(),
        api_client.inner(),
    )
    .await
}

async fn modify_owned_playlist_song(
    dir_id: i64,
    playlist_name: &str,
    track: &TrackSummary,
    is_add: bool,
    app: &AppHandle,
    state: &AppState,
    api_client: &QqMusicClient,
) -> Result<AppSnapshot, String> {
    let Some(mut cred) = state.current_credential() else {
        return Err("请先扫码登录个人 QQ 音乐账号".to_string());
    };

    let song_mid = track
        .song_mid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let lock_key = format!(
        "pl:{dir_id}:{}",
        song_mid
            .map(ToString::to_string)
            .unwrap_or_else(|| track.id.clone())
    );
    let Some(_write_guard) = state.try_acquire_write_lock(lock_key) else {
        return Ok(state.snapshot());
    };

    let mut identity = resolve_track_identity(api_client, Some(&cred), track).await?;
    let mut write_res = if is_add {
        playlist_add_songs(api_client, &cred, dir_id, &[identity]).await
    } else {
        playlist_remove_songs(api_client, &cred, dir_id, &[identity]).await
    };

    // 凭证过期自动续期一次重试
    if let Err(ref err) = write_res {
        if err.auth_expired && cred.can_refresh() {
            if let Ok(refreshed) = state.refresh_credential_serialized(api_client, true).await {
                cred = refreshed;
                write_res = if is_add {
                    playlist_add_songs(api_client, &cred, dir_id, &[identity]).await
                } else {
                    playlist_remove_songs(api_client, &cred, dir_id, &[identity]).await
                };
            }
        }
    }

    // 若仍报 code=2001 且此前未查过 CgiGetTrackInfo，补查真实 songId/songType 后再试一次
    if let Err(ref err) = write_res {
        if err.code == Some(2001) && !identity.resolved_via_track_info {
            if let Some(mid) = song_mid {
                if let Ok(fresh_id) =
                    fetch_track_identity_by_mid(api_client, Some(&cred), mid).await
                {
                    if fresh_id.song_id != identity.song_id
                        || fresh_id.song_type != identity.song_type
                    {
                        identity = fresh_id;
                        write_res = if is_add {
                            playlist_add_songs(api_client, &cred, dir_id, &[identity]).await
                        } else {
                            playlist_remove_songs(api_client, &cred, dir_id, &[identity]).await
                        };
                    }
                }
            }
        }
    }

    match write_res {
        Ok(()) => {
            if let Some(mid) = song_mid {
                state.mark_song_in_playlist(dir_id, mid, is_add);
            }
            let snapshot = sync_user_library_internal(app, state, api_client)
                .await
                .unwrap_or_else(|_| state.snapshot());
            if is_add {
                state.emit_toast(app, "success", format!("已添加到「{playlist_name}」"));
            } else {
                state.emit_toast(app, "info", format!("已从「{playlist_name}」移除"));
            }
            Ok(snapshot)
        }
        Err(write_err) => {
            // 重试后仍失败：回读云端真实歌单状态核对，绝不误报、绝不假删
            if let Some(playlist_id) = state.owned_playlist_id_by_dir_id(dir_id) {
                if let Ok(disstid) = playlist_id.trim().parse::<u64>() {
                    if let Ok((cloud_present, detail)) = verify_track_in_cloud_playlist(
                        api_client,
                        &cred,
                        disstid,
                        song_mid,
                        identity.song_id,
                    )
                    .await
                    {
                        let cloud_mids: HashSet<String> = detail
                            .tracks
                            .iter()
                            .filter_map(|t| t.song_mid.clone())
                            .filter(|m| !m.trim().is_empty())
                            .collect();
                        state.set_playlist_membership(dir_id, cloud_mids);

                        if cloud_present == is_add {
                            eprintln!(
                                "[api/library] playlist dirId={dir_id} verified against cloud: already present={cloud_present}, suppressed false error ({})",
                                write_err.message
                            );
                            let snapshot = sync_user_library_internal(app, state, api_client)
                                .await
                                .unwrap_or_else(|_| state.snapshot());
                            return Ok(snapshot);
                        }
                    }
                }
            }

            Err(write_err.message)
        }
    }
}

/// 查询指定 `song_mid` 当前归属的自建歌单 `dir_id` 列表（毫秒级读取内存/SQLite 索引，必要时顺带触发补全索引）
#[tauri::command]
pub fn playlist_get_membership(
    song_mid: String,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Vec<i64> {
    let needs_index = state
        .created_playlists_for_indexing()
        .iter()
        .any(|(_, dir_id, count)| state.playlist_membership_count(*dir_id) != Some(*count));
    if needs_index && state.current_credential().is_some() {
        spawn_playlist_membership_indexer(state.inner().clone(), api_client.inner().clone());
    }
    state.playlist_memberships_for_song(&song_mid)
}

/* ==================== Step 5：QRC 逐字歌词命令与显示偏好 ==================== */

/// 获取当前播放曲目的已解密 QRC/LRC 歌词文档（WebView 重建时直接返回内存缓存，未加载时异步触发预取）
#[tauri::command]
pub fn lyric_get_current(app: AppHandle, state: State<'_, AppState>) -> Option<LyricDocument> {
    let existing = state.current_lyric();
    if existing.is_none() {
        state.ensure_current_track_lyric_loaded(&app);
    }
    existing
}

#[tauri::command]
pub fn app_set_lyric_prefs(
    show_trans: bool,
    show_roma: bool,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_lyric_prefs(show_trans, show_roma, &app)
}

/// 热更新 Rust 网络代理配置（跟随系统 / 直连 / 自定义 HTTP 或 SOCKS5），无需重启即刻生效
#[tauri::command]
pub fn app_set_network_proxy(
    config: NetworkProxyConfig,
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
) -> Result<AppSnapshot, String> {
    let applied = api_client.apply_proxy_config(config)?;
    let snapshot = state.set_network_proxy(applied, &app);
    Ok(snapshot)
}

/// 启用或停用系统级全局媒体快捷键（关闭时立即注销全部 3 组热键，开启时逐条重新注册并回报占用状态）
#[tauri::command]
pub fn app_set_global_hotkeys_enabled(
    enabled: bool,
    app: AppHandle,
    state: State<'_, AppState>,
    hotkeys: State<'_, GlobalHotkeyManager>,
) -> AppSnapshot {
    let next_state = hotkeys.set_enabled(enabled);
    state.set_global_hotkeys_state(next_state, &app)
}

/// 一键重新注册全部系统级全局快捷键（关闭冲突软件如官方 QQ 音乐后无需重启即可抢回热键）
#[tauri::command]
pub fn app_reregister_global_hotkeys(
    app: AppHandle,
    state: State<'_, AppState>,
    hotkeys: State<'_, GlobalHotkeyManager>,
) -> AppSnapshot {
    let next_state = hotkeys.reregister();
    state.set_global_hotkeys_state(next_state, &app)
}

/// 自定义单条全局快捷键组合并实时重新注册
#[tauri::command]
pub fn app_set_global_hotkey_binding(
    action_id: String,
    accelerator: String,
    app: AppHandle,
    state: State<'_, AppState>,
    hotkeys: State<'_, GlobalHotkeyManager>,
) -> Result<AppSnapshot, String> {
    let next_state = hotkeys.update_binding(&action_id, &accelerator)?;
    Ok(state.set_global_hotkeys_state(next_state, &app))
}

/// 恢复默认全局快捷键组合（`Ctrl + Alt + F5` / `Ctrl + Alt + →` / `Ctrl + Alt + ←`）
#[tauri::command]
pub fn app_reset_global_hotkeys(
    app: AppHandle,
    state: State<'_, AppState>,
    hotkeys: State<'_, GlobalHotkeyManager>,
) -> AppSnapshot {
    let next_state = hotkeys.reset_defaults();
    state.set_global_hotkeys_state(next_state, &app)
}

async fn resolve_track_identity(
    api_client: &QqMusicClient,
    credential: Option<&crate::api::credential::Credential>,
    track: &TrackSummary,
) -> Result<ResolvedSongIdentity, String> {
    resolve_track_write_identity(
        api_client,
        credential,
        track.song_id,
        track.song_mid.as_deref(),
    )
    .await
}

/* ==================== 扫码登录与会话管理 ==================== */

#[tauri::command]
pub async fn auth_start_qr_login(
    login_type: LoginType,
    app: AppHandle,
    qr_mgr: State<'_, QrAuthManager>,
    api_client: State<'_, QqMusicClient>,
    storage: State<'_, StorageDb>,
) -> Result<QrSessionStartResult, String> {
    qr_mgr
        .start_qr_login(
            login_type,
            app,
            api_client.inner().clone(),
            storage.inner().clone(),
        )
        .await
}

#[tauri::command]
pub fn auth_cancel_qr_login(session_id: Option<String>, qr_mgr: State<'_, QrAuthManager>) {
    qr_mgr.cancel_active(session_id.as_deref());
}

#[tauri::command]
pub async fn auth_refresh_session(
    app: AppHandle,
    state: State<'_, AppState>,
    api_client: State<'_, QqMusicClient>,
    storage: State<'_, StorageDb>,
) -> Result<AppSnapshot, String> {
    let snap = refresh_or_validate_session(
        &app,
        state.inner(),
        api_client.inner(),
        storage.inner(),
        true,
    )
    .await?;
    let _ = sync_user_library_internal(&app, state.inner(), api_client.inner()).await;
    Ok(snap)
}

#[tauri::command]
pub fn auth_logout(
    app: AppHandle,
    state: State<'_, AppState>,
    qr_mgr: State<'_, QrAuthManager>,
) -> AppSnapshot {
    qr_mgr.cancel_active(None);
    state.clear_authenticated(None, &app)
}

pub async fn refresh_or_validate_session(
    app: &AppHandle,
    state: &AppState,
    api_client: &QqMusicClient,
    storage: &StorageDb,
    force_refresh: bool,
) -> Result<AppSnapshot, String> {
    let Some(mut cred) = state.current_credential() else {
        return Err("当前未登录任何账号".to_string());
    };

    state.set_auth_validating(true, app);

    if (force_refresh || cred.is_near_expiry()) && cred.can_refresh() {
        if let Ok(refreshed) = state
            .refresh_credential_serialized(api_client, force_refresh)
            .await
        {
            cred = refreshed;
        }
    }

    let profile_res = api_client
        .fetch_user_profile(&cred, Some(storage.covers_cache_dir()))
        .await;

    let final_profile = match profile_res {
        Ok(info) => Ok((cred, info)),
        Err(first_err) => {
            if !force_refresh && cred.can_refresh() {
                match state.refresh_credential_serialized(api_client, true).await {
                    Ok(refreshed) => match api_client
                        .fetch_user_profile(&refreshed, Some(storage.covers_cache_dir()))
                        .await
                    {
                        Ok(info) => Ok((refreshed, info)),
                        Err(e) => Err(e),
                    },
                    Err(_) => Err(first_err),
                }
            } else {
                Err(first_err)
            }
        }
    };

    match final_profile {
        Ok((mut valid_cred, info)) => {
            if valid_cred.encrypt_uin.is_empty() {
                if let Some(euin) = info.encrypt_uin {
                    valid_cred.encrypt_uin = euin;
                }
            }
            let record = StoredCredentialRecord {
                credential: valid_cred,
                nick: info.nick,
                avatar_url: info.avatar_url,
                avatar_data_url: info.avatar_data_url,
                vip_level: info.vip_level,
                is_green_vip: info.is_green_vip,
                vip_label: info.vip_label,
            };
            let _ = storage.save_credential(&record);
            Ok(state.set_authenticated(record, app))
        }
        Err(err) => {
            if err.contains("过期") || err.contains("失效") || err.contains("鉴权失败") {
                state.clear_authenticated(Some("登录态已过期，请重新扫码登录".to_string()), app);
            } else {
                state.set_auth_validating(false, app);
            }
            Err(err)
        }
    }
}

/* ==================== 应用与窗口生命周期命令 ==================== */

#[tauri::command]
pub fn app_set_theme(theme: ThemeMode, app: AppHandle, state: State<'_, AppState>) -> AppSnapshot {
    state.set_theme(theme, &app)
}

#[tauri::command]
pub fn app_set_active_route(
    route: UiRoute,
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppSnapshot {
    state.set_active_route(route, &app)
}

#[tauri::command]
pub fn window_minimize(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<(), String> {
    window.minimize().map_err(|e| e.to_string())?;
    let was_low = state.set_minimized_low_mem(true);
    if !was_low {
        win_memory::enter_low_memory_mode(&window);
    }
    Ok(())
}

#[tauri::command]
pub fn window_toggle_maximize(
    app: AppHandle,
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<bool, String> {
    let is_maximized = window.is_maximized().map_err(|e| e.to_string())?;
    if is_maximized {
        window.unmaximize().map_err(|e| e.to_string())?;
        state.set_is_maximized(false, &app);
        Ok(false)
    } else {
        window.maximize().map_err(|e| e.to_string())?;
        state.set_is_maximized(true, &app);
        Ok(true)
    }
}

#[tauri::command]
pub fn window_close_to_tray(app: AppHandle) -> Result<(), String> {
    window::destroy_main_window_to_tray(&app);
    Ok(())
}

#[tauri::command]
pub fn app_quit(app: AppHandle) {
    crate::perform_graceful_shutdown(&app);
}
