export const EVENT_STATE_CHANGED = "app://state-changed";
export const EVENT_PLAYBACK_TICK = "app://playback-tick";
export const EVENT_SPECTRUM_FRAME = "app://spectrum-frame";
export const EVENT_LYRIC_CHANGED = "app://lyric-changed";
export const EVENT_AUTH_QR_STATUS = "app://auth-qr-status";
export const EVENT_APP_TOAST = "app://toast";
export const EVENT_DOWNLOAD_STATUS = "app://download-status";

export interface CoverPalette {
  primary: string;
  secondary: string;
  accent: string;
}

export type LyricKind = "qrc" | "lrc" | "plain" | "instrumental";

export interface LyricWord {
  text: string;
  startMs: number;
  durationMs: number;
}

export interface LyricLine {
  startMs: number;
  durationMs: number;
  text: string;
  words: LyricWord[];
  trans: string | null;
  roma: string | null;
}

export interface LyricDocument {
  trackId: string;
  songMid: string | null;
  kind: LyricKind;
  lines: LyricLine[];
  hasTrans: boolean;
  hasRoma: boolean;
  notice: string | null;
}

export type LoginType = "wechat" | "qq";

export interface UserProfile {
  loginType: LoginType;
  strMusicid: string;
  nick: string;
  avatarUrl: string | null;
  avatarDataUrl: string | null;
  vipLevel: number;
  isGreenVip: boolean;
  vipLabel: string | null;
}

export interface AuthStateSnapshot {
  loggedIn: boolean;
  validating: boolean;
  profile: UserProfile | null;
  notice: string | null;
}

export interface QrSessionStartResult {
  sessionId: string;
  loginType: LoginType;
  qrDataUrl: string;
}

export type QrStatusKind =
  | "waiting"
  | "scanned"
  | "confirming"
  | "confirmed"
  | "expired"
  | "error";

export interface QrStatusEventPayload {
  sessionId: string;
  loginType: LoginType;
  status: QrStatusKind;
  message: string;
}

export type ToastKind = "info" | "success" | "warning" | "error";

export interface ToastPayload {
  kind: ToastKind;
  message: string;
  actionLabel?: string | null;
  actionType?: string | null;
  actionPayload?: string | null;
  durationMs?: number | null;
}

export type RoamDiscoveryMode = "pureDiscovery" | "balanced";

export interface RadioFeedbackStats {
  completeCount: number;
  likeCount: number;
  quickSkipCount: number;
  dislikedCount: number;
}

export interface DislikedTrackRecord {
  songMid: string;
  songId: number | null;
  title: string;
  artist: string;
  singerMid: string | null;
  createdAt: number;
}

export type PlayerStatus = "stopped" | "playing" | "paused";

export type PlayMode = "sequential" | "repeatAll" | "repeatOne" | "shuffle";

export type QualityLevel = "standard" | "hq" | "sq" | "hiRes";

export type ThemeMode = "light" | "dark";

export type NetworkProxyMode = "system" | "direct" | "custom";

export interface NetworkProxyConfig {
  mode: NetworkProxyMode;
  customUrl: string;
}

export type GlobalHotkeyStatus = "active" | "occupied" | "disabled";

export interface GlobalHotkeyItemState {
  id: string;
  label: string;
  accelerator: string;
  shortcut: string;
  status: GlobalHotkeyStatus;
}

export interface GlobalHotkeyBindings {
  togglePlay: string;
  nextTrack: string;
  prevTrack: string;
  ctrlAltMigrated?: boolean;
}

export interface GlobalHotkeysState {
  enabled: boolean;
  bindings: GlobalHotkeyBindings;
  items: GlobalHotkeyItemState[];
}

export type UiRoute =
  | { kind: "discover" }
  | { kind: "radio" }
  | { kind: "search" }
  | { kind: "favorites" }
  | { kind: "localCache" }
  | { kind: "playlist"; id: string }
  | { kind: "album"; mid: string }
  | { kind: "singer"; mid: string };

export interface ActiveRadioSession {
  radioId: number;
  radioName: string;
}

export interface RadioStationCard {
  id: number;
  title: string;
  subtitle: string;
  coverUrl: string | null;
  listenNum: number;
  category: string;
}

export interface RadioCategoryGroup {
  id: string;
  name: string;
  stations: RadioStationCard[];
}

export interface RadioDirectoryData {
  roamStation: RadioStationCard;
  roamPreview: TrackSummary[];
  groups: RadioCategoryGroup[];
  partialNotice: string | null;
}

export type TrackSourceKind = "local" | "online" | "builtin";

export interface TrackSummary {
  id: string;
  title: string;
  artist: string;
  album: string;
  durationMs: number;
  qualityTag: QualityLevel;
  coverAccent: string;
  coverAccentSecondary: string;
  coverDataUrl: string | null;
  coverUrl: string | null;
  liked: boolean;
  isLocal: boolean;
  sourceKind: TrackSourceKind;
  songId: number | null;
  songMid: string | null;
  mediaMid: string | null;
  albumMid: string | null;
  singerMid: string | null;
  actualQuality: QualityLevel | null;
  isCached: boolean;
  filePath: string | null;
  formatSpec: string | null;
  sampleRate: number | null;
  bitDepth: number | null;
  sizeHires?: number | null;
  sizeFlac?: number | null;
  size320?: number | null;
  size128?: number | null;
  chorusStartMs?: number | null;
  volumeGain?: number | null;
  volumePeak?: number | null;
  volumeLra?: number | null;
}

