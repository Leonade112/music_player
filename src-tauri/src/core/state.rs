use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex, RwLock,
};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::api::client::{NetworkProxyConfig, QqMusicClient};
use crate::api::credential::{AuthStateSnapshot, Credential, StoredCredentialRecord};
use crate::api::library::{
    fetch_track_identity_by_mid, fetch_user_library, resolve_track_write_identity,
    sync_online_favorite, verify_track_in_cloud_playlist, UserLibrarySyncData,
};
use crate::api::media::{
    fetch_track_enrichment_info, open_first_playable_candidate, resolve_official_media_candidates,
    TrackQualityHints,
};
use crate::api::radio::{
    fetch_radio_tracks, report_official_dislike_best_effort, RoamFetchContext,
};
use crate::audio::engine::{AudioEngineHandle, AudioOutputConfig, AudioPipelineInfo};
use crate::audio::loudness::{official_gain_to_lufs, LoudnessNormConfig};
use crate::audio::metadata::ParsedLocalTrack;
use crate::audio::output::{AudioDeviceInfo, TrackFadeConfig};
use crate::audio::source::AudioSource;
use crate::audio::spectrum::SPECTRUM_BANDS;
use crate::lyric::fetch::fetch_lyrics_for_track;
use crate::lyric::palette::{resolve_palette_for_track, CoverPalette};
use crate::lyric::parser::LyricDocument;
use crate::media_controls::{
    ensure_cover_file_for_smtc, existing_cached_cover_path, MediaControlsHandle, SmtcTrackMeta,
};
use crate::platform::hotkey::GlobalHotkeysState;
use crate::storage::cache::{
    audio_cache_key, spawn_progressive_download, StreamDownloadManager, PROGRESSIVE_PREBUFFER_BYTES,
};
use crate::storage::db::StorageDb;
use crate::storage::repo::{
    normalize_artist_key, PersistedPreferences, RadioFeedbackAction, RadioFeedbackProfile,
    RadioFeedbackStats, RoamDiscoveryMode,
};

/// 低频状态全量/增量同步事件名（严禁用于毫秒级高频进度推送）
pub const EVENT_STATE_CHANGED: &str = "app://state-changed";
/// 高频播放进度事件名（仅由进度条与时间显示订阅）
pub const EVENT_PLAYBACK_TICK: &str = "app://playback-tick";
/// 高频 FFT 频谱帧事件名（仅由频谱可视化器订阅）
pub const EVENT_SPECTRUM_FRAME: &str = "app://spectrum-frame";
/// 曲目切换后同步解密/解析完成的 QRC/LRC 歌词文档事件名（独立于低频快照与高频帧）
pub const EVENT_LYRIC_CHANGED: &str = "app://lyric-changed";
/// 轻盈克制的全局 Toast 提示事件（无版权跳过、音质降级、拖拽导入反馈等）
pub const EVENT_APP_TOAST: &str = "app://toast";

