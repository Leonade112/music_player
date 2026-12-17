import { create } from "zustand";

import { backendBridge, isTauriRuntime } from "../services/bridge";
import type {
  ActiveRadioSession,
  AppSnapshot,
  AudioDeviceInfo,
  AudioOutputConfig,
  AudioPipelineInfo,
  AuthStateSnapshot,
  CoverPalette,
  DownloadStatusEvent,
  GlobalHotkeysState,
  LoudnessNormConfig,
  NetworkProxyConfig,
  PlayMode,
  PlaylistSummary,
  PlayerStatus,
  QualityLevel,
  RadioFeedbackStats,
  RoamDiscoveryMode,
  ThemeMode,
  ToastKind,
  TrackFadeConfig,
  TrackSummary,
  UiRoute,
} from "../types/protocol";
import { spectrumBus } from "./spectrumBus";
import { usePlaybackTickStore } from "./usePlaybackTickStore";

function routesEqual(a: UiRoute, b: UiRoute): boolean {
  if (a.kind !== b.kind) return false;
  if (a.kind === "playlist" && b.kind === "playlist") {
    return a.id === b.id;
  }
  if (a.kind === "album" && b.kind === "album") {
    return a.mid === b.mid;
  }
  if (a.kind === "singer" && b.kind === "singer") {
    return a.mid === b.mid;
  }
  return true;
}

function applyThemeToDocument(theme: ThemeMode): void {
  if (typeof document !== "undefined") {
    document.documentElement.dataset.theme = theme;
  }
}

const DEFAULT_PIPELINE_INFO: AudioPipelineInfo = {
  requestedDevice: null,
  activeDevice: "系统默认",
  exclusiveRequested: false,
  isExclusiveActive: false,
  modeLabel: "WASAPI 共享",
  formatLabel: "待机",
  sourceSampleRate: 0,
  outputSampleRate: 48_000,
  bitDepth: null,
  resampled: false,
  fallbackReason: null,
  lastError: null,
  loudnessNormEnabled: false,
  loudnessTargetLufs: -14.0,
  normGainDb: null,
  normSource: "off",
};

const DEFAULT_LOUDNESS_NORM: LoudnessNormConfig = {
  enabled: false,
  targetLufs: -14.0,
};

const DEFAULT_TRACK_FADE: TrackFadeConfig = {
  enabled: true,
  durationMs: 1_000,
};

const DEFAULT_AUTH_STATE: AuthStateSnapshot = {
  loggedIn: false,
  validating: false,
  profile: null,
  notice: null,
};

const DEFAULT_COVER_PALETTE: CoverPalette = {
  primary: "#245c4b",
  secondary: "#17353d",
  accent: "#2d4c66",
};

const DEFAULT_NETWORK_PROXY: NetworkProxyConfig = {
  mode: "system",
  customUrl: "",
};

const DEFAULT_GLOBAL_HOTKEYS: GlobalHotkeysState = {
  enabled: true,
  bindings: {
    togglePlay: "Ctrl+Alt+F5",
    nextTrack: "Ctrl+Alt+ArrowRight",
    prevTrack: "Ctrl+Alt+ArrowLeft",
    ctrlAltMigrated: true,
  },
  items: [
    {
      id: "togglePlay",
      label: "播放 / 暂停",
      accelerator: "Ctrl+Alt+F5",
      shortcut: "Ctrl + Alt + F5",
      status: "disabled",
    },
    {
      id: "nextTrack",
      label: "下一首",
      accelerator: "Ctrl+Alt+ArrowRight",
      shortcut: "Ctrl + Alt + →",
      status: "disabled",
    },
    {
      id: "prevTrack",
      label: "上一首",
      accelerator: "Ctrl+Alt+ArrowLeft",
      shortcut: "Ctrl + Alt + ←",
      status: "disabled",
    },
  ],
};

let randomPlayInFlightKey: string | null = null;

function pickRandomTrackIndex(tracks: TrackSummary[], currentTrackId: string | null): number {
  if (tracks.length <= 1) return 0;
  let idx = Math.floor(Math.random() * tracks.length);
  if (currentTrackId && tracks[idx]?.id === currentTrackId) {
    const alt = Math.floor(Math.random() * (tracks.length - 1));
    idx = alt >= idx ? alt + 1 : alt;
  }
  return idx;
}

export type LocalSubView = "recent" | "audition" | null;

export interface ToastItem {
  id: number;
  kind: ToastKind;
  message: string;
  actionLabel?: string | null;
  actionType?: string | null;
  actionPayload?: string | null;
}

const DEFAULT_RADIO_FEEDBACK_STATS: RadioFeedbackStats = {
  completeCount: 0,
  likeCount: 0,
  quickSkipCount: 0,
  dislikedCount: 0,
};

export interface TrackMenuPlaylistContext {
  dirId: number;
  playlistName: string;
  onRemoved?: () => void;
}

export interface TrackMenuState {
  open: boolean;
  mode: "context" | "addToPlaylist";
  x: number;
  y: number;
  preferUpward?: boolean;
  triggerId?: string;
  track: TrackSummary | null;
  onPlayNow?: () => void;
  playlistContext?: TrackMenuPlaylistContext | null;
}

export interface CreatePlaylistModalState {
  open: boolean;
  initialTrack: TrackSummary | null;
}

let toastSeq = 0;

