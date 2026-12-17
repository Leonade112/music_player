pub mod api;
pub mod audio;
pub mod commands;
pub mod core;
pub mod lyric;
pub mod media_controls;
pub mod platform;
pub mod storage;

use tauri::{AppHandle, Manager, RunEvent};

use crate::api::auth::QrAuthManager;
use crate::api::client::QqMusicClient;
use crate::api::cover::{handle_cover_protocol, COVER_SCHEME};
use crate::audio::engine::AudioEngineHandle;
use crate::core::state::AppState;
use crate::media_controls::MediaControlsHandle;
use crate::platform::hotkey::GlobalHotkeyManager;
use crate::storage::cache::{cleanup_orphan_audio_files, StreamDownloadManager};
use crate::storage::db::StorageDb;
use crate::storage::downloader::DownloadManager;

/// 统一优雅退出全链路（托盘“退出”与 `app_quit` 共用）：
/// 标记退出 -> 停止扫码/下载并清理临时缓冲 -> 释放音频输出引擎（含 WASAPI 独占句柄）
/// -> 清空并停止 SMTC 常驻线程 -> SQLite WAL 截断刷盘 -> 销毁主窗口并退出进程。
pub fn perform_graceful_shutdown(app: &AppHandle) {
    if let Some(qr_mgr) = app.try_state::<QrAuthManager>() {
        qr_mgr.cancel_active(None);
    }
    if let Some(dl_mgr) = app.try_state::<StreamDownloadManager>() {
        dl_mgr.cancel_active();
    }
    if let Some(storage) = app.try_state::<StorageDb>() {
        cleanup_orphan_audio_files(storage.inner());
    }

    let state = app.state::<AppState>();
    state.mark_quitting();

    if let Some(hotkeys) = app.try_state::<GlobalHotkeyManager>() {
        hotkeys.shutdown();
    }
    if let Some(mc) = app.try_state::<MediaControlsHandle>() {
        mc.shutdown();
    }
    if let Some(storage) = app.try_state::<StorageDb>() {
        storage.checkpoint_wal();
    }
    if let Some(main_win) = app.get_webview_window("main") {
        let _ = main_win.destroy();
    }

    app.exit(0);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default();

    // 单实例插件必须最先注册：后台常驻托盘时再次启动直接唤醒/重建现有实例的主窗口
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            platform::window::spawn_ensure_main_window(app.clone());
        }));
    }

    let app = builder
        .register_asynchronous_uri_scheme_protocol(COVER_SCHEME, handle_cover_protocol)
        .manage(AppState::new())
        .manage(QrAuthManager::new())
        .manage(StreamDownloadManager::new())
        .manage(DownloadManager::new())
        .setup(|app| {
            let storage = StorageDb::open_for_app(app.handle())
                .map_err(|e| std::io::Error::other(format!("init sqlite storage failed: {e}")))?;

            // 启动时清理上次异常退出遗留的未入库音频缓存半成品
            cleanup_orphan_audio_files(&storage);

            let (qimei, guid) = storage
                .get_or_create_device_identity()
                .map_err(|e| std::io::Error::other(format!("init device identity failed: {e}")))?;
            let prefs = storage.load_preferences().unwrap_or_default();
            let saved_audio_output = prefs.audio_output.clone();
            let saved_loudness_norm = prefs.loudness_norm;
            let saved_track_fade = prefs.track_fade;
            let saved_network_proxy = prefs.network_proxy.clone().unwrap_or_default();
            let saved_global_hotkeys_enabled = prefs.global_hotkeys_enabled.unwrap_or(true);
            let mut saved_global_hotkeys_bindings =
                prefs.global_hotkeys_bindings.clone().unwrap_or_default();
            if saved_global_hotkeys_bindings.migrate_legacy_defaults_if_needed() {
                let _ = storage.save_global_hotkeys_bindings(&saved_global_hotkeys_bindings);
            }
            let api_client = QqMusicClient::new(qimei, guid, saved_network_proxy)
                .map_err(|e| std::io::Error::other(format!("init api client failed: {e}")))?;

            let local_tracks = storage.load_valid_local_tracks(true).unwrap_or_default();
            let saved_cred = storage.load_credential().ok().flatten();
            let has_saved_cred = saved_cred.is_some();

            let state = app.state::<AppState>();
            state.attach_storage(storage.clone());
            state.hydrate_from_storage(prefs, local_tracks, saved_cred);

            let engine = AudioEngineHandle::start(app.handle().clone(), state.initial_volume());
            if let Some(audio_cfg) = saved_audio_output {
                engine.set_output_config(audio_cfg);
            }
            if let Some(loudness_cfg) = saved_loudness_norm {
                engine.set_loudness_config(loudness_cfg);
            }
            if let Some(fade_cfg) = saved_track_fade {
                engine.set_track_fade_config(fade_cfg);
            }
            state.attach_engine(engine);

            app.manage(storage.clone());
            app.manage(api_client.clone());

            let media_controls = MediaControlsHandle::start(app.handle().clone());
            app.manage(media_controls);

            let global_hotkeys = GlobalHotkeyManager::start(
                app.handle().clone(),
                saved_global_hotkeys_enabled,
                saved_global_hotkeys_bindings,
            );
            state.init_global_hotkeys_state(global_hotkeys.current_state());
            app.manage(global_hotkeys);

            platform::tray::setup_tray(app)?;
            platform::window::ensure_main_window(app.handle())?;

            // 若存在历史登录凭证，后台异步静默校验续期并同步个人“我喜欢”与歌单
            if has_saved_cred {
                let handle = app.handle().clone();
                let state_clone = state.inner().clone();
                tauri::async_runtime::spawn(async move {
                    if commands::refresh_or_validate_session(
                        &handle,
                        &state_clone,
                        &api_client,
                        &storage,
                        false,
                    )
                    .await
                    .is_ok()
                    {
                        let _ = commands::sync_user_library_internal(
                            &handle,
                            &state_clone,
                            &api_client,
                        )
                        .await;
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_app_snapshot,
            commands::player_toggle_play,
            commands::player_next,
            commands::player_prev,
            commands::player_seek,
            commands::player_set_volume,
            commands::player_set_play_mode,
            commands::player_set_quality,
            commands::player_play_track,
            commands::player_play_queue,
            commands::player_play_next,
            commands::player_toggle_like,
            commands::player_toggle_like_track,
            commands::player_dislike_current,
            commands::radio_undislike_track,
            commands::radio_list_disliked,
            commands::radio_reset_feedback,
            commands::app_set_roam_discovery_mode,
            commands::audio_list_devices,
            commands::audio_get_pipeline_info,
            commands::audio_set_output_config,
            commands::audio_set_loudness_config,
            commands::audio_set_track_fade_config,
            commands::app_set_show_chorus_marker,
            commands::audio_play_test_tone,
            commands::audio_reset_engine,
            commands::local_get_tracks,
            commands::local_remove_track,
            commands::local_import_files,
            commands::local_import_folder,
            commands::local_import_paths,
            commands::cache_get_stats,
            commands::cache_list_audio,
            commands::cache_set_limit_mb,
            commands::cache_clear,
            commands::download_start,
            commands::download_list,
            commands::download_delete,
            commands::download_open_folder,
            commands::online_get_home_recommend,
            commands::online_start_roam,
            commands::radio_get_directory,
            commands::radio_play_station,
            commands::radio_play_batch,
            commands::radio_refresh_roam,
            commands::online_search,
            commands::online_get_search_meta,
            commands::online_clear_search_history,
            commands::online_sync_user_library,
            commands::online_get_favorites,
            commands::library_get_recent_plays,
            commands::online_get_playlist_detail,
            commands::online_get_album_detail,
            commands::online_get_singer_detail,
            commands::online_playlist_create,
            commands::online_playlist_add_song,
            commands::online_playlist_remove_song,
            commands::playlist_get_membership,
            commands::lyric_get_current,
            commands::app_set_lyric_prefs,
            commands::app_set_network_proxy,
            commands::app_set_global_hotkeys_enabled,
            commands::app_reregister_global_hotkeys,
            commands::app_set_global_hotkey_binding,
            commands::app_reset_global_hotkeys,
            commands::auth_start_qr_login,
            commands::auth_cancel_qr_login,
            commands::auth_refresh_session,
            commands::auth_logout,
            commands::app_set_theme,
            commands::app_set_active_route,
            commands::window_minimize,
            commands::window_toggle_maximize,
            commands::window_close_to_tray,
            commands::app_quit,
        ])
        .build(tauri::generate_context!())
        .expect("error while building qqmusic-lite tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event {
            let state = app_handle.state::<AppState>();
            // 仅允许通过托盘“退出”或显式 app_quit 退出；销毁主 WebView 窗口后保持常驻后台
            if !state.is_quitting() && code.is_none() {
                api.prevent_exit();
            }
        }
    });
}