pub const BUILTIN_TEST_TRACK_ID: &str = "builtin-test-tone";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PlayerStatus {
    Stopped,
    Playing,
    Paused,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PlayMode {
    Sequential,
    RepeatAll,
    RepeatOne,
    Shuffle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum QualityLevel {
    Standard,
    Hq,
    Sq,
    HiRes,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ThemeMode {
    Light,
    Dark,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UiRoute {
    Discover,
    Radio,
    Search,
    Favorites,
    LocalCache,
    Playlist { id: String },
    Album { mid: String },
    Singer { mid: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActiveRadioSession {
    pub radio_id: u64,
    pub radio_name: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum TrackSourceKind {
    #[default]
    Local,
    Online,
    Builtin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackSummary {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub quality_tag: QualityLevel,
    pub cover_accent: String,
    pub cover_accent_secondary: String,
    pub cover_data_url: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    pub liked: bool,
    pub is_local: bool,
    #[serde(default)]
    pub source_kind: TrackSourceKind,
    #[serde(default)]
    pub song_id: Option<u64>,
    #[serde(default)]
    pub song_mid: Option<String>,
    #[serde(default)]
    pub media_mid: Option<String>,
    #[serde(default)]
    pub album_mid: Option<String>,
    #[serde(default)]
    pub singer_mid: Option<String>,
    #[serde(default)]
    pub actual_quality: Option<QualityLevel>,
    #[serde(default)]
    pub is_cached: bool,
    pub file_path: Option<String>,
    pub format_spec: Option<String>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u8>,
    #[serde(default)]
    pub size_hires: Option<u64>,
    #[serde(default)]
    pub size_flac: Option<u64>,
    #[serde(default)]
    pub size_320: Option<u64>,
    #[serde(default)]
    pub size_128: Option<u64>,
    #[serde(default)]
    pub chorus_start_ms: Option<u64>,
    #[serde(default)]
    pub volume_gain: Option<f32>,
    #[serde(default)]
    pub volume_peak: Option<f32>,
    #[serde(default)]
    pub volume_lra: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistSummary {
    pub id: String,
    #[serde(default)]
    pub dir_id: Option<i64>,
    pub name: String,
    pub description: String,
    pub track_ids: Vec<String>,
    pub cover_accent: String,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub track_count: usize,
    #[serde(default)]
    pub is_online: bool,
    #[serde(default)]
    pub is_collected: bool,
    #[serde(default)]
    pub is_favorites_dir: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToastPayload {
    pub kind: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_payload: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// 推送给前端的低频状态快照（用于首次水合、WebView 重建恢复及低频状态变更广播）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSnapshot {
    pub status: PlayerStatus,
    pub play_mode: PlayMode,
    pub quality: QualityLevel,
    pub volume: f32,
    pub current_track_id: Option<String>,
    pub current_index: Option<usize>,
    pub position_ms: u64,
    pub position_seq: u64,
    pub duration_ms: u64,
    pub queue: Vec<TrackSummary>,
    pub playlists: Vec<PlaylistSummary>,
    pub local_tracks_count: usize,
    pub favorites_count: usize,
    pub liked_song_mids: Vec<String>,
    pub downloaded_song_mids: Vec<String>,
    pub theme: ThemeMode,
    pub active_route: UiRoute,
    pub is_maximized: bool,
    pub audio_pipeline: AudioPipelineInfo,
    pub auth: AuthStateSnapshot,
    pub cover_palette: CoverPalette,
    pub show_lyric_trans: bool,
    pub show_lyric_roma: bool,
    pub network_proxy: NetworkProxyConfig,
    pub loudness_norm: LoudnessNormConfig,
    pub track_fade: TrackFadeConfig,
    pub show_chorus_marker: bool,
    pub global_hotkeys: GlobalHotkeysState,
    pub active_radio: Option<ActiveRadioSession>,
    pub roam_discovery_mode: RoamDiscoveryMode,
    pub radio_feedback_stats: RadioFeedbackStats,
}

/// 高频进度事件负载（携带单调递增 `seq`，供前端过滤 Seek / 切歌前的过期帧）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackTickPayload {
    pub track_id: Option<String>,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub is_playing: bool,
    pub seq: u64,
}

/// `player_seek` 命令返回值：携带更新后的状态快照以及本次 Seek 同步生成的新代际号 `seq`
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeekResult {
    pub snapshot: AppSnapshot,
    pub seq: u64,
}

/// 高频频谱帧事件负载
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpectrumFramePayload {
    pub bands: Vec<f32>,
    pub active: bool,
}

fn builtin_test_tone_track() -> TrackSummary {
    TrackSummary {
        id: BUILTIN_TEST_TRACK_ID.to_string(),
        title: "晨曦和弦 · 内建试音".to_string(),
        artist: "原生音频引擎".to_string(),
        album: "高保真试听".to_string(),
        duration_ms: 24_000,
        quality_tag: QualityLevel::HiRes,
        cover_accent: "#28b779".to_string(),
        cover_accent_secondary: "#0f766e".to_string(),
        cover_data_url: None,
        cover_url: None,
        liked: false,
        is_local: false,
        source_kind: TrackSourceKind::Builtin,
        song_id: None,
        song_mid: None,
        media_mid: None,
        album_mid: None,
        singer_mid: None,
        actual_quality: Some(QualityLevel::HiRes),
        is_cached: false,
        file_path: None,
        format_spec: Some("PCM · 48kHz / 32bit".to_string()),
        sample_rate: Some(48_000),
        bit_depth: Some(32),
        size_hires: None,
        size_flac: None,
        size_320: None,
        size_128: None,
        chorus_start_ms: None,
        volume_gain: None,
        volume_peak: None,
        volume_lra: None,
    }
}

fn local_default_playlist(local_ids: Vec<String>) -> PlaylistSummary {
    let count = local_ids.len();
    PlaylistSummary {
        id: "pl-local-all".to_string(),
        dir_id: None,
        name: "本地精选".to_string(),
        description: "已导入的本地无损与高品质曲目合集".to_string(),
        track_ids: local_ids,
        cover_accent: "#28b779".to_string(),
        cover_url: None,
        track_count: count,
        is_online: false,
        is_collected: false,
        is_favorites_dir: false,
    }
}

/// 经典可回退 Fisher-Yates 洗牌队列（仅用于普通歌单/喜欢/专辑/本地曲库，不影响私人漫游/电台严格向前去重逻辑）
#[derive(Debug, Clone, Default)]
pub struct ShuffleDeck {
    pub order: Vec<usize>,
    pub pos: usize,
}

impl ShuffleDeck {
    pub fn clear(&mut self) {
        self.order.clear();
        self.pos = 0;
    }

    pub fn is_valid(&self, queue_len: usize, current_index: Option<usize>) -> bool {
        if queue_len == 0 {
            return self.order.is_empty() && self.pos == 0;
        }
        if self.order.is_empty() || self.pos >= self.order.len() {
            return false;
        }
        if self.order.iter().any(|&idx| idx >= queue_len) {
            return false;
        }
        if let Some(cur) = current_index {
            if self.order[self.pos] != cur {
                return false;
            }
        }
        true
    }

    /// 生成新一轮 Fisher-Yates 洗牌排列：
    /// - 指定 `anchor_index` 时将其交换置顶到 `order[0]` 并置 `pos = 0`；
    /// - 指定 `avoid_first`（上一轮最后一首）且 `queue_len > 1` 时确保新轮首曲不重复上一轮末曲。
    pub fn rebuild<F>(
        &mut self,
        queue_len: usize,
        anchor_index: Option<usize>,
        avoid_first: Option<usize>,
        next_rng: &mut F,
    ) where
        F: FnMut() -> u64,
    {
        if queue_len == 0 {
            self.clear();
            return;
        }

        let mut order: Vec<usize> = (0..queue_len).collect();
        for i in (1..queue_len).rev() {
            let j = (next_rng() as usize) % (i + 1);
            order.swap(i, j);
        }

        if let Some(anchor) = anchor_index.filter(|&a| a < queue_len) {
            if let Some(found) = order.iter().position(|&idx| idx == anchor) {
                order.swap(0, found);
            }
        } else if let Some(avoid) = avoid_first {
            if queue_len > 1 && order[0] == avoid {
                let swap_idx = 1 + ((next_rng() as usize) % (queue_len - 1));
                order.swap(0, swap_idx);
            }
        }

        self.order = order;
        self.pos = 0;
    }

    pub fn ensure_valid<F>(
        &mut self,
        queue_len: usize,
        current_index: Option<usize>,
        next_rng: &mut F,
    ) where
        F: FnMut() -> u64,
    {
        if !self.is_valid(queue_len, current_index) {
            self.rebuild(queue_len, current_index, None, next_rng);
        }
    }

    /// 随机模式下一首：整轮内绝不重复；到达末尾时开启新一轮洗牌且新轮首曲 != 刚播完的最后一首
    pub fn next<F>(
        &mut self,
        queue_len: usize,
        current_index: usize,
        next_rng: &mut F,
    ) -> Option<usize>
    where
        F: FnMut() -> u64,
    {
        if queue_len == 0 {
            self.clear();
            return None;
        }
        self.ensure_valid(queue_len, Some(current_index), next_rng);
        if self.pos + 1 < self.order.len() {
            self.pos += 1;
            return self.order.get(self.pos).copied();
        }
        let last_played = self.order.get(self.pos).copied().unwrap_or(current_index);
        self.rebuild(queue_len, None, Some(last_played), next_rng);
        self.order.first().copied()
    }

    /// 随机模式上一首：若 `pos > 0` 则精准回溯历史；若 `pos == 0` 返回 `None`（由调用方回到当前曲目 0ms 重播）
    pub fn prev<F>(
        &mut self,
        queue_len: usize,
        current_index: usize,
        next_rng: &mut F,
    ) -> Option<usize>
    where
        F: FnMut() -> u64,
    {
        if queue_len == 0 {
            self.clear();
            return None;
        }
        self.ensure_valid(queue_len, Some(current_index), next_rng);
        if self.pos > 0 {
            self.pos -= 1;
            self.order.get(self.pos).copied()
        } else {
            None
        }
    }

    /// 随机模式下手动点播歌单中的 `target_idx`：
    /// 保留 `0..=pos` 已听历史不动；若 `target_idx` 在未播后段则交换至 `pos + 1`，
    /// 若已在历史前段则插入至 `pos + 1`，随后 `pos += 1`，确保点播后再按“上一首”精准回到点播前的歌曲。
    pub fn select_manual_track<F>(
        &mut self,
        queue_len: usize,
        current_index: Option<usize>,
        target_idx: usize,
        next_rng: &mut F,
    ) where
        F: FnMut() -> u64,
    {
        if queue_len == 0 || target_idx >= queue_len {
            return;
        }
        self.ensure_valid(queue_len, current_index, next_rng);
        if self.order.get(self.pos) == Some(&target_idx) {
            return;
        }

        let next_pos = self.pos + 1;
        if let Some(rel) = self.order[next_pos..].iter().position(|&idx| idx == target_idx) {
            self.order.swap(next_pos, next_pos + rel);
            self.pos = next_pos;
        } else {
            self.order.insert(next_pos, target_idx);
            self.pos = next_pos;
        }
    }

    /// “下一首播放”插队：队列在 `insert_pos` 插入新元素后，同步平移旧索引并将新曲目插到 `pos + 1`
    pub fn on_insert_at_next(&mut self, insert_pos: usize) {
        if self.order.is_empty() {
            return;
        }
        for idx in &mut self.order {
            if *idx >= insert_pos {
                *idx += 1;
            }
        }
        let target_slot = (self.pos + 1).min(self.order.len());
        self.order.insert(target_slot, insert_pos);
    }

    /// 队列在 `insert_pos` 插入元素（非插队场景）：同步平移旧索引并将新索引追加到洗牌表尾部
    pub fn on_insert_shifted(&mut self, insert_pos: usize) {
        if self.order.is_empty() {
            return;
        }
        for idx in &mut self.order {
            if *idx >= insert_pos {
                *idx += 1;
            }
        }
        self.order.push(insert_pos);
    }

    /// 队列移除 `removed_idx` 时同步移除对应洗牌项、修正大于它的索引与 `pos` 游标，杜绝越界
    pub fn on_remove_at(&mut self, removed_idx: usize) {
        if self.order.is_empty() {
            return;
        }
        let mut next_order = Vec::with_capacity(self.order.len());
        let mut removed_before_pos = 0usize;
        for (i, &idx) in self.order.iter().enumerate() {
            if idx == removed_idx {
                if i < self.pos {
                    removed_before_pos += 1;
                }
                continue;
            }
            next_order.push(if idx > removed_idx { idx - 1 } else { idx });
        }
        self.order = next_order;
        if self.order.is_empty() {
            self.pos = 0;
        } else {
            self.pos = self
                .pos
                .saturating_sub(removed_before_pos)
                .min(self.order.len() - 1);
        }
    }
}

struct InnerAppState {
    status: PlayerStatus,
    play_mode: PlayMode,
    quality: QualityLevel,
    volume: f32,
    current_index: Option<usize>,
    loaded_track_id: Option<String>,
    position_ms: u64,
    queue: Vec<TrackSummary>,
    shuffle: ShuffleDeck,
    local_tracks: Vec<TrackSummary>,
    favorites_disstid: Option<String>,
    favorites_tracks: Vec<TrackSummary>,
    liked_song_mids: HashSet<String>,
    downloaded_song_mids: HashSet<String>,
    local_liked_ids: HashSet<String>,
    online_playlists: Vec<PlaylistSummary>,
    theme: ThemeMode,
    active_route: UiRoute,
    window_geometry: Option<WindowGeometry>,
    is_maximized: bool,
    rng_state: u64,
    auth_record: Option<StoredCredentialRecord>,
    auth_validating: bool,
    auth_notice: Option<String>,
    cover_palette: CoverPalette,
    show_lyric_trans: bool,
    show_lyric_roma: bool,
    network_proxy: NetworkProxyConfig,
    loudness_norm: LoudnessNormConfig,
    track_fade: TrackFadeConfig,
    show_chorus_marker: bool,
    global_hotkeys: GlobalHotkeysState,
    current_lyric: Option<LyricDocument>,
    last_smtc_track_id: Option<String>,
    playlist_memberships: HashMap<i64, HashSet<String>>,
    active_radio: Option<ActiveRadioSession>,
    /// 全局已推送/已切过曲目去重池（与 SQLite `radio_seen_history` 同步，绝不因换一批/连跳换风清空）
    roam_seen_mids: HashSet<String>,
    /// 本次会话已作为 `GetSimilarSongs` 扩散种子的 `song_id` 集合（避免反复使用同一首曲目）
    used_seed_ids: HashSet<u64>,
    roam_discovery_mode: RoamDiscoveryMode,
    radio_feedback_stats: RadioFeedbackStats,
    /// 私人漫游/电台连续负反馈（`quick_skip` / `dislike`）计数，>= 2 即触发连跳换风
    consecutive_negative_count: u32,
    /// 最近负反馈涉及的歌手标识（用于连跳换风时立即避开刚跳过的风格/歌手）
    recent_negative_artists: VecDeque<String>,
    active_playback_session_id: u64,
    feedback_settled_session_id: u64,
}

impl InnerAppState {
    fn new() -> Self {
        let queue = vec![builtin_test_tone_track()];
        let initial_palette = queue
            .first()
            .map(|t| CoverPalette::from_fallback_accents(&t.cover_accent, &t.cover_accent_secondary))
            .unwrap_or_default();

        let seed = current_unix_ms() ^ 0x9e37_79b9_7f4a_7c15;
        let rng_state = if seed == 0 { 0x9e37_79b9_7f4a_7c15 } else { seed };

        Self {
            status: PlayerStatus::Paused,
            play_mode: PlayMode::RepeatAll,
            quality: QualityLevel::Sq,
            volume: 0.72,
            current_index: Some(0),
            loaded_track_id: None,
            position_ms: 0,
            queue,
            shuffle: ShuffleDeck::default(),
            local_tracks: Vec::new(),
            favorites_disstid: None,
            favorites_tracks: Vec::new(),
            liked_song_mids: HashSet::new(),
            downloaded_song_mids: HashSet::new(),
            local_liked_ids: HashSet::new(),
            online_playlists: Vec::new(),
            theme: ThemeMode::Light,
            active_route: UiRoute::Discover,
            window_geometry: None,
            is_maximized: false,
            rng_state,
            auth_record: None,
            auth_validating: false,
            auth_notice: None,
            cover_palette: initial_palette,
            show_lyric_trans: true,
            show_lyric_roma: false,
            network_proxy: NetworkProxyConfig::default(),
            loudness_norm: LoudnessNormConfig::default(),
            track_fade: TrackFadeConfig::default(),
            show_chorus_marker: true,
            global_hotkeys: GlobalHotkeysState::default(),
            current_lyric: None,
            last_smtc_track_id: None,
            playlist_memberships: HashMap::new(),
            active_radio: None,
            roam_seen_mids: HashSet::with_capacity(256),
            used_seed_ids: HashSet::with_capacity(64),
            roam_discovery_mode: RoamDiscoveryMode::PureDiscovery,
            radio_feedback_stats: RadioFeedbackStats::default(),
            consecutive_negative_count: 0,
            recent_negative_artists: VecDeque::with_capacity(12),
            active_playback_session_id: 0,
            feedback_settled_session_id: 0,
        }
    }

    fn current_track(&self) -> Option<&TrackSummary> {
        self.current_index.and_then(|idx| self.queue.get(idx))
    }

    fn current_duration_ms(&self) -> u64 {
        self.current_track().map(|t| t.duration_ms).unwrap_or(0)
    }

    fn next_pseudo_random(&mut self) -> u64 {
        next_xorshift64(&mut self.rng_state)
    }

    fn rebuild_shuffle(&mut self, anchor_index: Option<usize>, avoid_first: Option<usize>) {
        let queue_len = self.queue.len();
        let mut rng = self.rng_state;
        let mut gen = || next_xorshift64(&mut rng);
        self.shuffle
            .rebuild(queue_len, anchor_index, avoid_first, &mut gen);
        self.rng_state = rng;
    }

    fn select_manual_shuffle(&mut self, target_idx: usize) {
        let queue_len = self.queue.len();
        let current = self.current_index;
        let mut rng = self.rng_state;
        let mut gen = || next_xorshift64(&mut rng);
        self.shuffle
            .select_manual_track(queue_len, current, target_idx, &mut gen);
        self.rng_state = rng;
    }

    fn next_shuffle_index(&mut self, current: usize) -> Option<usize> {
        let queue_len = self.queue.len();
        let mut rng = self.rng_state;
        let mut gen = || next_xorshift64(&mut rng);
        let res = self.shuffle.next(queue_len, current, &mut gen);
        self.rng_state = rng;
        res
    }

    fn prev_shuffle_index(&mut self, current: usize) -> Option<usize> {
        let queue_len = self.queue.len();
        let mut rng = self.rng_state;
        let mut gen = || next_xorshift64(&mut rng);
        let res = self.shuffle.prev(queue_len, current, &mut gen);
        self.rng_state = rng;
        res
    }

    fn combined_playlists(&self) -> Vec<PlaylistSummary> {
        if !self.online_playlists.is_empty() {
            self.online_playlists.clone()
        } else {
            let ids: Vec<String> = self.local_tracks.iter().map(|t| t.id.clone()).collect();
            vec![local_default_playlist(ids)]
        }
    }

    fn total_favorites_count(&self) -> usize {
        if self.auth_record.is_some() {
            self.favorites_tracks.len()
        } else {
            self.local_tracks.iter().filter(|t| t.liked).count()
        }
    }

    fn snapshot(
        &self,
        live_pos_ms: Option<u64>,
        position_seq: u64,
        audio_pipeline: AudioPipelineInfo,
    ) -> AppSnapshot {
        let current = self.current_track();
        let duration_ms = current.map(|t| t.duration_ms).unwrap_or(0);
        let position_ms = live_pos_ms.unwrap_or(self.position_ms);
        let clamped_pos = if duration_ms > 0 {
            position_ms.min(duration_ms)
        } else {
            position_ms
        };

        AppSnapshot {
            status: self.status,
            play_mode: self.play_mode,
            quality: self.quality,
            volume: self.volume,
            current_track_id: current.map(|t| t.id.clone()),
            current_index: self.current_index,
            position_ms: clamped_pos,
            position_seq,
            duration_ms,
            queue: self.queue.clone(),
            playlists: self.combined_playlists(),
            local_tracks_count: self.local_tracks.len(),
            favorites_count: self.total_favorites_count(),
            liked_song_mids: self.liked_song_mids.iter().cloned().collect(),
            downloaded_song_mids: self.downloaded_song_mids.iter().cloned().collect(),
            theme: self.theme,
            active_route: self.active_route.clone(),
            is_maximized: self.is_maximized,
            audio_pipeline,
            auth: AuthStateSnapshot {
                logged_in: self.auth_record.is_some(),
                validating: self.auth_validating,
                profile: self
                    .auth_record
                    .as_ref()
                    .map(StoredCredentialRecord::to_user_profile),
                notice: self.auth_notice.clone(),
            },
            cover_palette: self.cover_palette.clone(),
            show_lyric_trans: self.show_lyric_trans,
            show_lyric_roma: self.show_lyric_roma,
            network_proxy: self.network_proxy.clone(),
            loudness_norm: self.loudness_norm,
            track_fade: self.track_fade,
            show_chorus_marker: self.show_chorus_marker,
            global_hotkeys: self.global_hotkeys.clone(),
            active_radio: self.active_radio.clone(),
            roam_discovery_mode: self.roam_discovery_mode,
            radio_feedback_stats: self.radio_feedback_stats,
        }
    }
}

/// Rust 后端全局唯一事实来源（Single Source of Truth）
#[derive(Clone)]
pub struct AppState {
    inner: Arc<RwLock<InnerAppState>>,
    engine: Arc<RwLock<Option<AudioEngineHandle>>>,
    storage: Arc<RwLock<Option<StorageDb>>>,
    is_quitting: Arc<AtomicBool>,
    is_creating_window: Arc<AtomicBool>,
    is_minimized_low_mem: Arc<AtomicBool>,
    playback_request_token: Arc<AtomicU64>,
    visual_lyric_token: Arc<AtomicU64>,
    is_indexing_memberships: Arc<AtomicBool>,
    is_refilling_radio: Arc<AtomicBool>,
    /// 用户快速连点“下一首”撞到漫游队尾时置 true，待在途/新拉取批次落盘后立即顺延起播首曲
    autoplay_on_refill_ready: Arc<AtomicBool>,
    /// 并发凭证续期异步互斥锁（避免多请求同时遇到过期凭证重复触发刷新）
    refresh_mutex: Arc<tokio::sync::Mutex<()>>,
    last_refresh_epoch_ms: Arc<AtomicU64>,
    /// 歌单/红心写操作防连点在途锁（按 `fav:{mid}` / `pl:{dir_id}:{mid}` 去重，避免连点触发并发重复删歌）
    in_flight_writes: Arc<Mutex<HashSet<String>>>,
}

pub struct PlaylistWriteLockGuard {
    key: String,
    set: Arc<Mutex<HashSet<String>>>,
}

impl Drop for PlaylistWriteLockGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock() {
            guard.remove(&self.key);
        }
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

impl AppState {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(InnerAppState::new())),
            engine: Arc::new(RwLock::new(None)),
            storage: Arc::new(RwLock::new(None)),
            is_quitting: Arc::new(AtomicBool::new(false)),
            is_creating_window: Arc::new(AtomicBool::new(false)),
            is_minimized_low_mem: Arc::new(AtomicBool::new(false)),
            playback_request_token: Arc::new(AtomicU64::new(1)),
            visual_lyric_token: Arc::new(AtomicU64::new(1)),
            is_indexing_memberships: Arc::new(AtomicBool::new(false)),
            is_refilling_radio: Arc::new(AtomicBool::new(false)),
            autoplay_on_refill_ready: Arc::new(AtomicBool::new(false)),
            refresh_mutex: Arc::new(tokio::sync::Mutex::new(())),
            last_refresh_epoch_ms: Arc::new(AtomicU64::new(0)),
            in_flight_writes: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// 尝试获取单曲/歌单写操作在途锁；若同一目标已有写请求在进行中则返回 `None` 拦截连点
    pub fn try_acquire_write_lock(&self, key: String) -> Option<PlaylistWriteLockGuard> {
        let mut guard = self
            .in_flight_writes
            .lock()
            .expect("in_flight_writes Mutex poisoned");
        if guard.insert(key.clone()) {
            Some(PlaylistWriteLockGuard {
                key,
                set: Arc::clone(&self.in_flight_writes),
            })
        } else {
            None
        }
    }

    /// 串行化静默凭证续期（带 30 秒合并窗口，严禁任何 `std::sync` 锁跨越 `.await`）
    pub async fn refresh_credential_serialized(
        &self,
        api_client: &QqMusicClient,
        force: bool,
    ) -> Result<Credential, String> {
        let _lock = self.refresh_mutex.lock().await;
        let now_ms = current_unix_ms();
        let prev_ms = self.last_refresh_epoch_ms.load(Ordering::Acquire);
        if !force && now_ms.saturating_sub(prev_ms) < 30_000 {
            if let Some(cred) = self.current_credential() {
                if cred.has_key() {
                    return Ok(cred);
                }
            }
        }

        let current = self
            .current_credential()
            .ok_or_else(|| "当前未登录任何账号".to_string())?;
        if !current.can_refresh() {
            return Err("当前凭证缺少续期密钥，请重新扫码登录".to_string());
        }

        let refreshed = api_client.refresh_credential(&current).await?;
        if let Some(storage) = self.storage() {
            self.update_refreshed_credential(refreshed.clone(), &storage);
        }
        self.last_refresh_epoch_ms
            .store(current_unix_ms(), Ordering::Release);
        eprintln!("[auth] serialized credential refresh succeeded");
        Ok(refreshed)
    }

    pub fn recent_roam_mids_set(&self) -> HashSet<String> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .roam_seen_mids
            .clone()
    }

    pub fn record_roam_mids(&self, mids: impl IntoIterator<Item = String>) {
        let mut to_persist = Vec::new();
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            for mid in mids {
                let trimmed = mid.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if guard.roam_seen_mids.insert(trimmed.to_string()) {
                    to_persist.push(trimmed.to_string());
                } else {
                    // 刷新已存在记录的时间戳
                    to_persist.push(trimmed.to_string());
                }
            }
        }
        if !to_persist.is_empty() {
            if let Some(db) = self.storage() {
                let _ = db.record_radio_seen_mids(&to_persist);
            }
        }
    }

    pub fn record_roam_tracks(&self, tracks: &[TrackSummary]) {
        self.record_roam_mids(
            tracks
                .iter()
                .filter_map(|t| t.song_mid.clone())
                .filter(|m| !m.trim().is_empty()),
        );
    }

    pub fn used_seed_ids_set(&self) -> HashSet<u64> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .used_seed_ids
            .clone()
    }

    pub fn record_used_seed_ids(&self, seeds: &[u64]) {
        if seeds.is_empty() {
            return;
        }
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        for &sid in seeds {
            if sid > 0 {
                guard.used_seed_ids.insert(sid);
            }
        }
    }

    /// 从最近播放记录中抽取候选扩散种子 `song_id`（优先在线曲目，供未使用种子多源扩池）
    pub fn sample_recent_play_seed_ids(&self, max_count: usize) -> Vec<u64> {
        let Some(db) = self.storage() else {
            return Vec::new();
        };
        let Ok(recent) = db.load_recent_plays(40) else {
            return Vec::new();
        };
        let mut ids = Vec::with_capacity(max_count);
        for t in recent {
            if let Some(sid) = t.song_id.filter(|&v| v > 0) {
                if !ids.contains(&sid) {
                    ids.push(sid);
                    if ids.len() >= max_count {
                        break;
                    }
                }
            }
        }
        ids
    }

    /// 随机抽取 1~3 首用户“我喜欢”或当前在播曲目的数字 `song_id`，供 `GetRadarSong.EntranceSongs` 与 `GetSimilarSongs` 增强个性化
    pub fn sample_seed_song_ids(&self, max_count: usize) -> Vec<u64> {
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        let mut pool: Vec<u64> = guard
            .favorites_tracks
            .iter()
            .filter_map(|t| t.song_id)
            .filter(|&id| id > 0)
            .collect();

        if pool.is_empty() {
            if let Some(cur_id) = guard.current_track().and_then(|t| t.song_id).filter(|&id| id > 0) {
                pool.push(cur_id);
            }
            for t in &guard.queue {
                if let Some(id) = t.song_id.filter(|&v| v > 0) {
                    if !pool.contains(&id) {
                        pool.push(id);
                    }
                }
            }
        }

        if pool.is_empty() || max_count == 0 {
            return Vec::new();
        }

        let target = max_count.min(pool.len());
        let mut chosen = Vec::with_capacity(target);
        for _ in 0..target {
            let idx = (guard.next_pseudo_random() as usize) % pool.len();
            chosen.push(pool.swap_remove(idx));
        }
        chosen
    }

    pub fn roam_discovery_mode(&self) -> RoamDiscoveryMode {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .roam_discovery_mode
    }

    pub fn set_roam_discovery_mode(
        &self,
        mode: RoamDiscoveryMode,
        app: &AppHandle,
    ) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.roam_discovery_mode = mode;
        }
        if let Some(db) = self.storage() {
            let _ = db.save_roam_discovery_mode(mode);
        }
        self.emit_state_changed(app)
    }

    pub fn load_roam_feedback_profile(&self) -> RadioFeedbackProfile {
        self.storage()
            .and_then(|db| db.load_radio_feedback_profile().ok())
            .unwrap_or_default()
    }

    pub fn recent_negative_artists_set(&self) -> HashSet<String> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .recent_negative_artists
            .iter()
            .cloned()
            .collect()
    }

    /// 供 `Balanced`（均衡漫游：约 80% 新歌 + 20% 熟歌）随机抽取少量未屏蔽红心曲目
    pub fn sample_familiar_tracks(&self, max_count: usize) -> Vec<TrackSummary> {
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        let mut pool: Vec<TrackSummary> = guard
            .favorites_tracks
            .iter()
            .filter(|t| t.source_kind == TrackSourceKind::Online && t.song_mid.is_some())
            .cloned()
            .collect();
        if pool.is_empty() || max_count == 0 {
            return Vec::new();
        }
        let take_n = max_count.min(pool.len());
        let mut out = Vec::with_capacity(take_n);
        for _ in 0..take_n {
            let idx = (guard.next_pseudo_random() as usize) % pool.len();
            out.push(pool.swap_remove(idx));
        }
        out
    }

    fn refresh_feedback_stats_cache(&self) {
        if let Some(db) = self.storage() {
            if let Ok(stats) = db.load_radio_feedback_stats() {
                let mut guard = self.inner.write().expect("AppState RwLock poisoned");
                guard.radio_feedback_stats = stats;
            }
        }
    }

    fn push_negative_artist_keys(guard: &mut InnerAppState, track: &TrackSummary) {
        if let Some(smid) = track
            .singer_mid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let key = format!("mid:{smid}");
            if !guard.recent_negative_artists.iter().any(|k| k == &key) {
                if guard.recent_negative_artists.len() >= 10 {
                    guard.recent_negative_artists.pop_front();
                }
                guard.recent_negative_artists.push_back(key);
            }
        }
        let norm = normalize_artist_key(&track.artist);
        if !norm.is_empty() {
            let key = format!("name:{norm}");
            if !guard.recent_negative_artists.iter().any(|k| k == &key) {
                if guard.recent_negative_artists.len() >= 10 {
                    guard.recent_negative_artists.pop_front();
                }
                guard.recent_negative_artists.push_back(key);
            }
        }
    }

    /// 纯 Rust 实时听歌行为结算（托盘后台与全局快捷键 `Ctrl+Alt+→` 100% 生效）。
    /// 返回 `true` 表示私人漫游/电台触发了“连续 2 次负反馈 -> 立即换一批换风”。
    fn settle_current_track_feedback(&self, is_eof: bool, is_user_next: bool) -> bool {
        let listened_ms = self
            .engine()
            .map(|e| e.live_listened_ms())
            .unwrap_or(0);

        let candidate = {
            let guard = self.inner.read().expect("AppState RwLock poisoned");
            if guard.loaded_track_id.is_none()
                || guard.active_playback_session_id == 0
                || guard.feedback_settled_session_id == guard.active_playback_session_id
            {
                None
            } else {
                guard
                    .current_track()
                    .filter(|t| t.source_kind == TrackSourceKind::Online && t.song_mid.is_some())
                    .map(|t| (t.clone(), guard.active_playback_session_id))
            }
        };

        let Some((track, session_id)) = candidate else {
            return false;
        };

        let Some(action) =
            classify_listening_feedback(listened_ms, track.duration_ms, is_eof, is_user_next)
        else {
            return false;
        };

        let Some(ref song_mid) = track.song_mid else {
            return false;
        };

        if let Some(db) = self.storage() {
            let _ = db.record_radio_feedback_event(
                song_mid,
                track.song_id,
                &track.title,
                &track.artist,
                track.singer_mid.as_deref(),
                action,
                listened_ms,
                track.duration_ms,
            );
        }

        let (should_pivot, streak) = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.feedback_settled_session_id = session_id;
            match action {
                RadioFeedbackAction::Complete => {
                    guard.consecutive_negative_count = 0;
                    (false, 0)
                }
                RadioFeedbackAction::QuickSkip => {
                    guard.consecutive_negative_count =
                        guard.consecutive_negative_count.saturating_add(1);
                    Self::push_negative_artist_keys(&mut guard, &track);
                    let pivot =
                        guard.active_radio.is_some() && guard.consecutive_negative_count >= 2;
                    (pivot, guard.consecutive_negative_count)
                }
                _ => (false, guard.consecutive_negative_count),
            }
        };

        self.refresh_feedback_stats_cache();

        match action {
            RadioFeedbackAction::Complete => {
                eprintln!(
                    "[radio/feedback] complete 《{}》 listened={}ms/{}ms (+3.0)",
                    track.title, listened_ms, track.duration_ms
                );
            }
            RadioFeedbackAction::QuickSkip => {
                eprintln!(
                    "[radio/feedback] quick_skip 《{}》 listened={}ms/{}ms streak={} (-2.5)",
                    track.title, listened_ms, track.duration_ms, streak
                );
            }
            _ => {}
        }

        should_pivot
    }

    pub fn attach_engine(&self, handle: AudioEngineHandle) {
        let mut guard = self.engine.write().expect("AudioEngine RwLock poisoned");
        *guard = Some(handle);
    }

    fn engine(&self) -> Option<AudioEngineHandle> {
        self.engine
            .read()
            .expect("AudioEngine RwLock poisoned")
            .clone()
    }

    pub fn attach_storage(&self, db: StorageDb) {
        let mut guard = self.storage.write().expect("StorageDb RwLock poisoned");
        *guard = Some(db);
    }

    fn storage(&self) -> Option<StorageDb> {
        self.storage
            .read()
            .expect("StorageDb RwLock poisoned")
            .clone()
    }

    /// 启动时从 SQLite 水合偏好设置、本地曲库与已保存的登录凭证
    pub fn hydrate_from_storage(
        &self,
        prefs: PersistedPreferences,
        local_tracks: Vec<TrackSummary>,
        saved_cred: Option<StoredCredentialRecord>,
    ) {
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");

        if let Some(theme) = prefs.theme {
            guard.theme = theme;
        }
        if let Some(volume) = prefs.volume {
            guard.volume = volume.clamp(0.0, 1.0);
        }
        if let Some(play_mode) = prefs.play_mode {
            guard.play_mode = play_mode;
        }
        if let Some(quality) = prefs.quality {
            guard.quality = quality;
        }
        if let Some(geo) = prefs.window_geometry {
            guard.window_geometry = Some(geo);
            guard.is_maximized = geo.maximized;
        }
        if let Some(show_trans) = prefs.show_lyric_trans {
            guard.show_lyric_trans = show_trans;
        }
        if let Some(show_roma) = prefs.show_lyric_roma {
            guard.show_lyric_roma = show_roma;
        }
        if let Some(proxy) = prefs.network_proxy {
            guard.network_proxy = proxy;
        }
        if let Some(loudness) = prefs.loudness_norm {
            guard.loudness_norm = loudness.sanitized();
        }
        if let Some(fade) = prefs.track_fade {
            guard.track_fade = fade.sanitized();
        }
        if let Some(show_chorus) = prefs.show_chorus_marker {
            guard.show_chorus_marker = show_chorus;
        }
        if let Some(mode) = prefs.roam_discovery_mode {
            guard.roam_discovery_mode = mode;
        }

        let liked_set: HashSet<String> = prefs.liked_track_ids.into_iter().collect();
        guard.local_liked_ids = liked_set.clone();

        for mut track in local_tracks {
            track.liked = liked_set.contains(&track.id);
            if !guard.local_tracks.iter().any(|t| t.id == track.id) {
                guard.local_tracks.push(track.clone());
            }
            if !guard.queue.iter().any(|t| t.id == track.id) {
                guard.queue.push(track);
            }
        }
        if guard.play_mode == PlayMode::Shuffle && guard.active_radio.is_none() {
            let anchor = guard.current_index;
            guard.rebuild_shuffle(anchor, None);
        }

        if let Some(record) = saved_cred {
            guard.auth_record = Some(record);
            guard.auth_validating = true;
            guard.auth_notice = None;
        }

        if let Some(db) = self.storage() {
            guard.downloaded_song_mids = db.list_downloaded_song_mids().into_iter().collect();
            guard.playlist_memberships = db.load_all_playlist_memberships().unwrap_or_default();
            guard.radio_feedback_stats = db.load_radio_feedback_stats().unwrap_or_default();
            guard.roam_seen_mids = db.load_radio_seen_mids().unwrap_or_default();
        }
    }

    pub fn current_quality(&self) -> QualityLevel {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .quality
    }

    pub fn refresh_downloaded_mids(&self, app: &AppHandle) {
        if let Some(db) = self.storage() {
            let mids: HashSet<String> = db.list_downloaded_song_mids().into_iter().collect();
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.downloaded_song_mids = mids;
        }
        self.emit_state_changed(app);
    }

    pub fn update_refreshed_credential(&self, refreshed: Credential, storage: &StorageDb) {
        let updated_record = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if let Some(ref mut rec) = guard.auth_record {
                rec.credential = refreshed;
                Some(rec.clone())
            } else {
                None
            }
        };
        if let Some(rec) = updated_record {
            let _ = storage.save_credential(&rec);
        }
    }

    pub fn initial_volume(&self) -> f32 {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .volume
    }

    pub fn current_credential(&self) -> Option<Credential> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .auth_record
            .as_ref()
            .map(|r| r.credential.clone())
    }

    pub fn liked_song_mids_set(&self) -> HashSet<String> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .liked_song_mids
            .clone()
    }

    pub fn local_tracks(&self) -> Vec<TrackSummary> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .local_tracks
            .clone()
    }

    pub fn favorites_tracks(&self) -> Vec<TrackSummary> {
        let guard = self.inner.read().expect("AppState RwLock poisoned");
        let db = self.storage();
        if guard.auth_record.is_some() {
            guard
                .favorites_tracks
                .iter()
                .cloned()
                .map(|mut t| {
                    if let (Some(ref d), Some(ref mid)) = (&db, &t.song_mid) {
                        t.is_cached = d.is_song_mid_cached(mid);
                    }
                    t
                })
                .collect()
        } else {
            guard
                .local_tracks
                .iter()
                .filter(|t| t.liked)
                .cloned()
                .collect()
        }
    }

    pub fn apply_user_library(&self, data: UserLibrarySyncData, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.favorites_disstid = data.favorites_disstid;
            guard.liked_song_mids = data
                .favorites_tracks
                .iter()
                .filter_map(|t| t.song_mid.clone())
                .collect();
            guard.favorites_tracks = data.favorites_tracks;

            let mut playlists = data.created_playlists;
            playlists.extend(data.collected_playlists);
            guard.online_playlists = playlists;

            let liked_mids = guard.liked_song_mids.clone();
            for track in &mut guard.queue {
                if let Some(ref mid) = track.song_mid {
                    track.liked = liked_mids.contains(mid);
                }
            }
        }
        self.emit_state_changed(app)
    }

    pub fn favorites_disstid(&self) -> Option<String> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .favorites_disstid
            .clone()
    }

    pub fn set_authenticated(&self, record: StoredCredentialRecord, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.auth_record = Some(record);
            guard.auth_validating = false;
            guard.auth_notice = None;
        }
        self.emit_state_changed(app)
    }

    pub fn set_auth_validating(&self, validating: bool, app: &AppHandle) {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.auth_validating = validating;
        }
        self.emit_state_changed(app);
    }

    pub fn clear_authenticated(&self, notice: Option<String>, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.auth_record = None;
            guard.auth_validating = false;
            guard.auth_notice = notice;
            guard.online_playlists.clear();
            guard.favorites_disstid = None;
            guard.favorites_tracks.clear();
            guard.liked_song_mids.clear();
            guard.playlist_memberships.clear();
            for track in &mut guard.queue {
                if track.source_kind == TrackSourceKind::Online {
                    track.liked = false;
                }
            }
        }
        if let Some(db) = self.storage() {
            let _ = db.clear_credential();
            let _ = db.clear_all_playlist_memberships();
        }
        self.emit_state_changed(app)
    }

    pub fn current_lyric(&self) -> Option<LyricDocument> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .current_lyric
            .clone()
    }

    pub fn set_lyric_prefs(
        &self,
        show_trans: bool,
        show_roma: bool,
        app: &AppHandle,
    ) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.show_lyric_trans = show_trans;
            guard.show_lyric_roma = show_roma;
        }
        if let Some(db) = self.storage() {
            let _ = db.save_lyric_prefs(show_trans, show_roma);
        }
        self.emit_state_changed(app)
    }

    pub fn set_network_proxy(
        &self,
        config: NetworkProxyConfig,
        app: &AppHandle,
    ) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.network_proxy = config.clone();
        }
        if let Some(db) = self.storage() {
            let _ = db.save_network_proxy(&config);
        }
        self.emit_state_changed(app)
    }

    pub fn init_global_hotkeys_state(&self, hotkeys: GlobalHotkeysState) {
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        guard.global_hotkeys = hotkeys;
    }

    pub fn set_global_hotkeys_state(
        &self,
        hotkeys: GlobalHotkeysState,
        app: &AppHandle,
    ) -> AppSnapshot {
        let enabled = hotkeys.enabled;
        let bindings = hotkeys.bindings.clone();
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.global_hotkeys = hotkeys;
        }
        if let Some(db) = self.storage() {
            let _ = db.save_global_hotkeys_enabled(enabled);
            let _ = db.save_global_hotkeys_bindings(&bindings);
        }
        self.emit_state_changed(app)
    }

    pub fn emit_lyric_changed(&self, app: &AppHandle, doc: Option<&LyricDocument>) {
        if app.get_webview_window("main").is_none() {
            return;
        }
        if let Err(err) = app.emit(EVENT_LYRIC_CHANGED, &doc) {
            eprintln!("[state] failed to emit {EVENT_LYRIC_CHANGED}: {err}");
        }
    }

    /// 供前端重建窗口或首次打开全屏播放页时兜底拉取当前曲目歌词与封面调色板
    pub fn ensure_current_track_lyric_loaded(&self, app: &AppHandle) {
        let track_opt = {
            let guard = self.inner.read().expect("AppState RwLock poisoned");
            let current = guard.current_track().cloned();
            match (current, guard.current_lyric.as_ref()) {
                (Some(track), Some(existing)) if existing.track_id == track.id => None,
                (Some(track), _) => Some(track),
                (None, _) => None,
            }
        };
        if let Some(track) = track_opt {
            self.trigger_track_visuals_and_lyric(app, track, false);
        }
    }

    /// 切歌时并行异步解析封面主色调（~数毫秒）与 QRC/LRC 逐字歌词，绝不阻塞音频管线
    fn trigger_track_visuals_and_lyric(
        &self,
        app: &AppHandle,
        track: TrackSummary,
        skip_if_same_track: bool,
    ) {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if skip_if_same_track {
                if let Some(ref existing) = guard.current_lyric {
                    if existing.track_id == track.id {
                        return;
                    }
                }
            }
            guard.cover_palette = CoverPalette::from_fallback_accents(
                &track.cover_accent,
                &track.cover_accent_secondary,
            );
            guard.current_lyric = None;
        }
        self.emit_lyric_changed(app, None);

        let token = self.visual_lyric_token.fetch_add(1, Ordering::AcqRel) + 1;
        let Some(api_client) = app.try_state::<QqMusicClient>() else {
            return;
        };
        let Some(storage) = self.storage() else {
            return;
        };

        // 0. 立即同步曲目元数据到 Windows SMTC（已缓存封面即时显示，未缓存封面由异步任务补齐）
        if let Some(mc) = app.try_state::<MediaControlsHandle>() {
            let cached_cover = existing_cached_cover_path(&storage, &track);
            {
                let mut guard = self.inner.write().expect("AppState RwLock poisoned");
                guard.last_smtc_track_id = Some(track.id.clone());
            }
            mc.update_track(SmtcTrackMeta {
                track_id: track.id.clone(),
                title: track.title.clone(),
                artist: track.artist.clone(),
                album: track.album.clone(),
                duration_ms: track.duration_ms,
                cover_path: cached_cover.clone(),
            });

            if cached_cover.is_none() {
                let app_handle = app.clone();
                let state = self.clone();
                let api = api_client.inner().clone();
                let db = storage.clone();
                let track_for_cover = track.clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(path) =
                        ensure_cover_file_for_smtc(&api, &db, &track_for_cover).await
                    {
                        if state.visual_lyric_token.load(Ordering::Acquire) != token
                            || state.is_quitting()
                        {
                            return;
                        }
                        if let Some(mc_inner) = app_handle.try_state::<MediaControlsHandle>() {
                            mc_inner.update_cover(track_for_cover.id, path);
                        }
                    }
                });
            }
        }

        // 1. 封面调色板提取任务（极快返回，驱动全屏 1.2s 平滑渐变背景）
        {
            let app_handle = app.clone();
            let state = self.clone();
            let api = api_client.inner().clone();
            let db = storage.clone();
            let track_for_palette = track.clone();
            tauri::async_runtime::spawn(async move {
                let palette = resolve_palette_for_track(&api, &db, &track_for_palette).await;
                if state.visual_lyric_token.load(Ordering::Acquire) != token || state.is_quitting() {
                    return;
                }
                let changed = {
                    let mut guard = state.inner.write().expect("AppState RwLock poisoned");
                    if guard.cover_palette != palette {
                        guard.cover_palette = palette;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    state.emit_state_changed(&app_handle);
                }
            });
        }

        // 2. QRC/LRC 歌词异步拉取与纯 Rust 解密任务
        {
            let app_handle = app.clone();
            let state = self.clone();
            let api = api_client.inner().clone();
            let db = storage;
            let cred = self.current_credential();
            tauri::async_runtime::spawn(async move {
                let doc = fetch_lyrics_for_track(&api, cred.as_ref(), &db, &track).await;
                if state.visual_lyric_token.load(Ordering::Acquire) != token || state.is_quitting() {
                    return;
                }
                {
                    let mut guard = state.inner.write().expect("AppState RwLock poisoned");
                    guard.current_lyric = Some(doc.clone());
                }
                state.emit_lyric_changed(&app_handle, Some(&doc));
            });
        }
    }

    /* ==================== 自建歌单曲目归属索引（O(1) 明暗高亮判断） ==================== */

    pub fn playlist_memberships_for_song(&self, song_mid: &str) -> Vec<i64> {
        let trimmed = song_mid.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let guard = self.inner.read().expect("AppState RwLock poisoned");
        let mut dir_ids: Vec<i64> = guard
            .playlist_memberships
            .iter()
            .filter_map(|(&dir_id, mids)| mids.contains(trimmed).then_some(dir_id))
            .collect();
        dir_ids.sort_unstable();
        dir_ids
    }

    pub fn set_playlist_membership(&self, dir_id: i64, song_mids: HashSet<String>) {
        if let Some(db) = self.storage() {
            let _ = db.replace_playlist_membership(dir_id, &song_mids);
        }
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        guard.playlist_memberships.insert(dir_id, song_mids);
    }

    pub fn mark_song_in_playlist(&self, dir_id: i64, song_mid: &str, present: bool) {
        let trimmed = song_mid.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(db) = self.storage() {
            if present {
                let _ = db.add_playlist_membership(dir_id, trimmed);
            } else {
                let _ = db.remove_playlist_membership(dir_id, trimmed);
            }
        }
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        let entry = guard.playlist_memberships.entry(dir_id).or_default();
        if present {
            entry.insert(trimmed.to_string());
        } else {
            entry.remove(trimmed);
        }
    }

    pub fn owned_playlist_dir_id(&self, playlist_id: &str) -> Option<i64> {
        let guard = self.inner.read().expect("AppState RwLock poisoned");
        guard
            .online_playlists
            .iter()
            .find(|p| !p.is_collected && !p.is_favorites_dir && p.id == playlist_id)
            .and_then(|p| p.dir_id)
    }

    pub fn owned_playlist_id_by_dir_id(&self, dir_id: i64) -> Option<String> {
        let guard = self.inner.read().expect("AppState RwLock poisoned");
        guard
            .online_playlists
            .iter()
            .find(|p| !p.is_collected && !p.is_favorites_dir && p.dir_id == Some(dir_id))
            .map(|p| p.id.clone())
    }

    pub fn created_playlists_for_indexing(&self) -> Vec<(String, i64, usize)> {
        let guard = self.inner.read().expect("AppState RwLock poisoned");
        guard
            .online_playlists
            .iter()
            .filter(|p| !p.is_collected && !p.is_favorites_dir)
            .filter_map(|p| p.dir_id.map(|dir_id| (p.id.clone(), dir_id, p.track_count)))
            .collect()
    }

    pub fn playlist_membership_count(&self, dir_id: i64) -> Option<usize> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .playlist_memberships
            .get(&dir_id)
            .map(HashSet::len)
    }

    pub fn try_begin_membership_indexing(&self) -> bool {
        self.is_indexing_memberships
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn end_membership_indexing(&self) {
        self.is_indexing_memberships.store(false, Ordering::SeqCst);
    }

    pub fn snapshot(&self) -> AppSnapshot {
        let engine = self.engine();
        let pipeline = engine
            .as_ref()
            .map(|e| e.pipeline_info())
            .unwrap_or_default();

        let guard = self.inner.read().expect("AppState RwLock poisoned");
        let (live_pos, seq) = if let Some(ref eng) = engine {
            if guard.loaded_track_id.is_some() {
                let (pos, s) = eng.live_position_with_seq();
                (Some(pos), s)
            } else {
                (None, eng.current_position_seq())
            }
        } else {
            (None, 0)
        };
        guard.snapshot(live_pos, seq, pipeline)
    }

    pub fn current_track_id(&self) -> Option<String> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .current_track()
            .map(|t| t.id.clone())
    }

    pub fn sync_live_position(&self, position_ms: u64) {
        if let Ok(mut guard) = self.inner.write() {
            guard.position_ms = position_ms;
        }
    }

    pub fn update_track_duration_if_missing(
        &self,
        track_id: &str,
        duration_ms: u64,
        app: &AppHandle,
    ) {
        let updated = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if let Some(track) = guard.queue.iter_mut().find(|t| t.id == track_id) {
                if track.duration_ms == 0 && duration_ms > 0 {
                    track.duration_ms = duration_ms;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if updated {
            self.emit_state_changed(app);
        }
    }

    pub fn emit_toast(&self, app: &AppHandle, kind: &'static str, message: impl Into<String>) {
        if app.get_webview_window("main").is_none() {
            return;
        }
        let _ = app.emit(
            EVENT_APP_TOAST,
            &ToastPayload {
                kind,
                message: message.into(),
                action_label: None,
                action_type: None,
                action_payload: None,
                duration_ms: None,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn emit_action_toast(
        &self,
        app: &AppHandle,
        kind: &'static str,
        message: impl Into<String>,
        action_label: impl Into<String>,
        action_type: impl Into<String>,
        action_payload: impl Into<String>,
        duration_ms: u64,
    ) {
        if app.get_webview_window("main").is_none() {
            return;
        }
        let _ = app.emit(
            EVENT_APP_TOAST,
            &ToastPayload {
                kind,
                message: message.into(),
                action_label: Some(action_label.into()),
                action_type: Some(action_type.into()),
                action_payload: Some(action_payload.into()),
                duration_ms: Some(duration_ms),
            },
        );
    }

    pub fn is_quitting(&self) -> bool {
        self.is_quitting.load(Ordering::SeqCst)
    }

    pub fn mark_quitting(&self) {
        self.is_quitting.store(true, Ordering::SeqCst);
        self.playback_request_token.fetch_add(1, Ordering::AcqRel);
        self.visual_lyric_token.fetch_add(1, Ordering::AcqRel);
        if let Some(engine) = self.engine() {
            engine.shutdown();
        }
    }

    pub fn try_begin_window_creation(&self) -> bool {
        self.is_creating_window
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn end_window_creation(&self) {
        self.is_creating_window.store(false, Ordering::SeqCst);
    }

    pub fn set_minimized_low_mem(&self, low_mem: bool) -> bool {
        self.is_minimized_low_mem.swap(low_mem, Ordering::SeqCst)
    }

    pub fn reset_minimized_low_mem(&self) {
        self.is_minimized_low_mem.store(false, Ordering::SeqCst);
    }

    pub fn save_window_geometry(&self, geometry: WindowGeometry) {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.window_geometry = Some(geometry);
            guard.is_maximized = geometry.maximized;
        }
        if let Some(db) = self.storage() {
            let _ = db.save_window_geometry(geometry);
        }
    }

    pub fn window_geometry(&self) -> Option<WindowGeometry> {
        self.inner
            .read()
            .expect("AppState RwLock poisoned")
            .window_geometry
    }

    pub fn set_is_maximized(&self, maximized: bool, app: &AppHandle) {
        let changed = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if guard.is_maximized != maximized {
                guard.is_maximized = maximized;
                true
            } else {
                false
            }
        };
        if changed {
            self.emit_state_changed(app);
        }
    }

    pub fn emit_state_changed(&self, app: &AppHandle) -> AppSnapshot {
        let snapshot = self.snapshot();
        crate::platform::tray::sync_tray_state(app, &snapshot);

        // 同步 Windows SMTC 播放状态与时间轴（无论主窗口是否存在均生效）
        if let Some(mc) = app.try_state::<MediaControlsHandle>() {
            if let Some(track) = snapshot
                .current_index
                .and_then(|idx| snapshot.queue.get(idx))
            {
                let need_meta_push = {
                    let mut guard = self.inner.write().expect("AppState RwLock poisoned");
                    if guard.last_smtc_track_id.as_deref() != Some(track.id.as_str()) {
                        guard.last_smtc_track_id = Some(track.id.clone());
                        true
                    } else {
                        false
                    }
                };
                if need_meta_push {
                    let cached_cover = self
                        .storage()
                        .and_then(|db| existing_cached_cover_path(&db, track));
                    mc.update_track(SmtcTrackMeta {
                        track_id: track.id.clone(),
                        title: track.title.clone(),
                        artist: track.artist.clone(),
                        album: track.album.clone(),
                        duration_ms: track.duration_ms,
                        cover_path: cached_cover,
                    });
                }
            }
            let has_queue = !snapshot.queue.is_empty();
            mc.update_playback(
                snapshot.status,
                snapshot.position_ms,
                snapshot.duration_ms,
                has_queue,
                has_queue,
            );
        }

        if app.get_webview_window("main").is_some() {
            if let Err(err) = app.emit(EVENT_STATE_CHANGED, &snapshot) {
                eprintln!("[state] failed to emit {EVENT_STATE_CHANGED}: {err}");
            }
        }

        snapshot
    }

    pub fn emit_playback_tick_payload(&self, app: &AppHandle, payload: &PlaybackTickPayload) {
        if app.get_webview_window("main").is_none() {
            return;
        }
        if let Err(err) = app.emit(EVENT_PLAYBACK_TICK, payload) {
            eprintln!("[state] failed to emit {EVENT_PLAYBACK_TICK}: {err}");
        }
    }

    pub fn emit_current_tick(&self, app: &AppHandle) {
        let snap = self.snapshot();
        self.emit_playback_tick_payload(
            app,
            &PlaybackTickPayload {
                track_id: snap.current_track_id,
                position_ms: snap.position_ms,
                duration_ms: snap.duration_ms,
                is_playing: snap.status == PlayerStatus::Playing,
                seq: snap.position_seq,
            },
        );
    }

    pub fn emit_spectrum_frame(&self, app: &AppHandle, payload: &SpectrumFramePayload) {
        if app.get_webview_window("main").is_none() {
            return;
        }
        if let Err(err) = app.emit(EVENT_SPECTRUM_FRAME, payload) {
            eprintln!("[state] failed to emit {EVENT_SPECTRUM_FRAME}: {err}");
        }
    }

    /// 统一曲目起播调度：本地/内建即时起播；在线曲目先查完整缓存秒开，未命中启动渐进式“边听边存”
    #[allow(clippy::too_many_arguments)]
    fn dispatch_track_playback(
        &self,
        app: &AppHandle,
        track: TrackSummary,
        seek_to_ms: Option<u64>,
        auto_skip_budget: u8,
        notify_quality_downgrade: bool,
        smooth_fade_out: bool,
    ) {
        let token = self.playback_request_token.fetch_add(1, Ordering::AcqRel) + 1;
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.active_playback_session_id = token;
        }

        if let Some(dl_mgr) = app.try_state::<StreamDownloadManager>() {
            dl_mgr.cancel_active();
        }

        let Some(engine) = self.engine() else {
            return;
        };

        // 记入最近播放（本地 + 在线统一持久化）
        if track.source_kind != TrackSourceKind::Builtin {
            if let Some(db) = self.storage() {
                let _ = db.record_recent_play(&track);
            }
        }

        // 切歌时并行预取封面主色调与 QRC/LRC 逐字歌词（切音质重放同曲目时不重复闪烁）
        self.trigger_track_visuals_and_lyric(app, track.clone(), true);

        let track_fade_cfg = self
            .inner
            .read()
            .expect("AppState RwLock poisoned")
            .track_fade;
        let official_loudness = track.volume_gain.map(|gain| {
            (
                official_gain_to_lufs(gain),
                track.volume_peak.unwrap_or(0.95),
            )
        });
        let should_fade_out_prev = smooth_fade_out || track_fade_cfg.enabled;

        // 若在线曲目来自精简列表且缺少官方 `volume` 响度或高潮起始点 `chorus_start_ms`，
        // 后台非阻塞调用 `CgiGetTrackInfo` 补全并即时更新当前曲目状态与精准官方响度
        if track.source_kind == TrackSourceKind::Online
            && (track.volume_gain.is_none() || track.chorus_start_ms.is_none())
        {
            if let Some(ref song_mid) = track.song_mid {
                self.spawn_track_enrichment_backfill(
                    app,
                    token,
                    track.id.clone(),
                    song_mid.clone(),
                    track.duration_ms,
                );
            }
        }

        match track.source_kind {
            TrackSourceKind::Local => {
                if let Some(path) = track.file_path {
                    engine.load_and_play(
                        AudioSource::LocalFile(PathBuf::from(path)),
                        track.id,
                        true,
                        official_loudness,
                        should_fade_out_prev,
                    );
                    if let Some(ms) = seek_to_ms {
                        engine.seek(ms);
                    }
                }
            }
            TrackSourceKind::Builtin => {
                let source = AudioSource::BuiltInTestTone {
                    duration_secs: ((track.duration_ms / 1_000) as u32).max(24),
                    sample_rate: track.sample_rate.unwrap_or(48_000),
                };
                engine.load_and_play(source, track.id, true, official_loudness, should_fade_out_prev);
                if let Some(ms) = seek_to_ms {
                    engine.seek(ms);
                }
            }
            TrackSourceKind::Online => {
                let requested_quality = self
                    .inner
                    .read()
                    .expect("AppState RwLock poisoned")
                    .quality;

                // 若当前已命中完整本地缓存，零网络请求秒开
                if let (Some(ref song_mid), Some(db)) = (&track.song_mid, self.storage()) {
                    let key = audio_cache_key(song_mid, requested_quality);
                    if let Ok(Some(cached_path)) = db.get_valid_audio_cache_path(&key) {
                        self.mark_track_playback_meta(&track.id, requested_quality, true, app);
                        engine.load_and_play(
                            AudioSource::LocalFile(PathBuf::from(cached_path)),
                            track.id,
                            true,
                            official_loudness,
                            should_fade_out_prev,
                        );
                        if let Some(ms) = seek_to_ms {
                            engine.seek(ms);
                        }
                        return;
                    }
                }

                // 开启切歌渐进渐出或主动“不喜欢”时，立即对旧曲触发短促柔滑余弦渐弱（与新曲网络解析并行，零额外延迟）
                if should_fade_out_prev {
                    let fade_ms = if track_fade_cfg.enabled {
                        track_fade_cfg.switch_fade_out_ms()
                    } else {
                        180
                    };
                    engine.fade_out_for_switch(fade_ms);
                } else {
                    engine.stop();
                }
                if let Some(ms) = seek_to_ms {
                    engine.seek(ms);
                }

                let app_handle = app.clone();
                let state = self.clone();
                tauri::async_runtime::spawn(async move {
                    state
                        .resolve_and_stream_online_track(
                            app_handle,
                            track,
                            requested_quality,
                            seek_to_ms,
                            token,
                            auto_skip_budget,
                            notify_quality_downgrade,
                        )
                        .await;
                });
            }
        }
    }

    fn spawn_track_enrichment_backfill(
        &self,
        app: &AppHandle,
        token: u64,
        track_id: String,
        song_mid: String,
        duration_ms: u64,
    ) {
        let Some(api_client) = app.try_state::<QqMusicClient>() else {
            return;
        };
        let api = api_client.inner().clone();
        let cred = self.current_credential();
        let state = self.clone();
        let app_handle = app.clone();

        tauri::async_runtime::spawn(async move {
            let Some(info) = fetch_track_enrichment_info(&api, cred.as_ref(), &song_mid).await else {
                return;
            };
            if state.is_quitting() {
                return;
            }

            let valid_chorus = info
                .chorus_start_ms
                .filter(|&ms| ms > 0 && (duration_ms == 0 || ms < duration_ms));

            let mut changed = false;
            {
                let mut guard = state.inner.write().expect("AppState RwLock poisoned");
                let inner = &mut *guard;
                for list in [&mut inner.queue, &mut inner.favorites_tracks] {
                    for t in list.iter_mut() {
                        if t.id == track_id || t.song_mid.as_deref() == Some(song_mid.as_str()) {
                            if t.chorus_start_ms.is_none() && valid_chorus.is_some() {
                                t.chorus_start_ms = valid_chorus;
                                changed = true;
                            }
                            if t.volume_gain.is_none() && info.volume_gain.is_some() {
                                t.volume_gain = info.volume_gain;
                                t.volume_peak = info.volume_peak;
                                t.volume_lra = info.volume_lra;
                                changed = true;
                            }
                        }
                    }
                }
            }

            if let Some(gain) = info.volume_gain {
                let lufs = official_gain_to_lufs(gain);
                let peak = info.volume_peak.unwrap_or(0.95);
                if let Some(db) = state.storage() {
                    let _ = db.upsert_track_loudness(&track_id, lufs, peak, "official");
                }
                if state.playback_request_token.load(Ordering::Acquire) == token {
                    if let Some(engine) = state.engine() {
                        engine.update_track_official_loudness(track_id, lufs, peak);
                    }
                }
            }

            if changed {
                state.emit_state_changed(&app_handle);
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_and_stream_online_track(
        &self,
        app: AppHandle,
        track: TrackSummary,
        requested_quality: QualityLevel,
        seek_to_ms: Option<u64>,
        token: u64,
        auto_skip_budget: u8,
        notify_quality_downgrade: bool,
    ) {
        let is_stale = || {
            self.playback_request_token.load(Ordering::Acquire) != token || self.is_quitting()
        };

        let Some(song_mid) = track.song_mid.clone() else {
            self.emit_toast(&app, "warning", "该曲目缺少歌曲标识，无法播放");
            return;
        };
        let Some(api_client) = app.try_state::<QqMusicClient>() else {
            return;
        };
        let Some(storage) = self.storage() else {
            return;
        };
        let Some(dl_mgr) = app.try_state::<StreamDownloadManager>() else {
            return;
        };
        let Some(engine) = self.engine() else {
            return;
        };

        let mut cred = self.current_credential();
        if let Some(ref c) = cred {
            if c.is_near_expiry() && c.can_refresh() {
                if let Ok(refreshed) = self
                    .refresh_credential_serialized(api_client.inner(), false)
                    .await
                {
                    cred = Some(refreshed);
                }
            }
        }

        let hints = TrackQualityHints::from_track(&track);
        let first_attempt = resolve_official_media_candidates(
            api_client.inner(),
            cred.as_ref(),
            &song_mid,
            track.media_mid.as_deref(),
            requested_quality,
            hints,
        )
        .await;

        let final_attempt = match first_attempt {
            Ok(list) => Ok(list),
            Err(first_err) if first_err.auth_expired => {
                if let Some(ref c) = cred {
                    if c.can_refresh() {
                        match self
                            .refresh_credential_serialized(api_client.inner(), true)
                            .await
                        {
                            Ok(refreshed) => {
                                resolve_official_media_candidates(
                                    api_client.inner(),
                                    Some(&refreshed),
                                    &song_mid,
                                    track.media_mid.as_deref(),
                                    requested_quality,
                                    hints,
                                )
                                .await
                            }
                            Err(_) => Err(first_err),
                        }
                    } else {
                        Err(first_err)
                    }
                } else {
                    Err(first_err)
                }
            }
            Err(err) => Err(err),
        };

        let candidates = match final_attempt {
            Ok(list) => list,
            Err(err) => {
                if is_stale() {
                    return;
                }
                self.emit_toast(&app, "warning", format!("《{}》：{}", track.title, err.message));
                self.skip_or_pause_after_unplayable(&app, auto_skip_budget);
                return;
            }
        };

        if is_stale() {
            return;
        }

        let official_loudness = track.volume_gain.map(|gain| {
            (
                official_gain_to_lufs(gain),
                track.volume_peak.unwrap_or(0.95),
            )
        });

        // 若最高可用候选音质本地已命中完整缓存，零流量秒开
        if let Some(top_cand) = candidates.first() {
            let actual_key = audio_cache_key(&song_mid, top_cand.actual_quality);
            if let Ok(Some(cached_path)) = storage.get_valid_audio_cache_path(&actual_key) {
                self.mark_track_playback_meta(&track.id, top_cand.actual_quality, true, &app);
                engine.load_and_play(
                    AudioSource::LocalFile(PathBuf::from(cached_path)),
                    track.id,
                    true,
                    official_loudness,
                    false,
                );
                if let Some(ms) = seek_to_ms {
                    engine.seek(ms);
                }
                return;
            }
        }

        // 逐档探测真实 HTTP 200 可播放音频流：任一高音质遇到 CDN 404/403 自动顺延至下一档
        let (resolved, open_resp) = match open_first_playable_candidate(api_client.inner(), &candidates).await {
            Ok(pair) => pair,
            Err(err) => {
                if is_stale() {
                    return;
                }
                self.emit_toast(&app, "warning", format!("《{}》：{err}", track.title));
                self.skip_or_pause_after_unplayable(&app, auto_skip_budget);
                return;
            }
        };

        if is_stale() {
            return;
        }

        // 若顺延降级后的实际音质刚好本地已有完整缓存，放弃网络流直接本地秒开
        let actual_key = audio_cache_key(&song_mid, resolved.actual_quality);
        if let Ok(Some(cached_path)) = storage.get_valid_audio_cache_path(&actual_key) {
            drop(open_resp);
            self.mark_track_playback_meta(&track.id, resolved.actual_quality, true, &app);
            engine.load_and_play(
                AudioSource::LocalFile(PathBuf::from(cached_path)),
                track.id,
                true,
                official_loudness,
                false,
            );
            if let Some(ms) = seek_to_ms {
                engine.seek(ms);
            }
            return;
        }

        let mut track_meta_for_cache = track.clone();
        track_meta_for_cache.actual_quality = Some(resolved.actual_quality);

        // 将已验证 HTTP 200 的音频流直接送入后台渐进式“边听边存”管线
        let handle = match spawn_progressive_download(
            dl_mgr.inner(),
            storage,
            open_resp,
            song_mid,
            resolved.actual_quality,
            resolved.extension,
            Some(track_meta_for_cache),
        ) {
            Ok(h) => h,
            Err(err) => {
                if !is_stale() {
                    self.emit_toast(&app, "error", format!("创建音频缓冲失败：{err}"));
                }
                return;
            }
        };

        // 等待少量起播预缓冲（96KB 或小文件下载完成）即刻送入 Rust 音频解码管线出声
        let wait_handle = handle.clone();
        let ready = tauri::async_runtime::spawn_blocking(move || {
            wait_handle.wait_until_available(PROGRESSIVE_PREBUFFER_BYTES)
        })
        .await
        .unwrap_or(false);

        if is_stale() {
            handle.mark_cancelled();
            return;
        }

        if !ready {
            self.emit_toast(&app, "warning", format!("《{}》网络缓冲中断，请稍后重试", track.title));
            {
                let mut guard = self.inner.write().expect("AppState RwLock poisoned");
                guard.status = PlayerStatus::Paused;
            }
            self.emit_state_changed(&app);
            return;
        }

        // 仅在用户主动切换音质且当前歌曲不支持时提示；日常切歌自动降级静默更新音质徽标，绝不刷屏弹 Toast
        if resolved.downgraded && notify_quality_downgrade {
            self.emit_toast(
                &app,
                "info",
                format!(
                    "《{}》暂不支持所选音质，已自动切换为 {}",
                    track.title,
                    quality_display_label(resolved.actual_quality)
                ),
            );
        }

        self.mark_track_playback_meta(&track.id, resolved.actual_quality, false, &app);
        engine.load_and_play(
            AudioSource::ProgressiveCache(handle),
            track.id,
            true,
            official_loudness,
            false,
        );
        if let Some(ms) = seek_to_ms {
            engine.seek(ms);
        }
    }

    fn skip_or_pause_after_unplayable(&self, app: &AppHandle, auto_skip_budget: u8) {
        let queue_len = self
            .inner
            .read()
            .expect("AppState RwLock poisoned")
            .queue
            .len();
        if auto_skip_budget > 0 && queue_len > 1 {
            self.next_track_with_budget(app, true, auto_skip_budget - 1);
        } else {
            {
                let mut guard = self.inner.write().expect("AppState RwLock poisoned");
                guard.status = PlayerStatus::Paused;
            }
            self.emit_state_changed(app);
        }
    }

    fn mark_track_playback_meta(
        &self,
        track_id: &str,
        actual_quality: QualityLevel,
        is_cached: bool,
        app: &AppHandle,
    ) {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if let Some(track) = guard.queue.iter_mut().find(|t| t.id == track_id) {
                track.actual_quality = Some(actual_quality);
                if is_cached {
                    track.is_cached = true;
                }
            }
        }
        self.emit_state_changed(app);
    }

    pub fn toggle_play(&self, app: &AppHandle) -> AppSnapshot {
        enum ToggleAction {
            None,
            Dispatch(Box<TrackSummary>),
            Resume,
            Pause,
        }

        let live_pos = self.engine().map(|e| e.live_position_ms());
        let action = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if guard.queue.is_empty() {
                guard.status = PlayerStatus::Stopped;
                ToggleAction::None
            } else {
                if guard.current_index.is_none() {
                    guard.current_index = Some(0);
                    guard.position_ms = 0;
                }
                match guard.status {
                    PlayerStatus::Playing => {
                        guard.status = PlayerStatus::Paused;
                        if let Some(pos) = live_pos {
                            guard.position_ms = pos;
                        }
                        ToggleAction::Pause
                    }
                    PlayerStatus::Paused | PlayerStatus::Stopped => {
                        guard.status = PlayerStatus::Playing;
                        if let Some(track) = guard.current_track().cloned() {
                            if guard.loaded_track_id.as_deref() == Some(track.id.as_str()) {
                                ToggleAction::Resume
                            } else {
                                guard.loaded_track_id = Some(track.id.clone());
                                guard.position_ms = 0;
                                ToggleAction::Dispatch(Box::new(track))
                            }
                        } else {
                            ToggleAction::None
                        }
                    }
                }
            }
        };

        match action {
            ToggleAction::Dispatch(track) => {
                self.dispatch_track_playback(app, *track, None, 3, false, false)
            }
            ToggleAction::Resume => {
                if let Some(engine) = self.engine() {
                    engine.play();
                }
            }
            ToggleAction::Pause => {
                if let Some(engine) = self.engine() {
                    engine.pause();
                }
            }
            ToggleAction::None => {}
        }

        let snapshot = self.emit_state_changed(app);
        self.emit_current_tick(app);
        snapshot
    }

    /// 显式恢复播放（供 SMTC `Play` 媒体键回调调用，避免在已播放态误暂停）
    pub fn play_if_paused(&self, app: &AppHandle) -> AppSnapshot {
        let is_playing = self
            .inner
            .read()
            .expect("AppState RwLock poisoned")
            .status
            == PlayerStatus::Playing;
        if is_playing {
            self.snapshot()
        } else {
            self.toggle_play(app)
        }
    }

    /// 显式暂停播放（供 SMTC `Pause` 媒体键回调调用，避免在已暂停态误起播）
    pub fn pause_if_playing(&self, app: &AppHandle) -> AppSnapshot {
        let is_playing = self
            .inner
            .read()
            .expect("AppState RwLock poisoned")
            .status
            == PlayerStatus::Playing;
        if is_playing {
            self.toggle_play(app)
        } else {
            self.snapshot()
        }
    }

    /// 显式停止并归零进度（供 SMTC `Stop` 媒体键回调调用）
    pub fn stop_playback(&self, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.status = PlayerStatus::Stopped;
            guard.position_ms = 0;
        }
        if let Some(engine) = self.engine() {
            engine.pause();
            engine.seek(0);
        }
        let snapshot = self.emit_state_changed(app);
        self.emit_current_tick(app);
        snapshot
    }

    pub fn play_track_by_id(&self, track_id: &str, app: &AppHandle) -> AppSnapshot {
        let _ = self.settle_current_track_feedback(false, false);

        let to_play = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if let Some(idx) = guard.queue.iter().position(|t| t.id == track_id) {
                if guard.play_mode == PlayMode::Shuffle && guard.active_radio.is_none() {
                    guard.select_manual_shuffle(idx);
                }
                guard.current_index = Some(idx);
                guard.position_ms = 0;
                guard.status = PlayerStatus::Playing;
                let track = guard.queue[idx].clone();
                guard.loaded_track_id = Some(track.id.clone());
                Some(track)
            } else if let Some(local) = guard.local_tracks.iter().find(|t| t.id == track_id).cloned() {
                guard.queue.push(local.clone());
                let idx = guard.queue.len() - 1;
                if guard.play_mode == PlayMode::Shuffle && guard.active_radio.is_none() {
                    guard.shuffle.on_insert_shifted(idx);
                    guard.select_manual_shuffle(idx);
                }
                guard.current_index = Some(idx);
                guard.position_ms = 0;
                guard.status = PlayerStatus::Playing;
                guard.loaded_track_id = Some(local.id.clone());
                Some(local)
            } else {
                None
            }
        };

        if let Some(track) = to_play {
            self.dispatch_track_playback(app, track, None, 3, false, false);
            self.maybe_trigger_radio_refill(app);
        }

        let snapshot = self.emit_state_changed(app);
        self.emit_current_tick(app);
        snapshot
    }

    /// 启动官方电台或私人漫游队列，开启“队列倒数第 2 首自动续拉下一批”的无限漫游模式
    pub fn play_radio_queue(
        &self,
        radio_id: u64,
        radio_name: String,
        tracks: Vec<TrackSummary>,
        app: &AppHandle,
    ) -> AppSnapshot {
        self.play_radio_queue_at(radio_id, radio_name, tracks, 0, app)
    }

    /// 以指定批次和起始曲目索引启动电台/私人漫游（确保首页/电台卡片“所见即所得”直播当前展示的新歌）
    pub fn play_radio_queue_at(
        &self,
        radio_id: u64,
        radio_name: String,
        mut tracks: Vec<TrackSummary>,
        start_index: usize,
        app: &AppHandle,
    ) -> AppSnapshot {
        if tracks.is_empty() {
            return self.snapshot();
        }
        let target_idx = start_index.min(tracks.len() - 1);
        let _ = self.settle_current_track_feedback(false, false);
        self.record_roam_tracks(&tracks);

        let selected = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let liked_mids = guard.liked_song_mids.clone();
            for t in &mut tracks {
                if let Some(ref mid) = t.song_mid {
                    t.liked = liked_mids.contains(mid);
                }
            }
            let chosen = tracks[target_idx].clone();
            guard.queue = tracks;
            guard.shuffle.clear();
            guard.current_index = Some(target_idx);
            guard.position_ms = 0;
            guard.status = PlayerStatus::Playing;
            guard.loaded_track_id = Some(chosen.id.clone());
            guard.consecutive_negative_count = 0;
            guard.active_radio = Some(ActiveRadioSession {
                radio_id,
                radio_name: radio_name.clone(),
            });
            chosen
        };

        self.dispatch_track_playback(app, selected, None, 3, false, false);
        self.maybe_trigger_radio_refill(app);
        let snapshot = self.emit_state_changed(app);
        self.emit_current_tick(app);
        snapshot
    }

    /// 连续 2 次负反馈（`quick_skip` / `dislike`）触发“连跳换风”：
    /// 立即丢弃队列中尚未播放的旧批次剩余曲目，避开刚跳过歌手/风格，立刻拉取一批全新曲目续播。
    pub fn trigger_radio_pivot_refill(&self, app: &AppHandle, autoplay_first_if_idle: bool) {
        let (session, avoid_artists) = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let Some(session) = guard.active_radio.clone() else {
                return;
            };
            guard.consecutive_negative_count = 0;
            if let Some(cur) = guard.current_index {
                let keep_len = (cur + 1).min(guard.queue.len());
                guard.queue.truncate(keep_len);
            } else {
                guard.queue.clear();
            }
            let avoid: HashSet<String> = guard.recent_negative_artists.iter().cloned().collect();
            (session, avoid)
        };

        let Some(api_client) = app.try_state::<QqMusicClient>() else {
            return;
        };

        let app_handle = app.clone();
        let state = self.clone();
        let api = api_client.inner().clone();

        self.is_refilling_radio.store(true, Ordering::SeqCst);
        tauri::async_runtime::spawn(async move {
            struct RefillGuard(AppState);
            impl Drop for RefillGuard {
                fn drop(&mut self) {
                    self.0.is_refilling_radio.store(false, Ordering::SeqCst);
                }
            }
            let _guard = RefillGuard(state.clone());

            if state.is_quitting() {
                return;
            }

            let cred = state.current_credential();
            let liked = state.liked_song_mids_set();
            let exclude = state.recent_roam_mids_set();
            let feedback = state.load_roam_feedback_profile();
            let discovery_mode = state.roam_discovery_mode();
            let familiar_pool = if discovery_mode == RoamDiscoveryMode::Balanced {
                state.sample_familiar_tracks(12)
            } else {
                Vec::new()
            };
            let fallback_seeds = state.sample_seed_song_ids(8);
            let recent_play_seeds = state.sample_recent_play_seed_ids(8);
            let used_seeds = state.used_seed_ids_set();

            let roam_ctx = RoamFetchContext {
                liked_mids: &liked,
                exclude_mids: &exclude,
                feedback: &feedback,
                discovery_mode,
                avoid_artists: &avoid_artists,
                familiar_pool: &familiar_pool,
                fallback_seed_ids: &fallback_seeds,
                recent_play_seed_ids: &recent_play_seeds,
                used_seed_ids: &used_seeds,
            };

            let fetched = match fetch_radio_tracks(
                &api,
                cred.as_ref(),
                session.radio_id,
                &session.radio_name,
                &roam_ctx,
                false,
                16,
            )
            .await
            {
                Ok(res) if res.auth_expired => {
                    if let Ok(refreshed) = state.refresh_credential_serialized(&api, true).await {
                        fetch_radio_tracks(
                            &api,
                            Some(&refreshed),
                            session.radio_id,
                            &session.radio_name,
                            &roam_ctx,
                            false,
                            16,
                        )
                        .await
                        .ok()
                    } else {
                        None
                    }
                }
                Ok(res) => Some(res),
                Err(_) => None,
            };

            let Some(res) = fetched else {
                return;
            };
            state.record_used_seed_ids(&res.consumed_seed_ids);
            let mut batch = res.tracks;
            if batch.is_empty() || state.is_quitting() {
                return;
            }

            state.record_roam_tracks(&batch);
            let should_autoplay = autoplay_first_if_idle
                || state.autoplay_on_refill_ready.swap(false, Ordering::AcqRel);

            let (appended, auto_dispatch) = {
                let mut guard = state.inner.write().expect("AppState RwLock poisoned");
                if guard.active_radio.as_ref() != Some(&session) {
                    return;
                }
                let existing_ids: HashSet<String> = guard
                    .queue
                    .iter()
                    .map(|t| t.song_mid.clone().unwrap_or_else(|| t.id.clone()))
                    .collect();
                let liked_now = guard.liked_song_mids.clone();

                let first_new_index = guard.queue.len();
                let mut added = 0usize;
                for t in &mut batch {
                    let key = t.song_mid.clone().unwrap_or_else(|| t.id.clone());
                    if existing_ids.contains(&key) {
                        continue;
                    }
                    if let Some(ref mid) = t.song_mid {
                        t.liked = liked_now.contains(mid);
                    }
                    guard.queue.push(t.clone());
                    added += 1;
                }

                let dispatch = if should_autoplay
                    && added > 0
                    && guard.status != PlayerStatus::Playing
                {
                    let chosen = guard.queue[first_new_index].clone();
                    guard.current_index = Some(first_new_index);
                    guard.position_ms = 0;
                    guard.status = PlayerStatus::Playing;
                    guard.loaded_track_id = Some(chosen.id.clone());
                    Some(chosen)
                } else {
                    None
                };

                (added, dispatch)
            };

            if appended > 0 {
                eprintln!(
                    "[radio/feedback] consecutive negative pivot -> replaced remaining queue with fresh {appended} tracks (avoid_artists={})",
                    avoid_artists.len()
                );
                if let Some(track) = auto_dispatch {
                    state.dispatch_track_playback(&app_handle, track, None, 3, false, false);
                }
                state.emit_state_changed(&app_handle);
                state.emit_current_tick(&app_handle);
            }
        });
    }

    /// 主动“不喜欢 / 不感兴趣”当前歌曲（支持托盘后台触发）：
    /// 1) 写入永久屏蔽清单与 -10.0 强负反馈；2) 异步尽力上报官方负反馈；3) 移出队列并柔滑淡出切下一首；
    /// 4) 若连续负反馈 >= 2 立刻触发连跳换风；5) 弹出带“撤销”按钮的 5 秒轻盈 Toast。
    pub fn dislike_current_track(&self, app: &AppHandle) -> AppSnapshot {
        let listened_ms = self.engine().map(|e| e.live_listened_ms()).unwrap_or(0);

        enum DislikeNext {
            None,
            Dispatch(Box<TrackSummary>),
            PivotOnly,
        }

        let extracted = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let Some(cur_idx) = guard.current_index else {
                return self.snapshot();
            };
            let Some(track) = guard.queue.get(cur_idx).cloned() else {
                return self.snapshot();
            };
            if track.source_kind != TrackSourceKind::Online || track.song_mid.is_none() {
                drop(guard);
                self.emit_toast(app, "info", "仅在线曲目支持标记不喜欢");
                return self.snapshot();
            }

            // 标记本次播放会话已结算，避免移除切歌时重复记入 quick_skip
            guard.feedback_settled_session_id = guard.active_playback_session_id;
            guard.consecutive_negative_count = guard.consecutive_negative_count.saturating_add(1);
            Self::push_negative_artist_keys(&mut guard, &track);

            let should_pivot =
                guard.active_radio.is_some() && guard.consecutive_negative_count >= 2;

            // 移出当前队列中的不喜欢曲目并同步修正洗牌索引
            guard.queue.remove(cur_idx);
            guard.shuffle.on_remove_at(cur_idx);

            let next_action = if should_pivot {
                // 连跳换风：保留已播历史，清空后续旧批次并准备异步换一批
                guard.queue.truncate(cur_idx);
                guard.shuffle.clear();
                if guard.queue.is_empty() {
                    guard.current_index = None;
                } else {
                    guard.current_index = Some(cur_idx.saturating_sub(1));
                }
                guard.loaded_track_id = None;
                guard.status = PlayerStatus::Paused;
                guard.position_ms = 0;
                DislikeNext::PivotOnly
            } else if guard.queue.is_empty() {
                guard.shuffle.clear();
                guard.current_index = None;
                guard.loaded_track_id = None;
                guard.status = PlayerStatus::Stopped;
                guard.position_ms = 0;
                DislikeNext::None
            } else if guard.active_radio.is_some() && cur_idx >= guard.queue.len() {
                // 电台/漫游模式下移除的是队尾最后一首：绝不折返到索引 0，直接立即拉取全新批次顺延起播
                guard.current_index = if guard.queue.is_empty() {
                    None
                } else {
                    Some(guard.queue.len() - 1)
                };
                guard.loaded_track_id = None;
                guard.status = PlayerStatus::Paused;
                guard.position_ms = 0;
                DislikeNext::PivotOnly
            } else {
                let next_idx = if guard.active_radio.is_none()
                    && guard.play_mode == PlayMode::Shuffle
                {
                    if guard.shuffle.order.is_empty() {
                        guard.rebuild_shuffle(None, None);
                    }
                    guard
                        .shuffle
                        .order
                        .get(guard.shuffle.pos)
                        .copied()
                        .filter(|&i| i < guard.queue.len())
                        .unwrap_or(0)
                } else if cur_idx < guard.queue.len() {
                    cur_idx
                } else {
                    0
                };
                let next_track = guard.queue[next_idx].clone();
                guard.current_index = Some(next_idx);
                guard.position_ms = 0;
                guard.status = PlayerStatus::Playing;
                guard.loaded_track_id = Some(next_track.id.clone());
                DislikeNext::Dispatch(Box::new(next_track))
            };

            Some((track, should_pivot, next_action))
        };

        let Some((disliked_track, should_pivot, next_action)) = extracted else {
            return self.snapshot();
        };

        let song_mid = disliked_track.song_mid.clone().unwrap_or_default();
        if let Some(db) = self.storage() {
            let _ = db.record_radio_feedback_event(
                &song_mid,
                disliked_track.song_id,
                &disliked_track.title,
                &disliked_track.artist,
                disliked_track.singer_mid.as_deref(),
                RadioFeedbackAction::Dislike,
                listened_ms,
                disliked_track.duration_ms,
            );
            let _ = db.add_disliked_track(
                &song_mid,
                disliked_track.song_id,
                &disliked_track.title,
                &disliked_track.artist,
                disliked_track.singer_mid.as_deref(),
            );
        }
        self.refresh_feedback_stats_cache();
        eprintln!(
            "[radio/feedback] dislike 《{}》 - {} (-10.0, pivot={should_pivot})",
            disliked_track.title, disliked_track.artist
        );

        // 异步尽最大努力上报官方负反馈（静默容错，绝不阻塞切歌）
        if let Some(api_client) = app.try_state::<QqMusicClient>() {
            let api = api_client.inner().clone();
            let cred = self.current_credential();
            let mid_clone = song_mid.clone();
            let sid_clone = disliked_track.song_id;
            tauri::async_runtime::spawn(async move {
                report_official_dislike_best_effort(&api, cred.as_ref(), sid_clone, &mid_clone)
                    .await;
            });
        }

        match next_action {
            DislikeNext::Dispatch(next_track) => {
                self.dispatch_track_playback(app, *next_track, None, 3, false, true);
                self.maybe_trigger_radio_refill(app);
            }
            DislikeNext::PivotOnly => {
                if let Some(engine) = self.engine() {
                    engine.fade_out_for_switch(180);
                }
                self.trigger_radio_pivot_refill(app, true);
            }
            DislikeNext::None => {
                if let Some(engine) = self.engine() {
                    engine.fade_out_for_switch(180);
                }
            }
        }

        self.emit_action_toast(
            app,
            "info",
            format!("已减少类似推荐（《{}》）", disliked_track.title),
            "撤销",
            "undoDislike",
            song_mid,
            5_000,
        );

        let snapshot = self.emit_state_changed(app);
        self.emit_current_tick(app);
        snapshot
    }

    pub fn undislike_track(&self, song_mid: &str, app: &AppHandle) -> Result<AppSnapshot, String> {
        let Some(db) = self.storage() else {
            return Err("本地存储尚未就绪".to_string());
        };
        let removed = db.remove_disliked_track(song_mid)?;
        self.refresh_feedback_stats_cache();
        if removed {
            self.emit_toast(app, "success", "已撤销屏蔽，恢复推荐该曲目");
        }
        Ok(self.emit_state_changed(app))
    }

    pub fn reset_radio_feedback(&self, app: &AppHandle) -> Result<AppSnapshot, String> {
        let Some(db) = self.storage() else {
            return Err("本地存储尚未就绪".to_string());
        };
        db.clear_all_radio_feedback()?;
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.consecutive_negative_count = 0;
            guard.recent_negative_artists.clear();
            guard.roam_seen_mids.clear();
            guard.used_seed_ids.clear();
            guard.radio_feedback_stats = RadioFeedbackStats::default();
        }
        self.emit_toast(app, "info", "已重置私人漫游行为偏好与屏蔽清单");
        Ok(self.emit_state_changed(app))
    }

    /// 无限漫游自动预拉续队列：当处于私人漫游/电台模式且距离队尾剩余 <= 4 首时，立即后台拉取下一批全新曲目追加到队尾；
    /// 若用户狂点下一首撞到队尾（`autoplay_on_refill_ready == true`），新批次一到达即自动顺延起播首曲，绝不回绕到索引 0。
    pub fn maybe_trigger_radio_refill(&self, app: &AppHandle) {
        let session = {
            let guard = self.inner.read().expect("AppState RwLock poisoned");
            let Some(ref session) = guard.active_radio else {
                return;
            };
            let len = guard.queue.len();
            let cur = guard.current_index.unwrap_or(0);
            let remaining_after_current = len.saturating_sub(cur + 1);
            if len > 0 && remaining_after_current > 4 {
                return;
            }
            session.clone()
        };

        if self
            .is_refilling_radio
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let Some(api_client) = app.try_state::<QqMusicClient>() else {
            self.is_refilling_radio.store(false, Ordering::SeqCst);
            return;
        };

        let app_handle = app.clone();
        let state = self.clone();
        let api = api_client.inner().clone();

        tauri::async_runtime::spawn(async move {
            struct RefillGuard(AppState);
            impl Drop for RefillGuard {
                fn drop(&mut self) {
                    self.0.is_refilling_radio.store(false, Ordering::SeqCst);
                }
            }
            let _guard = RefillGuard(state.clone());

            if state.is_quitting() {
                return;
            }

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

            let first_res = fetch_radio_tracks(
                &api,
                cred.as_ref(),
                session.radio_id,
                &session.radio_name,
                &roam_ctx,
                false,
                16,
            )
            .await;

            let fetched = match first_res {
                Ok(res) if res.auth_expired => {
                    if let Ok(refreshed) = state.refresh_credential_serialized(&api, true).await {
                        fetch_radio_tracks(
                            &api,
                            Some(&refreshed),
                            session.radio_id,
                            &session.radio_name,
                            &roam_ctx,
                            false,
                            16,
                        )
                        .await
                        .ok()
                    } else {
                        None
                    }
                }
                Ok(res) => Some(res),
                Err(err) => {
                    eprintln!(
                        "[api/radio] auto-refill failed radio_id={}: {err}",
                        session.radio_id
                    );
                    None
                }
            };

            let Some(res) = fetched else {
                return;
            };
            state.record_used_seed_ids(&res.consumed_seed_ids);
            let mut batch = res.tracks;
            if batch.is_empty() || state.is_quitting() {
                return;
            }

            state.record_roam_tracks(&batch);
            let should_autoplay = state.autoplay_on_refill_ready.swap(false, Ordering::AcqRel);

            let (appended, new_len, auto_dispatch) = {
                let mut guard = state.inner.write().expect("AppState RwLock poisoned");
                if guard.active_radio.as_ref() != Some(&session) {
                    return;
                }
                let existing_ids: HashSet<String> = guard
                    .queue
                    .iter()
                    .map(|t| t.song_mid.clone().unwrap_or_else(|| t.id.clone()))
                    .collect();
                let liked_now = guard.liked_song_mids.clone();

                let first_new_index = guard.queue.len();
                let mut added = 0usize;
                for t in &mut batch {
                    let key = t.song_mid.clone().unwrap_or_else(|| t.id.clone());
                    if existing_ids.contains(&key) {
                        continue;
                    }
                    if let Some(ref mid) = t.song_mid {
                        t.liked = liked_now.contains(mid);
                    }
                    guard.queue.push(t.clone());
                    added += 1;
                }

                // 若用户快速连点撞到了队尾，立即顺延起播刚追加的新批次首曲
                let dispatch = if should_autoplay && added > 0 {
                    let chosen = guard.queue[first_new_index].clone();
                    guard.current_index = Some(first_new_index);
                    guard.position_ms = 0;
                    guard.status = PlayerStatus::Playing;
                    guard.loaded_track_id = Some(chosen.id.clone());
                    Some(chosen)
                } else {
                    None
                };

                // 长时间漫游保持内存轻盈：队列超过 160 首时安全裁剪最老已播前缀
                if guard.queue.len() > 160 {
                    let cur = guard.current_index.unwrap_or(0);
                    let trim = (guard.queue.len() - 120).min(cur.saturating_sub(10));
                    if trim > 0 {
                        guard.queue.drain(0..trim);
                        guard.current_index = Some(cur - trim);
                    }
                }

                (added, guard.queue.len(), dispatch)
            };

            if appended > 0 {
                eprintln!(
                    "[api/radio] auto-refilled radio_id={} ({}) appended={} queue_len={}",
                    session.radio_id, session.radio_name, appended, new_len
                );
                if let Some(track) = auto_dispatch {
                    state.dispatch_track_playback(&app_handle, track, None, 3, false, false);
                }
                state.emit_state_changed(&app_handle);
                state.emit_current_tick(&app_handle);
            }
        });
    }

    /// 替换当前播放队列为给定列表并从 `start_index` 起播（适用于歌单/专辑/歌手/搜索等非电台上下文）
    pub fn play_queue_tracks(
        &self,
        mut tracks: Vec<TrackSummary>,
        start_index: usize,
        app: &AppHandle,
    ) -> AppSnapshot {
        if tracks.is_empty() {
            return self.snapshot();
        }
        let target_idx = start_index.min(tracks.len() - 1);
        let _ = self.settle_current_track_feedback(false, false);

        let selected = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let liked_mids = guard.liked_song_mids.clone();
            let local_liked = guard.local_liked_ids.clone();
            for t in &mut tracks {
                if let Some(ref mid) = t.song_mid {
                    t.liked = liked_mids.contains(mid);
                } else if t.is_local {
                    t.liked = local_liked.contains(&t.id);
                }
            }
            let same_queue = guard.active_radio.is_none()
                && guard.queue.len() == tracks.len()
                && guard
                    .queue
                    .iter()
                    .zip(tracks.iter())
                    .all(|(a, b)| a.id == b.id);

            let chosen = tracks[target_idx].clone();
            if same_queue && guard.play_mode == PlayMode::Shuffle {
                // 在同一歌单内手动双击点播新歌：保留已听历史 0..=shuffle_pos，使点播后再按“上一首”精准回到原曲
                guard.queue = tracks;
                guard.select_manual_shuffle(target_idx);
            } else {
                guard.queue = tracks;
                if guard.play_mode == PlayMode::Shuffle {
                    guard.rebuild_shuffle(Some(target_idx), None);
                } else {
                    guard.shuffle.clear();
                }
            }
            guard.current_index = Some(target_idx);
            guard.position_ms = 0;
            guard.status = PlayerStatus::Playing;
            guard.loaded_track_id = Some(chosen.id.clone());
            guard.consecutive_negative_count = 0;
            guard.active_radio = None;
            chosen
        };

        self.dispatch_track_playback(app, selected, None, 3, false, false);
        let snapshot = self.emit_state_changed(app);
        self.emit_current_tick(app);
        snapshot
    }

    /// 将指定歌曲插入当前正在播放曲目的下一位（若队列为空则直接起播）
    pub fn insert_next_in_queue(&self, mut track: TrackSummary, app: &AppHandle) -> AppSnapshot {
        let play_immediately = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if let Some(ref mid) = track.song_mid {
                track.liked = guard.liked_song_mids.contains(mid);
            } else if track.is_local {
                track.liked = guard.local_liked_ids.contains(&track.id);
            }

            if guard.queue.is_empty() {
                Some(track)
            } else {
                let current_idx = guard.current_index.unwrap_or(0);
                let track_shuffle =
                    guard.play_mode == PlayMode::Shuffle && guard.active_radio.is_none();
                if track_shuffle {
                    let cur = guard.current_index;
                    let len = guard.queue.len();
                    let mut rng = guard.rng_state;
                    let mut gen = || next_xorshift64(&mut rng);
                    guard.shuffle.ensure_valid(len, cur, &mut gen);
                    guard.rng_state = rng;
                }
                // 若该曲目已在队列中且不是当前曲目，先移除旧位置再插到下一位
                if let Some(existing_idx) = guard.queue.iter().position(|t| t.id == track.id) {
                    if existing_idx != current_idx {
                        guard.queue.remove(existing_idx);
                        if track_shuffle {
                            guard.shuffle.on_remove_at(existing_idx);
                        }
                        if existing_idx < current_idx {
                            guard.current_index = Some(current_idx - 1);
                        }
                        let new_cur = guard.current_index.unwrap_or(0);
                        let insert_pos = (new_cur + 1).min(guard.queue.len());
                        guard.queue.insert(insert_pos, track);
                        if track_shuffle {
                            guard.shuffle.on_insert_at_next(insert_pos);
                        }
                    }
                } else {
                    let insert_pos = (current_idx + 1).min(guard.queue.len());
                    guard.queue.insert(insert_pos, track);
                    if track_shuffle {
                        guard.shuffle.on_insert_at_next(insert_pos);
                    }
                }
                None
            }
        };

        if let Some(first_track) = play_immediately {
            return self.play_queue_tracks(vec![first_track], 0, app);
        }

        self.emit_toast(app, "info", "已添加到下一首播放");
        self.emit_state_changed(app)
    }

    pub fn play_builtin_test_tone(&self, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            if !guard.queue.iter().any(|t| t.id == BUILTIN_TEST_TRACK_ID) {
                guard.queue.insert(0, builtin_test_tone_track());
                if let Some(cur) = guard.current_index {
                    guard.current_index = Some(cur + 1);
                }
                if guard.play_mode == PlayMode::Shuffle && guard.active_radio.is_none() {
                    guard.shuffle.on_insert_shifted(0);
                }
            }
        }
        self.play_track_by_id(BUILTIN_TEST_TRACK_ID, app)
    }

    pub fn next_track(&self, app: &AppHandle, auto_advance: bool) -> AppSnapshot {
        self.next_track_with_budget(app, auto_advance, 3)
    }

    fn next_track_with_budget(
        &self,
        app: &AppHandle,
        auto_advance: bool,
        skip_budget: u8,
    ) -> AppSnapshot {
        // 结算上一首曲目的真实聆听行为（完整聆听 / 秒切跳过）；全局快捷键 Ctrl+Alt+→ 在托盘后台同样 100% 触发
        let should_pivot = self.settle_current_track_feedback(auto_advance, !auto_advance);

        enum NextAction {
            Stop,
            Dispatch(Box<TrackSummary>),
            FetchAndAdvanceRadio,
        }

        let (action, skipped_roam_mid) = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let is_radio_mode = guard.active_radio.is_some();
            let cur_mid_for_seen = if is_radio_mode {
                guard.current_track().and_then(|t| t.song_mid.clone())
            } else {
                None
            };

            let len = guard.queue.len();
            if len == 0 {
                guard.current_index = None;
                guard.loaded_track_id = None;
                guard.status = PlayerStatus::Stopped;
                guard.position_ms = 0;
                (NextAction::Stop, cur_mid_for_seen)
            } else {
                let current = guard.current_index.unwrap_or(0);
                let decision = if !is_radio_mode && guard.play_mode == PlayMode::Shuffle {
                    match guard.next_shuffle_index(current) {
                        Some(next) => NextIndexDecision::PlayIndex(next),
                        None => NextIndexDecision::StopAtEnd,
                    }
                } else {
                    let rng = guard.next_pseudo_random();
                    advance_next_index(
                        current,
                        len,
                        guard.play_mode,
                        auto_advance,
                        is_radio_mode,
                        rng,
                    )
                };
                match decision {
                    NextIndexDecision::PlayIndex(next) => {
                        guard.current_index = Some(next);
                        guard.position_ms = 0;
                        guard.status = PlayerStatus::Playing;
                        let track = guard.queue[next].clone();
                        guard.loaded_track_id = Some(track.id.clone());
                        (NextAction::Dispatch(Box::new(track)), cur_mid_for_seen)
                    }
                    NextIndexDecision::StopAtEnd => {
                        guard.position_ms = guard.current_duration_ms();
                        guard.status = PlayerStatus::Paused;
                        (NextAction::Stop, cur_mid_for_seen)
                    }
                    NextIndexDecision::NeedRadioRefill => {
                        // 狂点下一首撞到漫游队尾：绝不折返回索引 0，立刻触发新批次追加并顺延起播
                        guard.position_ms = 0;
                        guard.status = PlayerStatus::Paused;
                        guard.loaded_track_id = None;
                        (NextAction::FetchAndAdvanceRadio, cur_mid_for_seen)
                    }
                }
            }
        };

        // 只要在漫游模式下被切过（哪怕刚切到 0.2 秒还在缓冲），立刻写入 roam_seen_mids 持久化去重
        if let Some(mid) = skipped_roam_mid {
            self.record_roam_mids(std::iter::once(mid));
        }

        match action {
            NextAction::Dispatch(track) => {
                self.autoplay_on_refill_ready.store(false, Ordering::Release);
                self.dispatch_track_playback(app, *track, None, skip_budget, false, false);
                if should_pivot {
                    self.trigger_radio_pivot_refill(app, false);
                } else {
                    self.maybe_trigger_radio_refill(app);
                }
            }
            NextAction::FetchAndAdvanceRadio => {
                if let Some(engine) = self.engine() {
                    engine.fade_out_for_switch(180);
                }
                self.autoplay_on_refill_ready.store(true, Ordering::Release);
                if should_pivot {
                    self.trigger_radio_pivot_refill(app, true);
                } else {
                    self.maybe_trigger_radio_refill(app);
                }
            }
            NextAction::Stop => {
                if let Some(engine) = self.engine() {
                    engine.pause();
                }
                self.emit_spectrum_frame(
                    app,
                    &SpectrumFramePayload {
                        bands: vec![0.0; SPECTRUM_BANDS],
                        active: false,
                    },
                );
            }
        }

        let snapshot = self.emit_state_changed(app);
        self.emit_current_tick(app);
        snapshot
    }

    pub fn prev_track(&self, app: &AppHandle) -> AppSnapshot {
        let live_pos = self.engine().map(|e| e.live_position_ms()).unwrap_or(0);

        enum PrevAction {
            None,
            SeekStart,
            Dispatch(Box<TrackSummary>),
        }

        let action = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let len = guard.queue.len();
            if len == 0 {
                PrevAction::None
            } else if live_pos > 3_000 && guard.loaded_track_id.is_some() {
                guard.position_ms = 0;
                guard.status = PlayerStatus::Playing;
                PrevAction::SeekStart
            } else {
                let current = guard.current_index.unwrap_or(0);
                if guard.active_radio.is_none() && guard.play_mode == PlayMode::Shuffle {
                    match guard.prev_shuffle_index(current) {
                        Some(prev) => {
                            guard.current_index = Some(prev);
                            guard.position_ms = 0;
                            guard.status = PlayerStatus::Playing;
                            let track = guard.queue[prev].clone();
                            guard.loaded_track_id = Some(track.id.clone());
                            PrevAction::Dispatch(Box::new(track))
                        }
                        None => {
                            // 位于洗牌表最开头（shuffle_pos == 0）：回到当前曲目 0ms 重播，绝不跳去随机新歌
                            guard.position_ms = 0;
                            guard.status = PlayerStatus::Playing;
                            PrevAction::SeekStart
                        }
                    }
                } else {
                    let prev = if current == 0 { len - 1 } else { current - 1 };
                    guard.current_index = Some(prev);
                    guard.position_ms = 0;
                    guard.status = PlayerStatus::Playing;
                    let track = guard.queue[prev].clone();
                    guard.loaded_track_id = Some(track.id.clone());
                    PrevAction::Dispatch(Box::new(track))
                }
            }
        };

        match action {
            PrevAction::SeekStart => {
                if let Some(engine) = self.engine() {
                    engine.seek(0);
                    engine.play();
                }
            }
            PrevAction::Dispatch(track) => {
                let _ = self.settle_current_track_feedback(false, false);
                self.dispatch_track_playback(app, *track, None, 3, false, false)
            }
            PrevAction::None => {}
        }

        let snapshot = self.emit_state_changed(app);
        self.emit_current_tick(app);
        snapshot
    }

    pub fn on_track_eof(&self, app: &AppHandle) {
        self.next_track(app, true);
    }

    pub fn seek(&self, position_ms: u64, app: &AppHandle) -> SeekResult {
        let (target_ms, need_dispatch) = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let duration = guard.current_duration_ms();
            let clamped = if duration > 0 {
                position_ms.min(duration)
            } else {
                position_ms
            };
            guard.position_ms = clamped;
            let need = if let Some(track) = guard.current_track().cloned() {
                if guard.loaded_track_id.as_deref() != Some(track.id.as_str()) {
                    guard.loaded_track_id = Some(track.id.clone());
                    Some(track)
                } else {
                    None
                }
            } else {
                None
            };
            (clamped, need)
        };

        if let Some(track) = need_dispatch {
            self.dispatch_track_playback(app, track, Some(target_ms), 1, false, false);
        }

        let seq = if let Some(engine) = self.engine() {
            engine.seek(target_ms)
        } else {
            0
        };

        let snapshot = self.emit_state_changed(app);
        if let Some(mc) = app.try_state::<MediaControlsHandle>() {
            mc.update_timeline(target_ms, snapshot.duration_ms);
        }
        self.emit_playback_tick_payload(
            app,
            &PlaybackTickPayload {
                track_id: snapshot.current_track_id.clone(),
                position_ms: target_ms,
                duration_ms: snapshot.duration_ms,
                is_playing: snapshot.status == PlayerStatus::Playing,
                seq,
            },
        );
        SeekResult { snapshot, seq }
    }

    pub fn set_volume(&self, volume: f32, app: &AppHandle) -> AppSnapshot {
        let clamped = volume.clamp(0.0, 1.0);
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.volume = clamped;
        }
        if let Some(engine) = self.engine() {
            engine.set_volume(clamped);
        }
        if let Some(db) = self.storage() {
            let _ = db.save_volume(clamped);
        }
        self.emit_state_changed(app)
    }

    pub fn set_play_mode(&self, mode: PlayMode, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let changed = guard.play_mode != mode;
            guard.play_mode = mode;
            if mode == PlayMode::Shuffle && guard.active_radio.is_none() {
                if changed || !guard.shuffle.is_valid(guard.queue.len(), guard.current_index) {
                    let anchor = guard.current_index;
                    guard.rebuild_shuffle(anchor, None);
                }
            } else if changed {
                guard.shuffle.clear();
            }
        }
        if let Some(db) = self.storage() {
            let _ = db.save_play_mode(mode);
        }
        self.emit_state_changed(app)
    }

    /// 切换音质：若当前正在播放在线歌曲，立即记住当前进度并按新音质无缝原位续播
    pub fn set_quality(&self, quality: QualityLevel, app: &AppHandle) -> AppSnapshot {
        let live_pos = self.engine().map(|e| e.live_position_ms()).unwrap_or(0);
        let reload_online = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let changed = guard.quality != quality;
            guard.quality = quality;
            if changed && guard.status == PlayerStatus::Playing {
                guard
                    .current_track()
                    .filter(|t| t.source_kind == TrackSourceKind::Online)
                    .cloned()
            } else {
                None
            }
        };

        if let Some(db) = self.storage() {
            let _ = db.save_quality(quality);
        }

        if let Some(track) = reload_online {
            self.dispatch_track_playback(app, track, Some(live_pos), 1, true, false);
        }

        self.emit_state_changed(app)
    }

    pub async fn toggle_like(&self, track_id: Option<String>, app: &AppHandle) -> AppSnapshot {
        let target_track = {
            let guard = self.inner.read().expect("AppState RwLock poisoned");
            match track_id {
                Some(ref id) => guard
                    .queue
                    .iter()
                    .find(|t| &t.id == id)
                    .or_else(|| guard.local_tracks.iter().find(|t| &t.id == id))
                    .or_else(|| guard.favorites_tracks.iter().find(|t| &t.id == id))
                    .cloned(),
                None => guard.current_track().cloned(),
            }
        };

        if let Some(track) = target_track {
            self.toggle_like_track_summary(track, app).await
        } else {
            self.snapshot()
        }
    }

    /// 本地更新某首在线曲目的红心状态（用于乐观切换与失败精准回滚）
    fn apply_online_like_local(
        &self,
        song_mid: &str,
        track: &TrackSummary,
        liked: bool,
        restore_index: Option<usize>,
    ) {
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        if liked {
            guard.liked_song_mids.insert(song_mid.to_string());
            let mut next_track = track.clone();
            next_track.liked = true;
            if let Some(existing) = guard
                .favorites_tracks
                .iter_mut()
                .find(|t| t.song_mid.as_deref() == Some(song_mid) || t.id == next_track.id)
            {
                existing.liked = true;
                if existing.song_id.unwrap_or(0) == 0 && next_track.song_id.unwrap_or(0) > 0 {
                    existing.song_id = next_track.song_id;
                }
            } else {
                let idx = restore_index.unwrap_or(0).min(guard.favorites_tracks.len());
                guard.favorites_tracks.insert(idx, next_track);
            }
        } else {
            guard.liked_song_mids.remove(song_mid);
            guard
                .favorites_tracks
                .retain(|t| t.song_mid.as_deref() != Some(song_mid) && t.id != track.id);
        }
        for q in &mut guard.queue {
            if q.song_mid.as_deref() == Some(song_mid) || q.id == track.id {
                q.liked = liked;
                if q.song_id.unwrap_or(0) == 0 && track.song_id.unwrap_or(0) > 0 {
                    q.song_id = track.song_id;
                }
            }
        }
    }

    fn backfill_online_song_id(&self, song_mid: &str, song_id: u64) {
        if song_id == 0 || song_mid.trim().is_empty() {
            return;
        }
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        for t in &mut guard.favorites_tracks {
            if t.song_mid.as_deref() == Some(song_mid) && t.song_id.unwrap_or(0) == 0 {
                t.song_id = Some(song_id);
            }
        }
        for q in &mut guard.queue {
            if q.song_mid.as_deref() == Some(song_mid) && q.song_id.unwrap_or(0) == 0 {
                q.song_id = Some(song_id);
            }
        }
    }

    fn apply_cloud_favorites_sync(
        &self,
        disstid: Option<String>,
        cloud_tracks: Vec<TrackSummary>,
    ) {
        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
        if disstid.is_some() {
            guard.favorites_disstid = disstid;
        }
        let synced_tracks: Vec<TrackSummary> = cloud_tracks
            .into_iter()
            .map(|mut t| {
                t.liked = true;
                t
            })
            .collect();
        guard.liked_song_mids = synced_tracks
            .iter()
            .filter_map(|t| t.song_mid.clone())
            .collect();
        guard.favorites_tracks = synced_tracks;

        let liked_mids = guard.liked_song_mids.clone();
        for q in &mut guard.queue {
            if let Some(ref mid) = q.song_mid {
                q.liked = liked_mids.contains(mid);
            }
        }
    }

    /// 收藏 / 取消收藏任意曲目（本地曲目落盘 SQLite；在线曲目带防连点锁、`CgiGetTrackInfo` 补全 `songId/songType`、
    /// `code=2001` 自动重试，以及失败后云端状态核对/精准回滚，确保本地与云端 100% 一致）
    pub async fn toggle_like_track_summary(
        &self,
        mut track: TrackSummary,
        app: &AppHandle,
    ) -> AppSnapshot {
        if track.source_kind != TrackSourceKind::Online {
            {
                let mut guard = self.inner.write().expect("AppState RwLock poisoned");
                let currently_liked = guard.local_liked_ids.contains(&track.id);
                let next = !currently_liked;
                if next {
                    guard.local_liked_ids.insert(track.id.clone());
                } else {
                    guard.local_liked_ids.remove(&track.id);
                }
                for t in &mut guard.local_tracks {
                    if t.id == track.id {
                        t.liked = next;
                    }
                }
                for q in &mut guard.queue {
                    if q.id == track.id {
                        q.liked = next;
                    }
                }
                let all_local_liked: Vec<String> = guard.local_liked_ids.iter().cloned().collect();
                if let Some(db) = self.storage() {
                    let _ = db.save_liked_track_ids(&all_local_liked);
                }
            }
            return self.emit_state_changed(app);
        }

        let song_mid = track.song_mid.clone().unwrap_or_default().trim().to_string();
        if song_mid.is_empty() && track.song_id.unwrap_or(0) == 0 {
            self.emit_toast(app, "warning", "该曲目缺少官方在线标识，无法同步红心状态");
            return self.snapshot();
        }

        let lock_key = if !song_mid.is_empty() {
            format!("fav:{song_mid}")
        } else {
            format!("fav:id:{}", track.song_id.unwrap_or(0))
        };
        let Some(_write_guard) = self.try_acquire_write_lock(lock_key) else {
            return self.snapshot();
        };

        let Some(mut cred) = self.current_credential() else {
            self.emit_toast(app, "info", "请先登录个人账号以同步“我喜欢”到云端");
            return self.snapshot();
        };
        let Some(api_state) = app.try_state::<QqMusicClient>() else {
            return self.snapshot();
        };
        let api = api_state.inner().clone();

        // 读取操作前的真实本地状态与原有位置（便于失败时精准回滚）
        let (was_liked, prev_fav_index, prev_fav_track) = {
            let guard = self.inner.read().expect("AppState RwLock poisoned");
            let liked_now = guard.liked_song_mids.contains(&song_mid);
            let existing_pos = guard
                .favorites_tracks
                .iter()
                .position(|t| t.song_mid.as_deref() == Some(song_mid.as_str()) || t.id == track.id);
            let existing_track = existing_pos.and_then(|i| guard.favorites_tracks.get(i).cloned());
            (liked_now, existing_pos, existing_track)
        };
        let new_liked = !was_liked;

        // 优先从已知的收藏列表中复用已有数字 `song_id`（避免多余查询）
        if track.song_id.unwrap_or(0) == 0 {
            if let Some(id) = prev_fav_track.as_ref().and_then(|t| t.song_id).filter(|v| *v > 0) {
                track.song_id = Some(id);
            }
        }

        // 1. 乐观更新本地 UI 状态，保证点击瞬间响应
        self.apply_online_like_local(&song_mid, &track, new_liked, None);
        self.emit_state_changed(app);

        // 2. 写入前强制确保拿到真实数字 `songId` 与 `songType`（缺失时调用 CgiGetTrackInfo）
        let mut identity = match resolve_track_write_identity(
            &api,
            Some(&cred),
            track.song_id,
            (!song_mid.is_empty()).then_some(song_mid.as_str()),
        )
        .await
        {
            Ok(id) => id,
            Err(err) => {
                let rollback_track = prev_fav_track.as_ref().unwrap_or(&track);
                self.apply_online_like_local(&song_mid, rollback_track, was_liked, prev_fav_index);
                self.emit_toast(app, "warning", format!("同步红心失败：{err}"));
                return self.emit_state_changed(app);
            }
        };

        track.song_id = Some(identity.song_id);
        self.backfill_online_song_id(&song_mid, identity.song_id);

        // 3. 执行官方 `PlaylistDetailWrite`（内置 code=2001 300ms 间隔最多重试 2 次）
        let mut write_res = sync_online_favorite(&api, &cred, identity, new_liked).await;

        // 若首次失败返回凭证过期，静默续期一次后重试
        if let Err(ref err) = write_res {
            if err.auth_expired && cred.can_refresh() {
                if let Ok(refreshed) = self.refresh_credential_serialized(&api, true).await {
                    cred = refreshed;
                    write_res = sync_online_favorite(&api, &cred, identity, new_liked).await;
                }
            }
        }

        // 若仍报 code=2001 且之前未通过 CgiGetTrackInfo 校对过真实 songType，补查一次再重试
        if let Err(ref err) = write_res {
            if err.code == Some(2001) && !identity.resolved_via_track_info && !song_mid.is_empty() {
                if let Ok(fresh_id) =
                    fetch_track_identity_by_mid(&api, Some(&cred), &song_mid).await
                {
                    if fresh_id.song_id != identity.song_id
                        || fresh_id.song_type != identity.song_type
                    {
                        identity = fresh_id;
                        track.song_id = Some(identity.song_id);
                        self.backfill_online_song_id(&song_mid, identity.song_id);
                        write_res = sync_online_favorite(&api, &cred, identity, new_liked).await;
                    }
                }
            }
        }

        match write_res {
            Ok(()) => {
                // 漫游/播放中红心成功确认后，写入强正反馈种子(+6.0)并重置连跳计数
                if new_liked && !song_mid.is_empty() {
                    let is_relevant = {
                        let mut guard = self.inner.write().expect("AppState RwLock poisoned");
                        let is_current = guard
                            .current_track()
                            .and_then(|t| t.song_mid.as_deref())
                            == Some(song_mid.as_str());
                        if is_current || guard.active_radio.is_some() {
                            guard.consecutive_negative_count = 0;
                            true
                        } else {
                            false
                        }
                    };
                    if is_relevant {
                        let listened_ms = self.engine().map(|e| e.live_listened_ms()).unwrap_or(0);
                        if let Some(db) = self.storage() {
                            let _ = db.record_radio_feedback_event(
                                &song_mid,
                                Some(identity.song_id),
                                &track.title,
                                &track.artist,
                                track.singer_mid.as_deref(),
                                RadioFeedbackAction::Like,
                                listened_ms,
                                track.duration_ms,
                            );
                        }
                        self.refresh_feedback_stats_cache();
                        eprintln!(
                            "[radio/feedback] like 《{}》 (+6.0) -> boosted positive seed",
                            track.title
                        );
                    }
                }
                self.emit_state_changed(app)
            }
            Err(write_err) => {
                // 4. 写入重试后仍失败：立即回读云端“我喜欢”真实状态进行对账，绝不误报、绝不假删
                let verified = self
                    .verify_cloud_favorites_state(
                        &api,
                        &cred,
                        (!song_mid.is_empty()).then_some(song_mid.as_str()),
                        identity.song_id,
                    )
                    .await;

                match verified {
                    Ok((cloud_present, disstid, cloud_tracks)) => {
                        self.apply_cloud_favorites_sync(disstid, cloud_tracks);
                        if cloud_present == new_liked {
                            eprintln!(
                                "[api/library] favorite verified against cloud: mid={song_mid} already_liked={cloud_present}, suppressed false error ({})",
                                write_err.message
                            );
                        } else {
                            let action_label = if new_liked { "收藏" } else { "取消喜欢" };
                            self.emit_toast(
                                app,
                                "warning",
                                format!("{action_label}失败（{}），已恢复原状态", write_err.message),
                            );
                        }
                    }
                    Err(verify_err) => {
                        eprintln!(
                            "[api/library] cloud favorite verify failed ({verify_err}), rolling back local state"
                        );
                        let rollback_track = prev_fav_track.as_ref().unwrap_or(&track);
                        self.apply_online_like_local(
                            &song_mid,
                            rollback_track,
                            was_liked,
                            prev_fav_index,
                        );
                        let action_label = if new_liked { "收藏" } else { "取消喜欢" };
                        self.emit_toast(
                            app,
                            "warning",
                            format!("{action_label}失败（{}），已恢复原状态", write_err.message),
                        );
                    }
                }

                self.emit_state_changed(app)
            }
        }
    }

    async fn verify_cloud_favorites_state(
        &self,
        api: &QqMusicClient,
        cred: &Credential,
        song_mid: Option<&str>,
        song_id: u64,
    ) -> Result<(bool, Option<String>, Vec<TrackSummary>), String> {
        if let Some(fav_tid_str) = self.favorites_disstid() {
            if let Ok(disstid) = fav_tid_str.trim().parse::<u64>() {
                let (present, detail) =
                    verify_track_in_cloud_playlist(api, cred, disstid, song_mid, song_id).await?;
                return Ok((present, Some(fav_tid_str), detail.tracks));
            }
        }

        let lib = fetch_user_library(api, cred).await?;
        let target_mid = song_mid.map(str::trim).filter(|s| !s.is_empty());
        let present = lib.favorites_tracks.iter().any(|t| {
            let mid_match =
                target_mid.is_some_and(|m| t.song_mid.as_deref().map(str::trim) == Some(m));
            let id_match = song_id > 0 && t.song_id == Some(song_id);
            mid_match || id_match
        });
        Ok((present, lib.favorites_disstid, lib.favorites_tracks))
    }

    pub fn set_theme(&self, theme: ThemeMode, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.theme = theme;
        }
        if let Some(db) = self.storage() {
            let _ = db.save_theme(theme);
        }
        self.emit_state_changed(app)
    }

    pub fn set_active_route(&self, route: UiRoute, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.active_route = route;
        }
        self.emit_state_changed(app)
    }

    /// 合并新导入的本地音频曲目到 Rust 唯一事实来源并自动落盘至 SQLite
    pub fn add_local_tracks(
        &self,
        parsed: Vec<ParsedLocalTrack>,
        app: &AppHandle,
    ) -> (AppSnapshot, usize) {
        let (added, inserted_summaries, tag_loudness_entries) = {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            let mut count = 0usize;
            let mut newly_added = Vec::new();
            let mut loudness_tags: Vec<(String, f32, f32)> = Vec::new();

            for item in parsed {
                if let Some((lufs, peak)) = item.tag_loudness {
                    loudness_tags.push((item.summary.id.clone(), lufs, peak));
                }
                if !guard.local_tracks.iter().any(|t| t.id == item.summary.id) {
                    newly_added.push(item.summary.clone());
                    guard.local_tracks.push(item.summary.clone());
                    if !guard.queue.iter().any(|t| t.id == item.summary.id) {
                        let new_idx = guard.queue.len();
                        guard.queue.push(item.summary);
                        if guard.play_mode == PlayMode::Shuffle && guard.active_radio.is_none() {
                            guard.shuffle.on_insert_shifted(new_idx);
                        }
                    }
                    count += 1;
                }
            }

            if guard.current_index.is_none() && !guard.queue.is_empty() {
                guard.current_index = Some(0);
            }

            (count, newly_added, loudness_tags)
        };

        if let Some(db) = self.storage() {
            if !inserted_summaries.is_empty() {
                if let Err(err) = db.upsert_local_tracks(&inserted_summaries) {
                    eprintln!("[storage] persist local tracks failed: {err}");
                }
            }
            for (track_key, lufs, peak) in tag_loudness_entries {
                if let Err(err) = db.upsert_track_loudness(&track_key, lufs, peak, "tag") {
                    eprintln!("[storage] persist replaygain loudness failed: {err}");
                }
            }
        }

        let snapshot = self.emit_state_changed(app);
        (snapshot, added)
    }

    pub fn remove_local_track_by_path(&self, path: &str, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard
                .local_tracks
                .retain(|t| t.file_path.as_deref() != Some(path));
        }
        if let Some(db) = self.storage() {
            let _ = db.remove_local_track(path);
        }
        self.emit_state_changed(app)
    }

    pub fn list_output_devices(&self) -> Vec<AudioDeviceInfo> {
        self.engine()
            .map(|e| e.list_devices())
            .unwrap_or_default()
    }

    pub fn set_output_config(&self, config: AudioOutputConfig, app: &AppHandle) -> AppSnapshot {
        if let Some(db) = self.storage() {
            let _ = db.save_audio_output_config(&config);
        }
        if let Some(engine) = self.engine() {
            engine.set_output_config(config);
        }
        self.emit_state_changed(app)
    }

    pub fn set_loudness_config(&self, config: LoudnessNormConfig, app: &AppHandle) -> AppSnapshot {
        let clean = config.sanitized();
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.loudness_norm = clean;
        }
        if let Some(db) = self.storage() {
            let _ = db.save_loudness_norm_config(clean);
        }
        if let Some(engine) = self.engine() {
            engine.set_loudness_config(clean);
        }
        self.emit_state_changed(app)
    }

    pub fn set_track_fade_config(&self, config: TrackFadeConfig, app: &AppHandle) -> AppSnapshot {
        let clean = config.sanitized();
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.track_fade = clean;
        }
        if let Some(db) = self.storage() {
            let _ = db.save_track_fade_config(clean);
        }
        if let Some(engine) = self.engine() {
            engine.set_track_fade_config(clean);
        }
        self.emit_state_changed(app)
    }

    pub fn set_show_chorus_marker(&self, enabled: bool, app: &AppHandle) -> AppSnapshot {
        {
            let mut guard = self.inner.write().expect("AppState RwLock poisoned");
            guard.show_chorus_marker = enabled;
        }
        if let Some(db) = self.storage() {
            let _ = db.save_show_chorus_marker(enabled);
        }
        self.emit_state_changed(app)
    }

    pub fn reset_audio_engine(&self, app: &AppHandle) -> AppSnapshot {
        if let Some(engine) = self.engine() {
            engine.reset_engine();
        }
        self.emit_toast(app, "info", "已重置音频输出引擎");
        self.emit_state_changed(app)
    }

    pub fn pipeline_info(&self) -> AudioPipelineInfo {
        self.engine()
            .map(|e| e.pipeline_info())
            .unwrap_or_default()
    }
}