/**
 * 低频全局状态 Store（只读投影自 Rust 后端的 AppSnapshot + 局部 UI 瞬态）。
 *
 * 注意：
 * - 不持有高频 `positionMs` 与频谱帧，避免主界面高频重渲染；
 * - 所有业务状态变更一律通过 `backendBridge` 下发 Rust 命令，以 Rust 回传快照为准。
 */
interface AppStoreState {
  hydrated: boolean;
  runtimeConnected: boolean;

  status: PlayerStatus;
  playMode: PlayMode;
  quality: QualityLevel;
  volume: number;
  lastNonZeroVolume: number;
  currentTrackId: string | null;
  currentIndex: number | null;
  queue: TrackSummary[];
  playlists: PlaylistSummary[];
  localTracksCount: number;
  favoritesCount: number;
  likedSongMids: string[];
  downloadedSongMids: string[];
  theme: ThemeMode;
  activeRoute: UiRoute;
  isMaximized: boolean;
  audioPipeline: AudioPipelineInfo;
  auth: AuthStateSnapshot;
  coverPalette: CoverPalette;
  showLyricTrans: boolean;
  showLyricRoma: boolean;
  networkProxy: NetworkProxyConfig;
  loudnessNorm: LoudnessNormConfig;
  trackFade: TrackFadeConfig;
  showChorusMarker: boolean;
  globalHotkeys: GlobalHotkeysState;
  activeRadio: ActiveRadioSession | null;
  roamDiscoveryMode: RoamDiscoveryMode;
  radioFeedbackStats: RadioFeedbackStats;
  playlistTracksCache: Record<string, TrackSummary[]>;

  // 纯界面瞬态交互状态
  localSubView: LocalSubView;
  queueDrawerOpen: boolean;
  nowPlayingOpen: boolean;
  settingsOpen: boolean;
  loginModalOpen: boolean;
  audioDevices: AudioDeviceInfo[];
  importingLocal: boolean;
  lastImportMessage: string | null;
  localTracksVersion: number;
  downloadsVersion: number;
  downloadingProgress: Record<string, number>;
  likeInFlightKeys: Record<string, boolean>;
  playlistWriteInFlightKeys: Record<string, boolean>;
  trackMenu: TrackMenuState;
  createPlaylistModal: CreatePlaylistModalState;
  searchQuery: string;
  submittedSearchQuery: string;
  searchSubmitSeq: number;
  routeHistory: UiRoute[];
  historyIndex: number;
  toasts: ToastItem[];

  applySnapshot: (snapshot: AppSnapshot, syncTick?: boolean) => void;
  hydrateFromBackend: () => Promise<void>;

  // 播放与曲库命令派发
  togglePlay: () => Promise<void>;
  nextTrack: () => Promise<void>;
  prevTrack: () => Promise<void>;
  playTrack: (trackId: string) => Promise<void>;
  playQueue: (tracks: TrackSummary[], startIndex?: number) => Promise<void>;
  playNextTrack: (track: TrackSummary) => Promise<void>;
  playTestTone: () => Promise<void>;
  startOnlineRoam: () => Promise<void>;
  playRadioStation: (radioId: number, radioName: string) => Promise<void>;
  playRadioBatch: (
    radioId: number,
    radioName: string,
    tracks: TrackSummary[],
    startIndex?: number,
  ) => Promise<void>;
  resetAudioEngine: () => Promise<void>;
  seek: (positionMs: number) => Promise<void>;
  setVolume: (volume: number) => Promise<void>;
  toggleMute: () => Promise<void>;
  setPlayMode: (mode: PlayMode) => Promise<void>;
  setQuality: (quality: QualityLevel) => Promise<void>;
  toggleLike: (trackId?: string) => Promise<void>;
  toggleLikeTrack: (track: TrackSummary) => Promise<void>;
  dislikeCurrentTrack: () => Promise<void>;
  undislikeTrack: (songMid: string) => Promise<void>;
  resetRadioFeedback: () => Promise<void>;
  setRoamDiscoveryMode: (mode: RoamDiscoveryMode) => Promise<void>;
  toggleTheme: () => Promise<void>;
  setLyricPrefs: (showTrans: boolean, showRoma: boolean) => Promise<void>;
  setNetworkProxy: (config: NetworkProxyConfig) => Promise<{ ok: boolean; error?: string }>;
  setGlobalHotkeysEnabled: (enabled: boolean) => Promise<void>;
  reregisterGlobalHotkeys: () => Promise<void>;
  setGlobalHotkeyBinding: (
    actionId: string,
    accelerator: string,
  ) => Promise<{ ok: boolean; error?: string }>;
  resetGlobalHotkeys: () => Promise<void>;
  cachePlaylistTracks: (playlistId: string, tracks: TrackSummary[]) => void;
  playRandomFromFavorites: () => Promise<void>;
  playRandomFromPlaylist: (playlistId: string, playlistName: string) => Promise<void>;
  navigateTo: (route: UiRoute) => Promise<void>;
  navigateBack: () => Promise<void>;
  navigateForward: () => Promise<void>;

