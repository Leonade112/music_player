import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

import {
  EVENT_APP_TOAST,
  EVENT_AUTH_QR_STATUS,
  EVENT_DOWNLOAD_STATUS,
  EVENT_LYRIC_CHANGED,
  EVENT_PLAYBACK_TICK,
  EVENT_SPECTRUM_FRAME,
  EVENT_STATE_CHANGED,
  type AlbumDetailData,
  type AppSnapshot,
  type AudioDeviceInfo,
  type AudioOutputConfig,
  type AudioPipelineInfo,
  type CachedAudioEntryView,
  type CacheStats,
  type CreatePlaylistCommandResult,
  type DislikedTrackRecord,
  type DownloadedListPayload,
  type DownloadStatusEvent,
  type HomeRecommendData,
  type LocalImportResult,
  type LoginType,
  type LoudnessNormConfig,
  type LyricDocument,
  type NetworkProxyConfig,
  type PlaybackTickPayload,
  type PlaylistDetailData,
  type PlayMode,
  type QrSessionStartResult,
  type QrStatusEventPayload,
  type QualityLevel,
  type RadioDirectoryData,
  type RoamDiscoveryMode,
  type SearchKind,
  type SearchMetaPayload,
  type SearchPageResult,
  type SeekResult,
  type SingerDetailData,
  type SpectrumFramePayload,
  type ThemeMode,
  type ToastPayload,
  type TrackFadeConfig,
  type TrackSummary,
  type UiRoute,
} from "../types/protocol";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export const backendBridge = {
  getAppSnapshot: () => invoke<AppSnapshot>("get_app_snapshot"),

  playerTogglePlay: () => invoke<AppSnapshot>("player_toggle_play"),
  playerNext: () => invoke<AppSnapshot>("player_next"),
  playerPrev: () => invoke<AppSnapshot>("player_prev"),
  playerSeek: (positionMs: number) =>
    invoke<SeekResult>("player_seek", { positionMs: Math.max(0, Math.round(positionMs)) }),
  playerSetVolume: (volume: number) =>
    invoke<AppSnapshot>("player_set_volume", { volume: Math.min(1, Math.max(0, volume)) }),
  playerSetPlayMode: (playMode: PlayMode) =>
    invoke<AppSnapshot>("player_set_play_mode", { playMode }),
  playerSetQuality: (quality: QualityLevel) =>
    invoke<AppSnapshot>("player_set_quality", { quality }),
  playerPlayTrack: (trackId: string) =>
    invoke<AppSnapshot>("player_play_track", { trackId }),
  playerPlayQueue: (tracks: TrackSummary[], startIndex: number) =>
    invoke<AppSnapshot>("player_play_queue", { tracks, startIndex }),
  playerPlayNext: (track: TrackSummary) =>
    invoke<AppSnapshot>("player_play_next", { track }),
  playerToggleLike: (trackId?: string) =>
    invoke<AppSnapshot>("player_toggle_like", { trackId: trackId ?? null }),
  playerToggleLikeTrack: (track: TrackSummary) =>
    invoke<AppSnapshot>("player_toggle_like_track", { track }),
  playerDislikeCurrent: () => invoke<AppSnapshot>("player_dislike_current"),
  radioUndislikeTrack: (songMid: string) =>
    invoke<AppSnapshot>("radio_undislike_track", { songMid }),
  radioListDisliked: () => invoke<DislikedTrackRecord[]>("radio_list_disliked"),
  radioResetFeedback: () => invoke<AppSnapshot>("radio_reset_feedback"),
  appSetRoamDiscoveryMode: (mode: RoamDiscoveryMode) =>
    invoke<AppSnapshot>("app_set_roam_discovery_mode", { mode }),

  audioListDevices: () => invoke<AudioDeviceInfo[]>("audio_list_devices"),
  audioGetPipelineInfo: () => invoke<AudioPipelineInfo>("audio_get_pipeline_info"),
  audioSetOutputConfig: (config: AudioOutputConfig) =>
    invoke<AppSnapshot>("audio_set_output_config", { config }),
  audioSetLoudnessConfig: (config: LoudnessNormConfig) =>
    invoke<AppSnapshot>("audio_set_loudness_config", { config }),
  audioSetTrackFadeConfig: (config: TrackFadeConfig) =>
    invoke<AppSnapshot>("audio_set_track_fade_config", { config }),
  appSetShowChorusMarker: (enabled: boolean) =>
    invoke<AppSnapshot>("app_set_show_chorus_marker", { enabled }),
  audioPlayTestTone: () => invoke<AppSnapshot>("audio_play_test_tone"),
  audioResetEngine: () => invoke<AppSnapshot>("audio_reset_engine"),

  localGetTracks: () => invoke<TrackSummary[]>("local_get_tracks"),
  localRemoveTrack: (path: string) =>
    invoke<AppSnapshot>("local_remove_track", { path }),
  localImportFiles: () => invoke<LocalImportResult>("local_import_files"),
  localImportFolder: () => invoke<LocalImportResult>("local_import_folder"),
  localImportPaths: (paths: string[]) =>
    invoke<LocalImportResult>("local_import_paths", { paths }),

  cacheGetStats: () => invoke<CacheStats>("cache_get_stats"),
  cacheListAudio: () => invoke<CachedAudioEntryView[]>("cache_list_audio"),
  cacheSetLimitMb: (limitMb: number) =>
    invoke<CacheStats>("cache_set_limit_mb", { limitMb }),
  cacheClear: (kind?: "audio" | "cover" | null) =>
    invoke<CacheStats>("cache_clear", { kind: kind ?? null }),

  downloadStart: (track: TrackSummary, quality?: QualityLevel | null) =>
    invoke<boolean>("download_start", { track, quality: quality ?? null }),
  downloadList: () => invoke<DownloadedListPayload>("download_list"),
  downloadDelete: (songMid: string, deleteFile: boolean) =>
    invoke<AppSnapshot>("download_delete", { songMid, deleteFile }),
  downloadOpenFolder: (filePath?: string | null) =>
    invoke<void>("download_open_folder", { filePath: filePath ?? null }),

  onlineGetHomeRecommend: () => invoke<HomeRecommendData>("online_get_home_recommend"),
  onlineStartRoam: () => invoke<AppSnapshot>("online_start_roam"),
  radioGetDirectory: () => invoke<RadioDirectoryData>("radio_get_directory"),
  radioPlayStation: (radioId: number, radioName: string) =>
    invoke<AppSnapshot>("radio_play_station", { radioId, radioName }),
  radioPlayBatch: (
    radioId: number,
    radioName: string,
    tracks: TrackSummary[],
    startIndex = 0,
  ) =>
    invoke<AppSnapshot>("radio_play_batch", {
      radioId,
      radioName,
      tracks,
      startIndex,
    }),
  radioRefreshRoam: (excludeMids?: string[]) =>
    invoke<TrackSummary[]>("radio_refresh_roam", { excludeMids: excludeMids ?? null }),
  onlineSearch: (query: string, kind: SearchKind, page: number, pageSize = 30) =>
    invoke<SearchPageResult>("online_search", { query, kind, page, pageSize }),
  onlineGetSearchMeta: () => invoke<SearchMetaPayload>("online_get_search_meta"),
  onlineClearSearchHistory: () => invoke<void>("online_clear_search_history"),
  onlineSyncUserLibrary: () => invoke<AppSnapshot>("online_sync_user_library"),
  onlineGetFavorites: () => invoke<TrackSummary[]>("online_get_favorites"),
  libraryGetRecentPlays: () => invoke<TrackSummary[]>("library_get_recent_plays"),
  onlineGetPlaylistDetail: (playlistId: string) =>
    invoke<PlaylistDetailData>("online_get_playlist_detail", { playlistId }),
  onlineGetAlbumDetail: (albumMid: string) =>
    invoke<AlbumDetailData>("online_get_album_detail", { albumMid }),
  onlineGetSingerDetail: (singerMid: string) =>
    invoke<SingerDetailData>("online_get_singer_detail", { singerMid }),
  onlinePlaylistCreate: (name: string, initialTrack?: TrackSummary | null) =>
    invoke<CreatePlaylistCommandResult>("online_playlist_create", {
      name,
      initialTrack: initialTrack ?? null,
    }),
  onlinePlaylistAddSong: (dirId: number, playlistName: string, track: TrackSummary) =>
    invoke<AppSnapshot>("online_playlist_add_song", { dirId, playlistName, track }),
  onlinePlaylistRemoveSong: (dirId: number, playlistName: string, track: TrackSummary) =>
    invoke<AppSnapshot>("online_playlist_remove_song", { dirId, playlistName, track }),
  playlistGetMembership: (songMid: string) =>
    invoke<number[]>("playlist_get_membership", { songMid }),

  lyricGetCurrent: () => invoke<LyricDocument | null>("lyric_get_current"),
  appSetLyricPrefs: (showTrans: boolean, showRoma: boolean) =>
    invoke<AppSnapshot>("app_set_lyric_prefs", { showTrans, showRoma }),
  appSetNetworkProxy: (config: NetworkProxyConfig) =>
    invoke<AppSnapshot>("app_set_network_proxy", { config }),
  appSetGlobalHotkeysEnabled: (enabled: boolean) =>
    invoke<AppSnapshot>("app_set_global_hotkeys_enabled", { enabled }),
  appReregisterGlobalHotkeys: () => invoke<AppSnapshot>("app_reregister_global_hotkeys"),
  appSetGlobalHotkeyBinding: (actionId: string, accelerator: string) =>
    invoke<AppSnapshot>("app_set_global_hotkey_binding", { actionId, accelerator }),
  appResetGlobalHotkeys: () => invoke<AppSnapshot>("app_reset_global_hotkeys"),

  authStartQrLogin: (loginType: LoginType) =>
    invoke<QrSessionStartResult>("auth_start_qr_login", { loginType }),
  authCancelQrLogin: (sessionId?: string | null) =>
    invoke<void>("auth_cancel_qr_login", { sessionId: sessionId ?? null }),
  authRefreshSession: () => invoke<AppSnapshot>("auth_refresh_session"),
  authLogout: () => invoke<AppSnapshot>("auth_logout"),

  appSetTheme: (theme: ThemeMode) => invoke<AppSnapshot>("app_set_theme", { theme }),
  appSetActiveRoute: (route: UiRoute) => invoke<AppSnapshot>("app_set_active_route", { route }),

  windowMinimize: () => invoke<void>("window_minimize"),
  windowToggleMaximize: () => invoke<boolean>("window_toggle_maximize"),
  windowCloseToTray: () => invoke<void>("window_close_to_tray"),
  appQuit: () => invoke<void>("app_quit"),

  startWindowDragging: async () => {
    if (!isTauriRuntime()) return;
    await getCurrentWindow().startDragging();
  },

  listenStateChanged: (handler: (snapshot: AppSnapshot) => void): Promise<UnlistenFn> =>
    listen<AppSnapshot>(EVENT_STATE_CHANGED, (event) => handler(event.payload)),

  listenPlaybackTick: (handler: (tick: PlaybackTickPayload) => void): Promise<UnlistenFn> =>
    listen<PlaybackTickPayload>(EVENT_PLAYBACK_TICK, (event) => handler(event.payload)),

  listenSpectrumFrame: (handler: (frame: SpectrumFramePayload) => void): Promise<UnlistenFn> =>
    listen<SpectrumFramePayload>(EVENT_SPECTRUM_FRAME, (event) => handler(event.payload)),

  listenLyricChanged: (handler: (doc: LyricDocument | null) => void): Promise<UnlistenFn> =>
    listen<LyricDocument | null>(EVENT_LYRIC_CHANGED, (event) => handler(event.payload)),

  listenAuthQrStatus: (handler: (payload: QrStatusEventPayload) => void): Promise<UnlistenFn> =>
    listen<QrStatusEventPayload>(EVENT_AUTH_QR_STATUS, (event) => handler(event.payload)),

  listenAppToast: (handler: (payload: ToastPayload) => void): Promise<UnlistenFn> =>
    listen<ToastPayload>(EVENT_APP_TOAST, (event) => handler(event.payload)),

  listenDownloadStatus: (
    handler: (payload: DownloadStatusEvent) => void,
  ): Promise<UnlistenFn> =>
    listen<DownloadStatusEvent>(EVENT_DOWNLOAD_STATUS, (event) => handler(event.payload)),
};