fn next_xorshift64(state: &mut u64) -> u64 {
    let mut x = if *state == 0 {
        0x9e37_79b9_7f4a_7c15
    } else {
        *state
    };
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn quality_display_label(q: QualityLevel) -> &'static str {
    match q {
        QualityLevel::Standard => "标准",
        QualityLevel::Hq => "HQ",
        QualityLevel::Sq => "SQ 无损",
        QualityLevel::HiRes => "Hi-Res",
    }
}

/// 纯函数行为判定规则：
/// - 完整聆听（`Complete`）：总时长 >= 30s，且自然 EOF（已播 >= 15s）或切歌前实际累计聆听 >= 75%；
/// - 秒切跳过（`QuickSkip`）：用户主动切下一首，总时长 >= 30s，且实际累计聆听在 [500ms, 15s) 之间且 < 15% 总时长。
pub fn classify_listening_feedback(
    listened_ms: u64,
    duration_ms: u64,
    is_eof: bool,
    is_user_next: bool,
) -> Option<RadioFeedbackAction> {
    if duration_ms < 30_000 {
        return None;
    }

    if (is_eof && listened_ms >= 15_000)
        || listened_ms.saturating_mul(100) >= duration_ms.saturating_mul(75)
    {
        return Some(RadioFeedbackAction::Complete);
    }

    if is_user_next
        && (500..15_000).contains(&listened_ms)
        && listened_ms.saturating_mul(100) < duration_ms.saturating_mul(15)
    {
        return Some(RadioFeedbackAction::QuickSkip);
    }

    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextIndexDecision {
    PlayIndex(usize),
    StopAtEnd,
    NeedRadioRefill,
}

/// 统一的下一首索引推进决策：
/// - 私人漫游/电台模式下（除自然 EOF 且单曲循环外）强制严格线性向前 `current + 1`，
///   严禁 `Shuffle` 随机跳回已播旧索引，也严禁 `RepeatAll` 在队尾回绕到索引 `0`；撞尾时返回 `NeedRadioRefill`。
pub fn advance_next_index(
    current: usize,
    len: usize,
    play_mode: PlayMode,
    auto_advance: bool,
    is_radio_mode: bool,
    rng_value: u64,
) -> NextIndexDecision {
    if len == 0 {
        return NextIndexDecision::StopAtEnd;
    }

    if play_mode == PlayMode::RepeatOne && auto_advance {
        return NextIndexDecision::PlayIndex(current.min(len - 1));
    }

    if is_radio_mode {
        if current + 1 < len {
            NextIndexDecision::PlayIndex(current + 1)
        } else {
            NextIndexDecision::NeedRadioRefill
        }
    } else {
        match play_mode {
            PlayMode::Shuffle if len > 1 => {
                let mut next = (rng_value as usize) % len;
                if next == current {
                    next = (next + 1) % len;
                }
                NextIndexDecision::PlayIndex(next)
            }
            PlayMode::Sequential if auto_advance && current + 1 >= len => {
                NextIndexDecision::StopAtEnd
            }
            _ => NextIndexDecision::PlayIndex((current + 1) % len),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radio_mode_advances_strictly_linearly_across_30_nexts_in_shuffle_and_repeat_all() {
        for mode in [PlayMode::Shuffle, PlayMode::RepeatAll, PlayMode::Sequential] {
            let mut queue: Vec<String> = (0..10).map(|i| format!("mid_{i}")).collect();
            let mut current = 0usize;
            let mut visited: Vec<String> = vec![queue[0].clone()];
            let mut seen_set: HashSet<String> = visited.iter().cloned().collect();
            let mut next_batch_seq = 10usize;

            for step in 0..30 {
                // 距离队尾剩余 <= 4 首时提前模拟后台预拉一批不重复新歌
                if queue.len().saturating_sub(current + 1) <= 4 {
                    for _ in 0..10 {
                        let mid = format!("mid_{next_batch_seq}");
                        next_batch_seq += 1;
                        if !seen_set.contains(&mid) && !queue.contains(&mid) {
                            queue.push(mid);
                        }
                    }
                }

                let decision = advance_next_index(
                    current,
                    queue.len(),
                    mode,
                    false,
                    true,
                    (step as u64).wrapping_mul(131) + 7,
                );
                let NextIndexDecision::PlayIndex(next_idx) = decision else {
                    panic!("expected linear forward PlayIndex, got {decision:?}");
                };
                assert_eq!(next_idx, current + 1, "radio mode must advance strictly linearly");
                current = next_idx;

                let mid = queue[current].clone();
                assert!(
                    seen_set.insert(mid.clone()),
                    "mode={mode:?} step={step}: repeated track {mid} detected!"
                );
                visited.push(mid);
            }

            assert_eq!(visited.len(), 31);

            // 撞到队尾时（无预拉追加）绝不能回绕到索引 0，必须返回 NeedRadioRefill
            let at_end = advance_next_index(queue.len() - 1, queue.len(), mode, false, true, 42);
            assert_eq!(at_end, NextIndexDecision::NeedRadioRefill);
        }
    }

    #[test]
    fn classifies_complete_and_quick_skip_listening_feedback_accurately() {
        // 自然播完 240s 歌曲 -> Complete
        assert_eq!(
            classify_listening_feedback(235_000, 240_000, true, false),
            Some(RadioFeedbackAction::Complete)
        );
        // 切歌前听满 75%（180s / 240s）-> Complete
        assert_eq!(
            classify_listening_feedback(180_000, 240_000, false, true),
            Some(RadioFeedbackAction::Complete)
        );
        // 用户主动切歌且仅听 6s（< 15s 且 < 15%）-> QuickSkip
        assert_eq!(
            classify_listening_feedback(6_000, 240_000, false, true),
            Some(RadioFeedbackAction::QuickSkip)
        );
        // 刚点播 200ms 误触或加载失败 -> 不误判秒切
        assert_eq!(
            classify_listening_feedback(200, 240_000, false, true),
            None
        );
        // 中途听了 40s 后切歌 -> 中性，不记秒切也不记完整聆听
        assert_eq!(
            classify_listening_feedback(40_000, 240_000, false, true),
            None
        );
    }

    #[test]
    fn fisher_yates_shuffle_deck_no_repeat_backtracks_and_preserves_manual_pick_history() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut rng = || next_xorshift64(&mut seed);
        let len = 10usize;
        let mut deck = ShuffleDeck::default();

        // 1. 切入随机模式：当前曲目 3 置顶在 order[0]，pos = 0
        deck.rebuild(len, Some(3), None, &mut rng);
        assert_eq!(deck.order.len(), len);
        assert_eq!(deck.pos, 0);
        assert_eq!(deck.order[0], 3);

        // 2. 整轮听完 10 首绝不重复
        let mut round1 = vec![deck.order[0]];
        let mut cur = deck.order[0];
        for _ in 1..len {
            cur = deck.next(len, cur, &mut rng).expect("next in round 1");
            round1.push(cur);
        }
        let unique_r1: HashSet<usize> = round1.iter().copied().collect();
        assert_eq!(unique_r1.len(), len, "first shuffle round must visit every track once");

        // 3. 连续按 4 次“上一首”精准回溯，再按 4 次“下一首”沿原路径走回
        let mut backtracked = Vec::new();
        for _ in 0..4 {
            cur = deck.prev(len, cur, &mut rng).expect("prev backtrack");
            backtracked.push(cur);
        }
        assert_eq!(
            backtracked,
            vec![round1[8], round1[7], round1[6], round1[5]],
            "prev must accurately walk backward through actual playback history"
        );
        let mut walked_forward = Vec::new();
        for _ in 0..4 {
            cur = deck.next(len, cur, &mut rng).expect("next forward along history");
            walked_forward.push(cur);
        }
        assert_eq!(
            walked_forward,
            vec![round1[6], round1[7], round1[8], round1[9]],
            "next after prev must walk forward along the exact same history path"
        );

        // 4. 回溯到 pos == 0 后再按“上一首”返回 None（回到当前曲目 0ms，绝不跳去随机新歌）
        for _ in 0..(len - 1) {
            cur = deck.prev(len, cur, &mut rng).expect("walk back to start");
        }
        assert_eq!(deck.pos, 0);
        assert_eq!(cur, round1[0]);
        assert_eq!(deck.prev(len, cur, &mut rng), None);

        // 5. 推进到末尾后再按“下一首”开启新一轮，确保新轮首曲 != 上一轮末曲
        for _ in 1..len {
            cur = deck.next(len, cur, &mut rng).expect("advance to end");
        }
        let last_of_round1 = cur;
        let first_of_round2 = deck.next(len, cur, &mut rng).expect("start round 2");
        assert_eq!(deck.pos, 0);
        assert_ne!(
            first_of_round2, last_of_round1,
            "new shuffle round must not immediately repeat last track of previous round"
        );

        // 6. 随机模式下手动点播（后段未播曲目 + 前段已播曲目）：保留已听历史，点播后按“上一首”精准回原曲
        cur = first_of_round2;
        let second = deck.next(len, cur, &mut rng).expect("second track");
        cur = second;
        let unplayed_target = deck.order[deck.pos + 3];
        deck.select_manual_track(len, Some(cur), unplayed_target, &mut rng);
        assert_eq!(deck.order[deck.pos], unplayed_target);
        cur = unplayed_target;
        assert_eq!(
            deck.prev(len, cur, &mut rng),
            Some(second),
            "prev after manually picking an unplayed track must return to track before pick"
        );
        cur = second;

        // 点播已在历史前段的曲目 first_of_round2
        deck.select_manual_track(len, Some(cur), first_of_round2, &mut rng);
        assert_eq!(deck.order[deck.pos], first_of_round2);
        cur = first_of_round2;
        assert_eq!(
            deck.prev(len, cur, &mut rng),
            Some(second),
            "prev after manually picking a previously played track must return to track before pick"
        );

        // 7. “下一首播放”插队与队列删除同步修正索引，绝不越界
        let mut q_len = len + 1;
        deck.on_insert_at_next(2);
        assert_eq!(deck.order[deck.pos + 1], 2);
        let cur_before_remove = deck.order[deck.pos];
        deck.on_remove_at(2);
        q_len -= 1;
        assert!(deck.order.iter().all(|&i| i < q_len));
        assert!(deck.pos < deck.order.len());
        let expected_cur = if cur_before_remove > 2 {
            cur_before_remove - 1
        } else {
            cur_before_remove
        };
        assert_eq!(deck.order[deck.pos], expected_cur);
    }
}