  // 合规下载与官方歌单写操作
  startDownload: (track: TrackSummary, quality?: QualityLevel | null) => Promise<void>;
  handleDownloadStatusEvent: (event: DownloadStatusEvent) => void;
  deleteDownloadedTrack: (songMid: string, deleteFile: boolean) => Promise<void>;
  openDownloadFolder: (filePath?: string | null) => Promise<void>;
  createPlaylist: (name: string, initialTrack?: TrackSummary | null) => Promise<boolean>;
  addSongToPlaylist: (dirId: number, playlistName: string, track: TrackSummary) => Promise<boolean>;
  removeSongFromPlaylist: (
    dirId: number,
    playlistName: string,
    track: TrackSummary,
  ) => Promise<boolean>;

  refreshAudioDevices: () => Promise<void>;
  setAudioOutputConfig: (config: AudioOutputConfig) => Promise<void>;
  setLoudnessNormConfig: (config: LoudnessNormConfig) => Promise<void>;
  setTrackFadeConfig: (config: TrackFadeConfig) => Promise<void>;
  setShowChorusMarker: (enabled: boolean) => Promise<void>;
  importLocalFiles: () => Promise<number>;
  importLocalFolder: () => Promise<number>;
  importLocalPaths: (paths: string[]) => Promise<number>;
  removeLocalTrack: (path: string) => Promise<void>;
  syncUserLibrary: () => Promise<void>;
  refreshAuthSession: () => Promise<void>;
  logoutAuth: () => Promise<void>;

  pushToast: (
    kind: ToastKind,
    message: string,
    durationMs?: number,
    action?: { label: string; type: string; payload: string } | null,
  ) => void;
  dismissToast: (id: number) => void;

  openTrackMenu: (params: Omit<TrackMenuState, "open">) => void;
  toggleTrackMenu: (params: Omit<TrackMenuState, "open">) => void;
  closeTrackMenu: () => void;
  openCreatePlaylistModal: (initialTrack?: TrackSummary | null) => void;
  closeCreatePlaylistModal: () => void;

  setLocalSubView: (view: LocalSubView) => void;
  setQueueDrawerOpen: (open: boolean) => void;
  toggleQueueDrawer: () => void;
  setNowPlayingOpen: (open: boolean) => void;
  toggleNowPlayingOpen: () => void;
  setSettingsOpen: (open: boolean) => void;
  toggleSettingsOpen: () => void;
  setLoginModalOpen: (open: boolean) => void;
  setSearchQuery: (query: string) => void;
  submitSearch: (query?: string) => Promise<void>;
  clearSearch: () => void;
}

const CLOSED_TRACK_MENU: TrackMenuState = {
  open: false,
  mode: "context",
  x: 0,
  y: 0,
  preferUpward: false,
  triggerId: undefined,
  track: null,
  onPlayNow: undefined,
  playlistContext: null,
};