export interface PlaylistSummary {
  id: string;
  dirId: number | null;
  name: string;
  description: string;
  trackIds: string[];
  coverAccent: string;
  coverUrl: string | null;
  trackCount: number;
  isOnline: boolean;
  isCollected: boolean;
  isFavoritesDir: boolean;
}

export interface AudioDeviceInfo {
  name: string;
  isDefault: boolean;
}

export interface AudioOutputConfig {
  deviceName: string | null;
  exclusiveMode: boolean;
}

export interface LoudnessNormConfig {
  enabled: boolean;
  targetLufs: number;
}

export interface TrackFadeConfig {
  enabled: boolean;
  durationMs: number;
}

export type LoudnessNormSource = "off" | "official" | "cached" | "tag" | "live";

export interface AudioPipelineInfo {
  requestedDevice: string | null;
  activeDevice: string;
  exclusiveRequested: boolean;
  isExclusiveActive: boolean;
  modeLabel: string;
  formatLabel: string;
  sourceSampleRate: number;
  outputSampleRate: number;
  bitDepth: number | null;
  resampled: boolean;
  fallbackReason: string | null;
  lastError: string | null;
  loudnessNormEnabled: boolean;
  loudnessTargetLufs: number;
  normGainDb: number | null;
  normSource: LoudnessNormSource;
}

export interface LocalImportResult {
  snapshot: AppSnapshot;
  importedCount: number;
  skippedEncryptedCount: number;
  message: string;
}

export interface CacheStats {
  audioCount: number;
  audioBytes: number;
  coverCount: number;
  coverBytes: number;
  maxCacheMb: number;
}

export interface CachedAudioEntryView {
  cacheKey: string;
  songMid: string;
  quality: string;
  filePath: string;
  sizeBytes: number;
  lastAccessedAt: number;
  track: TrackSummary | null;
}

export interface DownloadStatusEvent {
  songMid: string;
  trackId: string;
  status: "downloading" | "completed" | "failed";
  progress: number;
  filePath: string | null;
  quality: string | null;
  error: string | null;
}

export interface DownloadedTrackRecord {
  songMid: string;
  trackId: string;
  title: string;
  artist: string;
  album: string;
  durationMs: number;
  quality: string;
  filePath: string;
  fileSize: number;
  coverUrl: string | null;
  downloadedAt: number;
  track: TrackSummary;
}

export interface DownloadedListPayload {
  tracks: DownloadedTrackRecord[];
  activeSongMids: string[];
  downloadsDir: string;
}

export interface CreatePlaylistCommandResult {
  snapshot: AppSnapshot;
  dirId: number | null;
  playlistId: string | null;
  name: string;
}

export interface OnlinePlaylistCard {
  id: string;
  title: string;
  subtitle: string;
  coverUrl: string | null;
  listenNum: number;
  songCount: number;
}

export interface HomeRecommendData {
  dailyTracks: TrackSummary[];
  dailySource?: string;
  dailyCoverUrl?: string | null;
  roamTracks: TrackSummary[];
  playlists: OnlinePlaylistCard[];
  newSongs: TrackSummary[];
  partialNotice: string | null;
}

export type SearchKind = "song" | "playlist" | "album" | "singer";

export interface AlbumCardSummary {
  mid: string;
  name: string;
  artist: string;
  publishTime: string;
  coverUrl: string | null;
}

export interface SingerCardSummary {
  mid: string;
  name: string;
  songCount: number;
  albumCount: number;
  avatarUrl: string | null;
}

export interface SearchPageResult {
  query: string;
  kind: SearchKind;
  page: number;
  total: number;
  hasMore: boolean;
  songs: TrackSummary[];
  playlists: OnlinePlaylistCard[];
  albums: AlbumCardSummary[];
  singers: SingerCardSummary[];
}

export interface SearchMetaPayload {
  hotKeys: string[];
  history: string[];
}

export interface PlaylistDetailData {
  id: string;
  title: string;
  description: string;
  creator: string;
  coverUrl: string | null;
  totalCount: number;
  tracks: TrackSummary[];
}

export interface AlbumDetailData {
  mid: string;
  name: string;
  artist: string;
  singerMid: string | null;
  publishTime: string;
  company: string;
  description: string;
  coverUrl: string | null;
  tracks: TrackSummary[];
}

export interface SingerDetailData {
  mid: string;
  name: string;
  description: string;
  avatarUrl: string | null;
  totalSongs: number;
  tracks: TrackSummary[];
}

export interface AppSnapshot {
  status: PlayerStatus;
  playMode: PlayMode;
  quality: QualityLevel;
  volume: number;
  currentTrackId: string | null;
  currentIndex: number | null;
  positionMs: number;
  positionSeq: number;
  durationMs: number;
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
}

export interface PlaybackTickPayload {
  trackId: string | null;
  positionMs: number;
  durationMs: number;
  isPlaying: boolean;
  seq: number;
}

export interface SeekResult {
  snapshot: AppSnapshot;
  seq: number;
}

export interface SpectrumFramePayload {
  bands: number[];
  active: boolean;
}