export const useAppStore = create<AppStoreState>((set, get) => ({
  hydrated: false,
  runtimeConnected: isTauriRuntime(),

  status: "paused",
  playMode: "repeatAll",
  quality: "sq",
  volume: 0.72,
  lastNonZeroVolume: 0.72,
  currentTrackId: null,
  currentIndex: null,
  queue: [],
  playlists: [],
  localTracksCount: 0,
  favoritesCount: 0,
  likedSongMids: [],
  downloadedSongMids: [],
  theme: "light",
  activeRoute: { kind: "discover" },
  isMaximized: false,
  audioPipeline: DEFAULT_PIPELINE_INFO,
  auth: DEFAULT_AUTH_STATE,
  coverPalette: DEFAULT_COVER_PALETTE,
  showLyricTrans: true,
  showLyricRoma: false,
  networkProxy: DEFAULT_NETWORK_PROXY,
  loudnessNorm: DEFAULT_LOUDNESS_NORM,
  trackFade: DEFAULT_TRACK_FADE,
  showChorusMarker: true,
  globalHotkeys: DEFAULT_GLOBAL_HOTKEYS,
  activeRadio: null,
  roamDiscoveryMode: "pureDiscovery",
  radioFeedbackStats: DEFAULT_RADIO_FEEDBACK_STATS,
  playlistTracksCache: {},

  localSubView: null,
  queueDrawerOpen: false,
  nowPlayingOpen: false,
  settingsOpen: false,
  loginModalOpen: false,
  audioDevices: [],
  importingLocal: false,
  lastImportMessage: null,
  localTracksVersion: 0,
  downloadsVersion: 0,
  downloadingProgress: {},
  likeInFlightKeys: {},
  playlistWriteInFlightKeys: {},
  trackMenu: CLOSED_TRACK_MENU,
  createPlaylistModal: { open: false, initialTrack: null },
  searchQuery: "",
  submittedSearchQuery: "",
  searchSubmitSeq: 0,
  routeHistory: [{ kind: "discover" }],
  historyIndex: 0,
  toasts: [],

  applySnapshot: (snapshot, syncTick = true) => {
    applyThemeToDocument(snapshot.theme);

    if (syncTick) {
      usePlaybackTickStore
        .getState()
        .syncFromSnapshot(
          snapshot.currentTrackId,
          snapshot.positionMs,
          snapshot.durationMs,
          snapshot.status === "playing",
          snapshot.positionSeq,
        );
    }

    if (snapshot.status !== "playing") {
      spectrumBus.reset();
    }

    set((prev) => {
      const currentInHistory = prev.routeHistory[prev.historyIndex];
      let routeHistory = prev.routeHistory;
      let historyIndex = prev.historyIndex;

      if (!prev.hydrated) {
        routeHistory = [snapshot.activeRoute];
        historyIndex = 0;
      } else if (!currentInHistory || !routesEqual(currentInHistory, snapshot.activeRoute)) {
        const sliced = prev.routeHistory.slice(0, prev.historyIndex + 1);
        routeHistory = [...sliced, snapshot.activeRoute];
        historyIndex = routeHistory.length - 1;
      }

      return {
        hydrated: true,
        status: snapshot.status,
        playMode: snapshot.playMode,
        quality: snapshot.quality,
        volume: snapshot.volume,
        lastNonZeroVolume: snapshot.volume > 0.01 ? snapshot.volume : prev.lastNonZeroVolume,
        currentTrackId: snapshot.currentTrackId,
        currentIndex: snapshot.currentIndex,
        queue: snapshot.queue,
        playlists: snapshot.playlists,
        localTracksCount: snapshot.localTracksCount,
        favoritesCount: snapshot.favoritesCount,
        likedSongMids: snapshot.likedSongMids,
        downloadedSongMids: snapshot.downloadedSongMids ?? [],
        theme: snapshot.theme,
        activeRoute: snapshot.activeRoute,
        isMaximized: snapshot.isMaximized,
        audioPipeline: snapshot.audioPipeline,
        auth: snapshot.auth,
        coverPalette: snapshot.coverPalette ?? DEFAULT_COVER_PALETTE,
        showLyricTrans: snapshot.showLyricTrans ?? true,
        showLyricRoma: snapshot.showLyricRoma ?? false,
        networkProxy: snapshot.networkProxy ?? DEFAULT_NETWORK_PROXY,
        loudnessNorm: snapshot.loudnessNorm ?? DEFAULT_LOUDNESS_NORM,
        trackFade: snapshot.trackFade ?? DEFAULT_TRACK_FADE,
        showChorusMarker: snapshot.showChorusMarker ?? true,
        globalHotkeys: snapshot.globalHotkeys ?? DEFAULT_GLOBAL_HOTKEYS,
        activeRadio: snapshot.activeRadio ?? null,
        roamDiscoveryMode: snapshot.roamDiscoveryMode ?? "pureDiscovery",
        radioFeedbackStats: snapshot.radioFeedbackStats ?? DEFAULT_RADIO_FEEDBACK_STATS,
        routeHistory,
        historyIndex,
      };
    });
  },

  hydrateFromBackend: async () => {
    if (!isTauriRuntime()) {
      set({ hydrated: true, runtimeConnected: false });
      return;
    }
    const snapshot = await backendBridge.getAppSnapshot();
    get().applySnapshot(snapshot, true);
  },

  togglePlay: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerTogglePlay();
    get().applySnapshot(snapshot, true);
  },

  nextTrack: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerNext();
    get().applySnapshot(snapshot, true);
  },

  prevTrack: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerPrev();
    get().applySnapshot(snapshot, true);
  },

  playTrack: async (trackId) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerPlayTrack(trackId);
    get().applySnapshot(snapshot, true);
  },

  playQueue: async (tracks, startIndex = 0) => {
    if (!isTauriRuntime() || tracks.length === 0) return;
    const snapshot = await backendBridge.playerPlayQueue(tracks, startIndex);
    get().applySnapshot(snapshot, true);
  },

  playNextTrack: async (track) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerPlayNext(track);
    get().applySnapshot(snapshot, false);
  },

  playTestTone: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.audioPlayTestTone();
    get().applySnapshot(snapshot, true);
  },

  startOnlineRoam: async () => {
    if (!isTauriRuntime()) return;
    try {
      const snapshot = await backendBridge.onlineStartRoam();
      get().applySnapshot(snapshot, true);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "暂时无法获取漫游曲目"),
      );
    }
  },

  playRadioStation: async (radioId, radioName) => {
    if (!isTauriRuntime()) return;
    try {
      const snapshot = await backendBridge.radioPlayStation(radioId, radioName);
      get().applySnapshot(snapshot, true);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || `暂时无法开启「${radioName}」`),
      );
    }
  },

  playRadioBatch: async (radioId, radioName, tracks, startIndex = 0) => {
    if (!isTauriRuntime() || tracks.length === 0) return;
    try {
      const snapshot = await backendBridge.radioPlayBatch(
        radioId,
        radioName,
        tracks,
        startIndex,
      );
      get().applySnapshot(snapshot, true);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || `暂时无法开启「${radioName}」`),
      );
    }
  },

  resetAudioEngine: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.audioResetEngine();
    get().applySnapshot(snapshot, false);
  },

  seek: async (positionMs) => {
    if (!isTauriRuntime()) return;
    usePlaybackTickStore.getState().beginOptimisticSeek(positionMs);
    try {
      const result = await backendBridge.playerSeek(positionMs);
      usePlaybackTickStore
        .getState()
        .commitSeekSeq(result.seq, result.snapshot.positionMs);
      get().applySnapshot(result.snapshot, false);
    } catch (err) {
      usePlaybackTickStore.getState().abortOptimisticSeek();
      throw err;
    }
  },

  setVolume: async (volume) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerSetVolume(volume);
    get().applySnapshot(snapshot, false);
  },

  toggleMute: async () => {
    const { volume, lastNonZeroVolume, setVolume } = get();
    if (volume > 0.005) {
      await setVolume(0);
    } else {
      await setVolume(lastNonZeroVolume > 0.05 ? lastNonZeroVolume : 0.65);
    }
  },

  setPlayMode: async (mode) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerSetPlayMode(mode);
    get().applySnapshot(snapshot, false);
  },

  setQuality: async (quality) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerSetQuality(quality);
    get().applySnapshot(snapshot, false);
  },

  toggleLike: async (trackId) => {
    if (!isTauriRuntime()) return;
    const state = get();
    const targetId = trackId ?? state.currentTrackId;
    const targetTrack = targetId ? state.queue.find((t) => t.id === targetId) : null;
    const lockKey = targetTrack?.songMid || targetTrack?.id || targetId || "__current__";
    if (state.likeInFlightKeys[lockKey]) return;

    set((s) => ({
      likeInFlightKeys: { ...s.likeInFlightKeys, [lockKey]: true },
    }));
    try {
      const snapshot = await backendBridge.playerToggleLike(trackId);
      get().applySnapshot(snapshot, false);
    } finally {
      set((s) => {
        const next = { ...s.likeInFlightKeys };
        delete next[lockKey];
        return { likeInFlightKeys: next };
      });
    }
  },

  toggleLikeTrack: async (track) => {
    if (!isTauriRuntime()) return;
    const lockKey = track.songMid || track.id;
    if (get().likeInFlightKeys[lockKey]) return;

    set((s) => ({
      likeInFlightKeys: { ...s.likeInFlightKeys, [lockKey]: true },
    }));
    try {
      const snapshot = await backendBridge.playerToggleLikeTrack(track);
      get().applySnapshot(snapshot, false);
    } finally {
      set((s) => {
        const next = { ...s.likeInFlightKeys };
        delete next[lockKey];
        return { likeInFlightKeys: next };
      });
    }
  },

  dislikeCurrentTrack: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.playerDislikeCurrent();
    get().applySnapshot(snapshot, true);
  },

  undislikeTrack: async (songMid) => {
    if (!isTauriRuntime()) return;
    try {
      const snapshot = await backendBridge.radioUndislikeTrack(songMid);
      get().applySnapshot(snapshot, false);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "解除屏蔽失败"),
      );
    }
  },

  resetRadioFeedback: async () => {
    if (!isTauriRuntime()) return;
    try {
      const snapshot = await backendBridge.radioResetFeedback();
      get().applySnapshot(snapshot, false);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "重置漫游偏好失败"),
      );
    }
  },

  setRoamDiscoveryMode: async (mode) => {
    if (!isTauriRuntime()) {
      set({ roamDiscoveryMode: mode });
      return;
    }
    const snapshot = await backendBridge.appSetRoamDiscoveryMode(mode);
    get().applySnapshot(snapshot, false);
  },

  toggleTheme: async () => {
    if (!isTauriRuntime()) return;
    const nextTheme: ThemeMode = get().theme === "light" ? "dark" : "light";
    const snapshot = await backendBridge.appSetTheme(nextTheme);
    get().applySnapshot(snapshot, false);
  },

  setLyricPrefs: async (showTrans, showRoma) => {
    if (!isTauriRuntime()) {
      set({ showLyricTrans: showTrans, showLyricRoma: showRoma });
      return;
    }
    const snapshot = await backendBridge.appSetLyricPrefs(showTrans, showRoma);
    get().applySnapshot(snapshot, false);
  },

  setNetworkProxy: async (config) => {
    if (!isTauriRuntime()) {
      set({ networkProxy: config });
      return { ok: true };
    }
    try {
      const snapshot = await backendBridge.appSetNetworkProxy(config);
      get().applySnapshot(snapshot, false);
      const label =
        config.mode === "system"
          ? "跟随系统代理"
          : config.mode === "direct"
            ? "直连（不使用代理）"
            : `自定义代理 (${config.customUrl.trim()})`;
      get().pushToast("success", `网络代理已切换为：${label}`, 2600);
      return { ok: true };
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err || "更新网络代理失败");
      return { ok: false, error: msg };
    }
  },

  setGlobalHotkeysEnabled: async (enabled) => {
    if (!isTauriRuntime()) {
      set((s) => ({
        globalHotkeys: {
          ...s.globalHotkeys,
          enabled,
          items: s.globalHotkeys.items.map((item) => ({
            ...item,
            status: enabled ? "active" : "disabled",
          })),
        },
      }));
      return;
    }
    const snapshot = await backendBridge.appSetGlobalHotkeysEnabled(enabled);
    get().applySnapshot(snapshot, false);
    if (!enabled) {
      get().pushToast("info", "已关闭系统全局快捷键", 2200);
    } else {
      const occupiedCount = snapshot.globalHotkeys.items.filter(
        (i) => i.status === "occupied",
      ).length;
      if (occupiedCount > 0) {
        get().pushToast(
          "warning",
          `已开启全局快捷键（其中 ${occupiedCount} 项被其他软件占用）`,
          3000,
        );
      } else {
        get().pushToast("success", "已开启系统全局快捷键", 2200);
      }
    }
  },

  reregisterGlobalHotkeys: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.appReregisterGlobalHotkeys();
    get().applySnapshot(snapshot, false);
    if (!snapshot.globalHotkeys.enabled) {
      get().pushToast("info", "全局快捷键处于关闭状态", 2200);
      return;
    }
    const occupiedCount = snapshot.globalHotkeys.items.filter(
      (i) => i.status === "occupied",
    ).length;
    if (occupiedCount === 0) {
      get().pushToast("success", "已重新注册全部全局快捷键", 2400);
    } else {
      get().pushToast(
        "warning",
        `重新注册完成，仍有 ${occupiedCount} 项被其他软件占用`,
        3000,
      );
    }
  },

  setGlobalHotkeyBinding: async (actionId, accelerator) => {
    if (!isTauriRuntime()) return { ok: true };
    try {
      const snapshot = await backendBridge.appSetGlobalHotkeyBinding(actionId, accelerator);
      get().applySnapshot(snapshot, false);
      const item = snapshot.globalHotkeys.items.find((i) => i.id === actionId);
      if (item?.status === "occupied") {
        get().pushToast("warning", `已保存 ${item.shortcut}，但当前被其他软件占用`, 3000);
      } else if (item) {
        get().pushToast("success", `已更新「${item.label}」为 ${item.shortcut}`, 2400);
      }
      return { ok: true };
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err || "修改快捷键失败");
      return { ok: false, error: msg };
    }
  },

  resetGlobalHotkeys: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.appResetGlobalHotkeys();
    get().applySnapshot(snapshot, false);
    get().pushToast("info", "已恢复默认全局快捷键（Ctrl + Alt）", 2400);
  },

  cachePlaylistTracks: (playlistId, tracks) => {
    if (!playlistId) return;
    set((s) => ({
      playlistTracksCache: {
        ...s.playlistTracksCache,
        [playlistId]: tracks,
      },
    }));
  },

  playRandomFromFavorites: async () => {
    if (!isTauriRuntime()) return;
    const key = "__favorites__";
    if (randomPlayInFlightKey === key) return;
    randomPlayInFlightKey = key;
    try {
      const tracks = await backendBridge.onlineGetFavorites();
      if (tracks.length === 0) {
        get().pushToast("info", "该歌单暂无歌曲", 2400);
        return;
      }
      const idx = pickRandomTrackIndex(tracks, get().currentTrackId);
      const chosen = tracks[idx];
      await get().playQueue(tracks, idx);
      get().pushToast("info", `已随机播放「喜欢」中的《${chosen.title}》`, 2800);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "读取「喜欢」歌单失败"),
      );
    } finally {
      if (randomPlayInFlightKey === key) {
        randomPlayInFlightKey = null;
      }
    }
  },

  playRandomFromPlaylist: async (playlistId, playlistName) => {
    if (!isTauriRuntime() || !playlistId) return;
    if (randomPlayInFlightKey === playlistId) return;
    randomPlayInFlightKey = playlistId;
    try {
      let tracks = get().playlistTracksCache[playlistId];
      if (!tracks || tracks.length === 0) {
        const detail = await backendBridge.onlineGetPlaylistDetail(playlistId);
        tracks = detail.tracks;
        get().cachePlaylistTracks(playlistId, tracks);
      }
      if (tracks.length === 0) {
        get().pushToast("info", "该歌单暂无歌曲", 2400);
        return;
      }
      const idx = pickRandomTrackIndex(tracks, get().currentTrackId);
      const chosen = tracks[idx];
      await get().playQueue(tracks, idx);
      get().pushToast("info", `已随机播放「${playlistName}」中的《${chosen.title}》`, 2800);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || `加载歌单「${playlistName}」失败`),
      );
    } finally {
      if (randomPlayInFlightKey === playlistId) {
        randomPlayInFlightKey = null;
      }
    }
  },

  navigateTo: async (route) => {
    set({ localSubView: null, trackMenu: CLOSED_TRACK_MENU });
    if (routesEqual(get().activeRoute, route)) return;
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.appSetActiveRoute(route);
    get().applySnapshot(snapshot, false);
  },

  navigateBack: async () => {
    const { historyIndex, routeHistory, localSubView } = get();
    if (localSubView !== null) {
      set({ localSubView: null });
      return;
    }
    if (historyIndex <= 0 || !isTauriRuntime()) return;
    const targetIndex = historyIndex - 1;
    const targetRoute = routeHistory[targetIndex];
    set({ historyIndex: targetIndex, localSubView: null });
    const snapshot = await backendBridge.appSetActiveRoute(targetRoute);
    get().applySnapshot(snapshot, false);
  },

  navigateForward: async () => {
    const { historyIndex, routeHistory } = get();
    if (historyIndex >= routeHistory.length - 1 || !isTauriRuntime()) return;
    const targetIndex = historyIndex + 1;
    const targetRoute = routeHistory[targetIndex];
    set({ historyIndex: targetIndex, localSubView: null });
    const snapshot = await backendBridge.appSetActiveRoute(targetRoute);
    get().applySnapshot(snapshot, false);
  },

  startDownload: async (track, quality) => {
    if (!isTauriRuntime()) return;
    if (!track.songMid) {
      get().pushToast("info", "该曲目已是本地文件，无需下载", 2400);
      return;
    }
    try {
      const started = await backendBridge.downloadStart(track, quality ?? null);
      if (started) {
        get().pushToast("info", `开始下载《${track.title}》…`, 2200);
      } else {
        get().pushToast("info", `《${track.title}》正在下载中`, 2000);
      }
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "启动下载失败"),
      );
    }
  },

  handleDownloadStatusEvent: (event) => {
    set((prev) => {
      const nextProgress = { ...prev.downloadingProgress };
      if (event.status === "downloading") {
        nextProgress[event.songMid] = event.progress;
        return { downloadingProgress: nextProgress };
      }
      delete nextProgress[event.songMid];
      return {
        downloadingProgress: nextProgress,
        downloadsVersion:
          event.status === "completed" ? prev.downloadsVersion + 1 : prev.downloadsVersion,
      };
    });
  },

  deleteDownloadedTrack: async (songMid, deleteFile) => {
    if (!isTauriRuntime()) return;
    try {
      const snapshot = await backendBridge.downloadDelete(songMid, deleteFile);
      get().applySnapshot(snapshot, false);
      set((s) => ({ downloadsVersion: s.downloadsVersion + 1 }));
      get().pushToast("info", deleteFile ? "已删除下载记录与本地文件" : "已移除下载记录", 2400);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "删除下载记录失败"),
      );
    }
  },

  openDownloadFolder: async (filePath) => {
    if (!isTauriRuntime()) return;
    try {
      await backendBridge.downloadOpenFolder(filePath ?? null);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "打开下载目录失败"),
      );
    }
  },

  createPlaylist: async (name, initialTrack) => {
    if (!isTauriRuntime()) return false;
    try {
      const res = await backendBridge.onlinePlaylistCreate(name, initialTrack ?? null);
      get().applySnapshot(res.snapshot, false);
      return true;
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "新建歌单失败"),
      );
      return false;
    }
  },

  addSongToPlaylist: async (dirId, playlistName, track) => {
    if (!isTauriRuntime()) return false;
    const lockKey = `${dirId}:${track.songMid || track.id}`;
    if (get().playlistWriteInFlightKeys[lockKey]) return false;

    set((s) => ({
      playlistWriteInFlightKeys: { ...s.playlistWriteInFlightKeys, [lockKey]: true },
    }));
    try {
      const snapshot = await backendBridge.onlinePlaylistAddSong(dirId, playlistName, track);
      const targetId = get().playlists.find((p) => p.dirId === dirId)?.id;
      if (targetId) {
        set((s) => {
          const next = { ...s.playlistTracksCache };
          delete next[targetId];
          return { playlistTracksCache: next };
        });
      }
      get().applySnapshot(snapshot, false);
      return true;
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "添加到歌单失败"),
      );
      return false;
    } finally {
      set((s) => {
        const next = { ...s.playlistWriteInFlightKeys };
        delete next[lockKey];
        return { playlistWriteInFlightKeys: next };
      });
    }
  },

  removeSongFromPlaylist: async (dirId, playlistName, track) => {
    if (!isTauriRuntime()) return false;
    const lockKey = `${dirId}:${track.songMid || track.id}`;
    if (get().playlistWriteInFlightKeys[lockKey]) return false;

    set((s) => ({
      playlistWriteInFlightKeys: { ...s.playlistWriteInFlightKeys, [lockKey]: true },
    }));
    try {
      const snapshot = await backendBridge.onlinePlaylistRemoveSong(dirId, playlistName, track);
      const targetId = get().playlists.find((p) => p.dirId === dirId)?.id;
      if (targetId) {
        set((s) => {
          const next = { ...s.playlistTracksCache };
          delete next[targetId];
          return { playlistTracksCache: next };
        });
      }
      get().applySnapshot(snapshot, false);
      return true;
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "从歌单移除失败"),
      );
      return false;
    } finally {
      set((s) => {
        const next = { ...s.playlistWriteInFlightKeys };
        delete next[lockKey];
        return { playlistWriteInFlightKeys: next };
      });
    }
  },

  refreshAudioDevices: async () => {
    if (!isTauriRuntime()) return;
    const devices = await backendBridge.audioListDevices();
    set({ audioDevices: devices });
  },

  setAudioOutputConfig: async (config) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.audioSetOutputConfig(config);
    get().applySnapshot(snapshot, false);
  },

  setLoudnessNormConfig: async (config) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.audioSetLoudnessConfig(config);
    get().applySnapshot(snapshot, false);
  },

  setTrackFadeConfig: async (config) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.audioSetTrackFadeConfig(config);
    get().applySnapshot(snapshot, false);
  },

  setShowChorusMarker: async (enabled) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.appSetShowChorusMarker(enabled);
    get().applySnapshot(snapshot, false);
  },

  importLocalFiles: async () => {
    if (!isTauriRuntime() || get().importingLocal) return 0;
    set({ importingLocal: true, lastImportMessage: null });
    try {
      const res = await backendBridge.localImportFiles();
      get().applySnapshot(res.snapshot, false);
      set((s) => ({
        lastImportMessage: res.message || null,
        localTracksVersion: s.localTracksVersion + 1,
      }));
      if (res.message) {
        get().pushToast(
          res.skippedEncryptedCount > 0 ? "warning" : res.importedCount > 0 ? "success" : "info",
          res.message,
          res.skippedEncryptedCount > 0 ? 6000 : 3200,
        );
      }
      return res.importedCount;
    } finally {
      set({ importingLocal: false });
    }
  },

  importLocalFolder: async () => {
    if (!isTauriRuntime() || get().importingLocal) return 0;
    set({ importingLocal: true, lastImportMessage: null });
    try {
      const res = await backendBridge.localImportFolder();
      get().applySnapshot(res.snapshot, false);
      set((s) => ({
        lastImportMessage: res.message || null,
        localTracksVersion: s.localTracksVersion + 1,
      }));
      if (res.message) {
        get().pushToast(
          res.skippedEncryptedCount > 0 ? "warning" : res.importedCount > 0 ? "success" : "info",
          res.message,
          res.skippedEncryptedCount > 0 ? 6000 : 3200,
        );
      }
      return res.importedCount;
    } finally {
      set({ importingLocal: false });
    }
  },

  importLocalPaths: async (paths) => {
    if (!isTauriRuntime() || paths.length === 0 || get().importingLocal) return 0;
    set({ importingLocal: true, lastImportMessage: null });
    try {
      const res = await backendBridge.localImportPaths(paths);
      get().applySnapshot(res.snapshot, false);
      set((s) => ({
        lastImportMessage: res.message || null,
        localTracksVersion: s.localTracksVersion + 1,
      }));
      if (res.message) {
        get().pushToast(
          res.skippedEncryptedCount > 0 ? "warning" : res.importedCount > 0 ? "success" : "info",
          res.message,
          res.skippedEncryptedCount > 0 ? 6500 : 3400,
        );
      }
      return res.importedCount;
    } catch (err) {
      get().pushToast(
        "error",
        err instanceof Error ? err.message : String(err || "导入本地音频失败"),
      );
      return 0;
    } finally {
      set({ importingLocal: false });
    }
  },

  removeLocalTrack: async (path) => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.localRemoveTrack(path);
    get().applySnapshot(snapshot, false);
    set((s) => ({ localTracksVersion: s.localTracksVersion + 1 }));
  },

  syncUserLibrary: async () => {
    if (!isTauriRuntime()) return;
    try {
      const snapshot = await backendBridge.onlineSyncUserLibrary();
      set({ playlistTracksCache: {} });
      get().applySnapshot(snapshot, false);
    } catch (err) {
      get().pushToast(
        "warning",
        err instanceof Error ? err.message : String(err || "同步个人曲库失败"),
      );
    }
  },

  refreshAuthSession: async () => {
    if (!isTauriRuntime()) return;
    try {
      const snapshot = await backendBridge.authRefreshSession();
      get().applySnapshot(snapshot, false);
      get().pushToast("success", "登录态与个人歌单已刷新", 2400);
    } catch {
      // 后端已同步最新状态快照（含失效提示），此处无需额外抛出未捕获异常
    }
  },

  logoutAuth: async () => {
    if (!isTauriRuntime()) return;
    const snapshot = await backendBridge.authLogout();
    set({ playlistTracksCache: {} });
    get().applySnapshot(snapshot, false);
  },

  pushToast: (kind, message, durationMs = 3800, action = null) => {
    const trimmed = message.trim();
    if (!trimmed) return;
    const id = ++toastSeq;
    set((s) => ({
      toasts: [
        ...s.toasts.slice(-2),
        {
          id,
          kind,
          message: trimmed,
          actionLabel: action?.label ?? null,
          actionType: action?.type ?? null,
          actionPayload: action?.payload ?? null,
        },
      ],
    }));
    window.setTimeout(() => {
      get().dismissToast(id);
    }, durationMs);
  },

  dismissToast: (id) => {
    set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) }));
  },

  openTrackMenu: (params) =>
    set({
      trackMenu: {
        open: true,
        ...params,
      },
    }),

  toggleTrackMenu: (params) =>
    set((prev) => {
      if (
        prev.trackMenu.open &&
        params.triggerId &&
        prev.trackMenu.triggerId === params.triggerId
      ) {
        return { trackMenu: CLOSED_TRACK_MENU };
      }
      return {
        trackMenu: {
          open: true,
          ...params,
        },
      };
    }),

  closeTrackMenu: () => set({ trackMenu: CLOSED_TRACK_MENU }),

  openCreatePlaylistModal: (initialTrack = null) =>
    set({
      trackMenu: CLOSED_TRACK_MENU,
      createPlaylistModal: { open: true, initialTrack },
    }),

  closeCreatePlaylistModal: () =>
    set({ createPlaylistModal: { open: false, initialTrack: null } }),

  setLocalSubView: (localSubView) => set({ localSubView }),
  setQueueDrawerOpen: (open) => set({ queueDrawerOpen: open }),
  toggleQueueDrawer: () => set((s) => ({ queueDrawerOpen: !s.queueDrawerOpen })),
  setNowPlayingOpen: (open) => set({ nowPlayingOpen: open }),
  toggleNowPlayingOpen: () => set((s) => ({ nowPlayingOpen: !s.nowPlayingOpen })),
  setSettingsOpen: (open) => set({ settingsOpen: open }),
  toggleSettingsOpen: () => set((s) => ({ settingsOpen: !s.settingsOpen })),
  setLoginModalOpen: (loginModalOpen) => set({ loginModalOpen }),
  setSearchQuery: (searchQuery) => {
    if (searchQuery.trim() === "") {
      set({ searchQuery: "", submittedSearchQuery: "" });
    } else {
      set({ searchQuery });
    }
  },
  submitSearch: async (queryOverride) => {
    const nextQuery = (queryOverride ?? get().searchQuery).trim();
    set((s) => ({
      searchQuery: nextQuery,
      submittedSearchQuery: nextQuery,
      searchSubmitSeq: s.searchSubmitSeq + 1,
    }));
    await get().navigateTo({ kind: "search" });
  },
  clearSearch: () =>
    set((s) => ({
      searchQuery: "",
      submittedSearchQuery: "",
      searchSubmitSeq: s.searchSubmitSeq + 1,
    })),
}));
