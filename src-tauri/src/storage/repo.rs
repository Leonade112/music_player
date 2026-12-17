//! SQLite 领域仓储操作：应用偏好设置、单账号凭证、本地曲库与设备标识持久化。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::api::client::NetworkProxyConfig;
use crate::api::credential::{Credential, LoginType, StoredCredentialRecord};
use crate::audio::engine::AudioOutputConfig;
use crate::audio::loudness::{LoudnessNormConfig, DEFAULT_TARGET_LUFS};
use crate::audio::output::{TrackFadeConfig, DEFAULT_TRACK_FADE_MS};
use crate::core::state::{
    PlayMode, QualityLevel, ThemeMode, TrackSourceKind, TrackSummary, WindowGeometry,
};
use crate::lyric::palette::CoverPalette;
use crate::lyric::parser::LyricDocument;
use crate::platform::hotkey::GlobalHotkeyBindings;
use crate::storage::cache::{CacheStats, CachedAudioEntryView, DEFAULT_MAX_CACHE_MB};
use crate::storage::db::StorageDb;

const KEY_THEME: &str = "theme";
const KEY_VOLUME: &str = "volume";
const KEY_PLAY_MODE: &str = "play_mode";
const KEY_QUALITY: &str = "quality";
const KEY_AUDIO_OUTPUT: &str = "audio_output_config";
const KEY_WINDOW_GEOMETRY: &str = "window_geometry";
const KEY_DEVICE_QIMEI: &str = "device_qimei";
const KEY_DEVICE_GUID: &str = "device_guid";
const KEY_LIKED_TRACK_IDS: &str = "liked_track_ids";
const KEY_SEARCH_HISTORY: &str = "search_history";
const KEY_CACHE_LIMIT_MB: &str = "cache_limit_mb";
const KEY_CACHED_TRACK_META_PREFIX: &str = "cached_track_meta:";
const KEY_SHOW_LYRIC_TRANS: &str = "show_lyric_trans";
const KEY_SHOW_LYRIC_ROMA: &str = "show_lyric_roma";
const KEY_NETWORK_PROXY: &str = "network_proxy_config";
const KEY_GLOBAL_HOTKEYS_ENABLED: &str = "global_hotkeys_enabled";
const KEY_GLOBAL_HOTKEYS_BINDINGS: &str = "global_hotkeys_bindings";
const KEY_ROAM_DISCOVERY_MODE: &str = "roam_discovery_mode";
const KEY_LOUDNESS_NORM_ENABLED: &str = "loudness_norm_enabled";
const KEY_LOUDNESS_TARGET_LUFS: &str = "loudness_target_lufs";
const KEY_SHOW_CHORUS_MARKER: &str = "show_chorus_marker";
const KEY_TRACK_FADE_ENABLED: &str = "track_fade_enabled";
const KEY_TRACK_FADE_MS: &str = "track_fade_ms";

const QUICK_SKIP_COOLDOWN_SECS: i64 = 30 * 24 * 60 * 60;
const FEEDBACK_DECAY_HALF_LIFE_DAYS: f64 = 14.0;
const RADIO_SEEN_RETENTION_SECS: i64 = 7 * 24 * 60 * 60;
const RADIO_SEEN_MAX_ENTRIES: usize = 1000;

/// 私人漫游探索比例偏好（默认纯挖新歌）
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum RoamDiscoveryMode {
    #[default]
    PureDiscovery,
    Balanced,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RadioFeedbackAction {
    Like,
    Complete,
    QuickSkip,
    Dislike,
}

impl RadioFeedbackAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Like => "like",
            Self::Complete => "complete",
            Self::QuickSkip => "quick_skip",
            Self::Dislike => "dislike",
        }
    }

    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw {
            "like" => Some(Self::Like),
            "complete" => Some(Self::Complete),
            "quick_skip" => Some(Self::QuickSkip),
            "dislike" => Some(Self::Dislike),
            _ => None,
        }
    }

    pub fn base_weight(self) -> f64 {
        match self {
            Self::Like => 6.0,
            Self::Complete => 3.0,
            Self::QuickSkip => -2.5,
            Self::Dislike => -10.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DislikedTrackRecord {
    pub song_mid: String,
    pub song_id: Option<u64>,
    pub title: String,
    pub artist: String,
    pub singer_mid: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RadioFeedbackStats {
    pub complete_count: usize,
    pub like_count: usize,
    pub quick_skip_count: usize,
    pub disliked_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct RadioFeedbackProfile {
    /// 永久屏蔽清单（`radio_disliked_tracks`）
    pub disliked_mids: HashSet<String>,
    /// 近 30 天内 `quick_skip` 冷却曲目集合
    pub quick_skip_cooldown_mids: HashSet<String>,
    /// 各 `singer_mid` 与规范化 `artist` 名称的实时时间衰减偏好分
    pub artist_scores: HashMap<String, f64>,
    /// 按近期正向分降序排列的高分正向种子 `song_id` 列表
    pub positive_seed_song_ids: Vec<u64>,
    pub stats: RadioFeedbackStats,
}

pub fn normalize_artist_key(artist: &str) -> String {
    artist.trim().to_ascii_lowercase()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadedTrackRecord {
    pub song_mid: String,
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub quality: String,
    pub file_path: String,
    pub file_size: u64,
    pub cover_url: Option<String>,
    pub downloaded_at: i64,
    pub track: TrackSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackLoudnessRecord {
    pub track_key: String,
    pub integrated_lufs: f32,
    pub sample_peak: f32,
    pub source: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct PersistedPreferences {
    pub theme: Option<ThemeMode>,
    pub volume: Option<f32>,
    pub play_mode: Option<PlayMode>,
    pub quality: Option<QualityLevel>,
    pub audio_output: Option<AudioOutputConfig>,
    pub window_geometry: Option<WindowGeometry>,
    pub liked_track_ids: Vec<String>,
    pub show_lyric_trans: Option<bool>,
    pub show_lyric_roma: Option<bool>,
    pub network_proxy: Option<NetworkProxyConfig>,
    pub global_hotkeys_enabled: Option<bool>,
    pub global_hotkeys_bindings: Option<GlobalHotkeyBindings>,
    pub roam_discovery_mode: Option<RoamDiscoveryMode>,
    pub loudness_norm: Option<LoudnessNormConfig>,
    pub show_chorus_marker: Option<bool>,
    pub track_fade: Option<TrackFadeConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CredentialExtra {
    avatar_data_url: Option<String>,
    vip_label: Option<String>,
}

fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl StorageDb {
    pub fn get_setting(&self, key: &str) -> Result<Option<String>, String> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
        })
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), String> {
        let now = unix_timestamp_secs();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO app_settings (key, value, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET
                   value = excluded.value,
                   updated_at = excluded.updated_at",
                params![key, value, now],
            )?;
            Ok(())
        })
    }

    pub fn get_or_create_device_identity(&self) -> Result<(String, String), String> {
        let qimei = match self.get_setting(KEY_DEVICE_QIMEI)? {
            Some(existing) if !existing.trim().is_empty() => existing,
            _ => {
                // 生成 36 位稳定设备标识（类似 QIMEI36 格式）并持久化
                let raw = format!(
                    "{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                );
                let generated = raw[..36].to_ascii_lowercase();
                self.set_setting(KEY_DEVICE_QIMEI, &generated)?;
                generated
            }
        };

        let guid = match self.get_setting(KEY_DEVICE_GUID)? {
            Some(existing) if !existing.trim().is_empty() => existing,
            _ => {
                let generated = uuid::Uuid::new_v4().simple().to_string();
                self.set_setting(KEY_DEVICE_GUID, &generated)?;
                generated
            }
        };

        Ok((qimei, guid))
    }

    pub fn load_preferences(&self) -> Result<PersistedPreferences, String> {
        let theme = self
            .get_setting(KEY_THEME)?
            .and_then(|v| serde_json::from_str::<ThemeMode>(&v).ok());
        let volume = self
            .get_setting(KEY_VOLUME)?
            .and_then(|v| v.parse::<f32>().ok())
            .map(|v| v.clamp(0.0, 1.0));
        let play_mode = self
            .get_setting(KEY_PLAY_MODE)?
            .and_then(|v| serde_json::from_str::<PlayMode>(&v).ok());
        let quality = self
            .get_setting(KEY_QUALITY)?
            .and_then(|v| serde_json::from_str::<QualityLevel>(&v).ok());
        let audio_output = self
            .get_setting(KEY_AUDIO_OUTPUT)?
            .and_then(|v| serde_json::from_str::<AudioOutputConfig>(&v).ok());
        let window_geometry = self
            .get_setting(KEY_WINDOW_GEOMETRY)?
            .and_then(|v| serde_json::from_str::<WindowGeometry>(&v).ok());
        let liked_track_ids = self
            .get_setting(KEY_LIKED_TRACK_IDS)?
            .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
            .unwrap_or_default();
        let show_lyric_trans = self
            .get_setting(KEY_SHOW_LYRIC_TRANS)?
            .and_then(|v| v.parse::<bool>().ok());
        let show_lyric_roma = self
            .get_setting(KEY_SHOW_LYRIC_ROMA)?
            .and_then(|v| v.parse::<bool>().ok());
        let network_proxy = self
            .get_setting(KEY_NETWORK_PROXY)?
            .and_then(|v| serde_json::from_str::<NetworkProxyConfig>(&v).ok());
        let global_hotkeys_enabled = self
            .get_setting(KEY_GLOBAL_HOTKEYS_ENABLED)?
            .and_then(|v| v.parse::<bool>().ok());
        let global_hotkeys_bindings = self
            .get_setting(KEY_GLOBAL_HOTKEYS_BINDINGS)?
            .and_then(|v| serde_json::from_str::<GlobalHotkeyBindings>(&v).ok());
        let roam_discovery_mode = self
            .get_setting(KEY_ROAM_DISCOVERY_MODE)?
            .and_then(|v| serde_json::from_str::<RoamDiscoveryMode>(&v).ok());
        let loudness_enabled = self
            .get_setting(KEY_LOUDNESS_NORM_ENABLED)?
            .and_then(|v| v.parse::<bool>().ok());
        let loudness_target = self
            .get_setting(KEY_LOUDNESS_TARGET_LUFS)?
            .and_then(|v| v.parse::<f32>().ok());
        let loudness_norm = if loudness_enabled.is_some() || loudness_target.is_some() {
            Some(
                LoudnessNormConfig {
                    enabled: loudness_enabled.unwrap_or(false),
                    target_lufs: loudness_target.unwrap_or(DEFAULT_TARGET_LUFS),
                }
                .sanitized(),
            )
        } else {
            None
        };

        Ok(PersistedPreferences {
            theme,
            volume,
            play_mode,
            quality,
            audio_output,
            window_geometry,
            liked_track_ids,
            show_lyric_trans,
            show_lyric_roma,
            network_proxy,
            global_hotkeys_enabled,
            global_hotkeys_bindings,
            roam_discovery_mode,
            loudness_norm,
            show_chorus_marker: self
                .get_setting(KEY_SHOW_CHORUS_MARKER)?
                .and_then(|s| match s.trim() {
                    "true" | "1" => Some(true),
                    "false" | "0" => Some(false),
                    _ => None,
                }),
            track_fade: {
                let enabled_opt = self
                    .get_setting(KEY_TRACK_FADE_ENABLED)?
                    .and_then(|s| match s.trim() {
                        "true" | "1" => Some(true),
                        "false" | "0" => Some(false),
                        _ => None,
                    });
                let ms_opt = self
                    .get_setting(KEY_TRACK_FADE_MS)?
                    .and_then(|s| s.trim().parse::<u32>().ok());
                if enabled_opt.is_some() || ms_opt.is_some() {
                    Some(
                        TrackFadeConfig {
                            enabled: enabled_opt.unwrap_or(true),
                            duration_ms: ms_opt.unwrap_or(DEFAULT_TRACK_FADE_MS),
                        }
                        .sanitized(),
                    )
                } else {
                    None
                }
            },
        })
    }

    pub fn save_theme(&self, theme: ThemeMode) -> Result<(), String> {
        let json = serde_json::to_string(&theme).map_err(|e| e.to_string())?;
        self.set_setting(KEY_THEME, &json)
    }

    pub fn save_volume(&self, volume: f32) -> Result<(), String> {
        self.set_setting(KEY_VOLUME, &format!("{:.4}", volume.clamp(0.0, 1.0)))
    }

    pub fn save_play_mode(&self, mode: PlayMode) -> Result<(), String> {
        let json = serde_json::to_string(&mode).map_err(|e| e.to_string())?;
        self.set_setting(KEY_PLAY_MODE, &json)
    }

    pub fn save_quality(&self, quality: QualityLevel) -> Result<(), String> {
        let json = serde_json::to_string(&quality).map_err(|e| e.to_string())?;
        self.set_setting(KEY_QUALITY, &json)
    }

    pub fn save_audio_output_config(&self, config: &AudioOutputConfig) -> Result<(), String> {
        let json = serde_json::to_string(config).map_err(|e| e.to_string())?;
        self.set_setting(KEY_AUDIO_OUTPUT, &json)
    }

    pub fn save_window_geometry(&self, geo: WindowGeometry) -> Result<(), String> {
        let json = serde_json::to_string(&geo).map_err(|e| e.to_string())?;
        self.set_setting(KEY_WINDOW_GEOMETRY, &json)
    }

    pub fn save_liked_track_ids(&self, ids: &[String]) -> Result<(), String> {
        let json = serde_json::to_string(ids).map_err(|e| e.to_string())?;
        self.set_setting(KEY_LIKED_TRACK_IDS, &json)
    }

    pub fn save_lyric_prefs(&self, show_trans: bool, show_roma: bool) -> Result<(), String> {
        self.set_setting(KEY_SHOW_LYRIC_TRANS, if show_trans { "true" } else { "false" })?;
        self.set_setting(KEY_SHOW_LYRIC_ROMA, if show_roma { "true" } else { "false" })
    }

    pub fn save_network_proxy(&self, config: &NetworkProxyConfig) -> Result<(), String> {
        let json = serde_json::to_string(config).map_err(|e| e.to_string())?;
        self.set_setting(KEY_NETWORK_PROXY, &json)
    }

    pub fn save_global_hotkeys_enabled(&self, enabled: bool) -> Result<(), String> {
        self.set_setting(
            KEY_GLOBAL_HOTKEYS_ENABLED,
            if enabled { "true" } else { "false" },
        )
    }

    pub fn save_global_hotkeys_bindings(
        &self,
        bindings: &GlobalHotkeyBindings,
    ) -> Result<(), String> {
        let json = serde_json::to_string(bindings).map_err(|e| e.to_string())?;
        self.set_setting(KEY_GLOBAL_HOTKEYS_BINDINGS, &json)
    }

    pub fn save_roam_discovery_mode(&self, mode: RoamDiscoveryMode) -> Result<(), String> {
        let json = serde_json::to_string(&mode).map_err(|e| e.to_string())?;
        self.set_setting(KEY_ROAM_DISCOVERY_MODE, &json)
    }

    pub fn save_loudness_norm_config(&self, config: LoudnessNormConfig) -> Result<(), String> {
        let clean = config.sanitized();
        self.set_setting(
            KEY_LOUDNESS_NORM_ENABLED,
            if clean.enabled { "true" } else { "false" },
        )?;
        self.set_setting(KEY_LOUDNESS_TARGET_LUFS, &format!("{:.1}", clean.target_lufs))
    }

    pub fn save_show_chorus_marker(&self, enabled: bool) -> Result<(), String> {
        self.set_setting(
            KEY_SHOW_CHORUS_MARKER,
            if enabled { "true" } else { "false" },
        )
    }

    pub fn save_track_fade_config(&self, config: TrackFadeConfig) -> Result<(), String> {
        let clean = config.sanitized();
        self.set_setting(
            KEY_TRACK_FADE_ENABLED,
            if clean.enabled { "true" } else { "false" },
        )?;
        self.set_setting(KEY_TRACK_FADE_MS, &clean.duration_ms.to_string())
    }

    pub fn get_track_loudness(&self, track_key: &str) -> Result<Option<TrackLoudnessRecord>, String> {
        let trimmed = track_key.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT track_key, integrated_lufs, sample_peak, source, updated_at
                 FROM track_loudness
                 WHERE track_key = ?1",
                params![trimmed],
                |row| {
                    Ok(TrackLoudnessRecord {
                        track_key: row.get(0)?,
                        integrated_lufs: row.get::<_, f64>(1)? as f32,
                        sample_peak: row.get::<_, f64>(2)? as f32,
                        source: row.get(3)?,
                        updated_at: row.get(4)?,
                    })
                },
            )
            .optional()
        })
    }

    pub fn upsert_track_loudness(
        &self,
        track_key: &str,
        integrated_lufs: f32,
        sample_peak: f32,
        source: &str,
    ) -> Result<(), String> {
        let trimmed = track_key.trim();
        if trimmed.is_empty() || !integrated_lufs.is_finite() || !sample_peak.is_finite() {
            return Ok(());
        }
        let now = unix_timestamp_secs();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO track_loudness (track_key, integrated_lufs, sample_peak, source, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(track_key) DO UPDATE SET
                    integrated_lufs = excluded.integrated_lufs,
                    sample_peak = excluded.sample_peak,
                    source = excluded.source,
                    updated_at = excluded.updated_at",
                params![
                    trimmed,
                    f64::from(integrated_lufs),
                    f64::from(sample_peak.clamp(0.0, 4.0)),
                    source,
                    now
                ],
            )?;
            Ok(())
        })
    }

    /// 持久化单账号登录凭证与用户资料（`id = 1` 唯一约束）
    pub fn save_credential(&self, record: &StoredCredentialRecord) -> Result<(), String> {
        let now = unix_timestamp_secs();
        let extra = CredentialExtra {
            avatar_data_url: record.avatar_data_url.clone(),
            vip_label: record.vip_label.clone(),
        };
        let extra_json = serde_json::to_string(&extra).unwrap_or_else(|_| "{}".to_string());
        let login_type_str = match record.credential.login_type {
            LoginType::Wechat => "wechat",
            LoginType::Qq => "qq",
        };

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO auth_credentials (
                    id, login_type, musicid, str_musicid, musickey, refresh_key, refresh_idx,
                    openid, unionid, encrypt_uin, nick, avatar_url, vip_level, is_green_vip,
                    extra_json, expires_at, updated_at
                 ) VALUES (
                    1, ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16
                 )
                 ON CONFLICT(id) DO UPDATE SET
                    login_type = excluded.login_type,
                    musicid = excluded.musicid,
                    str_musicid = excluded.str_musicid,
                    musickey = excluded.musickey,
                    refresh_key = excluded.refresh_key,
                    refresh_idx = excluded.refresh_idx,
                    openid = excluded.openid,
                    unionid = excluded.unionid,
                    encrypt_uin = excluded.encrypt_uin,
                    nick = excluded.nick,
                    avatar_url = excluded.avatar_url,
                    vip_level = excluded.vip_level,
                    is_green_vip = excluded.is_green_vip,
                    extra_json = excluded.extra_json,
                    expires_at = excluded.expires_at,
                    updated_at = excluded.updated_at",
                params![
                    login_type_str,
                    record.credential.musicid as i64,
                    record.credential.str_musicid,
                    record.credential.musickey,
                    record.credential.refresh_key,
                    record.credential.refresh_idx,
                    record.credential.openid,
                    record.credential.unionid,
                    record.credential.encrypt_uin,
                    record.nick,
                    record.avatar_url,
                    record.vip_level as i64,
                    i64::from(record.is_green_vip),
                    extra_json,
                    record.credential.expires_at,
                    now
                ],
            )?;
            Ok(())
        })
    }

    pub fn load_credential(&self) -> Result<Option<StoredCredentialRecord>, String> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT login_type, musicid, str_musicid, musickey, refresh_key, refresh_idx,
                        openid, unionid, encrypt_uin, nick, avatar_url, vip_level, is_green_vip,
                        extra_json, expires_at
                 FROM auth_credentials WHERE id = 1",
                [],
                |row| {
                    let login_type_str: String = row.get::<_, Option<String>>(0)?.unwrap_or_default();
                    let login_type = if login_type_str == "wechat" {
                        LoginType::Wechat
                    } else {
                        LoginType::Qq
                    };
                    let musicid_raw: i64 = row.get::<_, Option<i64>>(1)?.unwrap_or(0);
                    let str_musicid: String = row
                        .get::<_, Option<String>>(2)?
                        .unwrap_or_else(|| musicid_raw.max(0).to_string());
                    let musickey: String = row.get::<_, Option<String>>(3)?.unwrap_or_default();
                    let refresh_key: String = row.get::<_, Option<String>>(4)?.unwrap_or_default();
                    let refresh_idx: String = row.get::<_, Option<String>>(5)?.unwrap_or_default();
                    let openid: String = row.get::<_, Option<String>>(6)?.unwrap_or_default();
                    let unionid: String = row.get::<_, Option<String>>(7)?.unwrap_or_default();
                    let encrypt_uin: String = row.get::<_, Option<String>>(8)?.unwrap_or_default();
                    let nick: String = row.get::<_, Option<String>>(9)?.unwrap_or_default();
                    let avatar_url: Option<String> = row.get(10)?;
                    let vip_level: i64 = row.get::<_, Option<i64>>(11)?.unwrap_or(0);
                    let is_green_vip: i64 = row.get::<_, Option<i64>>(12)?.unwrap_or(0);
                    let extra_json: Option<String> = row.get(13)?;
                    let expires_at: i64 = row.get::<_, Option<i64>>(14)?.unwrap_or(0);

                    let extra = extra_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str::<CredentialExtra>(s).ok())
                        .unwrap_or_default();

                    Ok(StoredCredentialRecord {
                        credential: Credential {
                            login_type,
                            musicid: musicid_raw.max(0) as u64,
                            str_musicid,
                            musickey,
                            refresh_key,
                            refresh_idx,
                            openid,
                            unionid,
                            encrypt_uin,
                            expires_at,
                        },
                        nick,
                        avatar_url,
                        avatar_data_url: extra.avatar_data_url,
                        vip_level: vip_level.max(0) as u32,
                        is_green_vip: is_green_vip != 0,
                        vip_label: extra.vip_label,
                    })
                },
            )
            .optional()
        })
    }

    pub fn clear_credential(&self) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM auth_credentials WHERE id = 1", [])?;
            Ok(())
        })
    }

    /// 批量写入或更新本地导入的音频曲目
    pub fn upsert_local_tracks(&self, tracks: &[TrackSummary]) -> Result<(), String> {
        let now = unix_timestamp_secs();
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "INSERT INTO local_tracks (
                    path, title, artist, album, duration_ms, sample_rate, bit_depth,
                    format, cover_data_url, added_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(path) DO UPDATE SET
                    title = excluded.title,
                    artist = excluded.artist,
                    album = excluded.album,
                    duration_ms = excluded.duration_ms,
                    sample_rate = excluded.sample_rate,
                    bit_depth = excluded.bit_depth,
                    format = excluded.format,
                    cover_data_url = excluded.cover_data_url",
            )?;

            for track in tracks {
                let Some(path) = &track.file_path else {
                    continue;
                };
                stmt.execute(params![
                    path,
                    track.title,
                    track.artist,
                    track.album,
                    track.duration_ms as i64,
                    track.sample_rate.map(i64::from),
                    track.bit_depth.map(i64::from),
                    track.format_spec,
                    track.cover_data_url,
                    now
                ])?;
            }
            Ok(())
        })
    }

    /// 加载持久化的本地曲库，并自动过滤磁盘上已不存在的失效路径
    pub fn load_valid_local_tracks(&self, verify_disk_exists: bool) -> Result<Vec<TrackSummary>, String> {
        let rows = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT path, title, artist, album, duration_ms, sample_rate, bit_depth,
                        format, cover_data_url
                 FROM local_tracks
                 ORDER BY added_at ASC, rowid ASC",
            )?;
            let mapped = stmt.query_map([], |row| {
                let path: String = row.get(0)?;
                let title: String = row.get(1)?;
                let artist: String = row.get(2)?;
                let album: String = row.get(3)?;
                let duration_ms: i64 = row.get(4)?;
                let sample_rate: Option<i64> = row.get(5)?;
                let bit_depth: Option<i64> = row.get(6)?;
                let format_spec: Option<String> = row.get(7)?;
                let cover_data_url: Option<String> = row.get(8)?;
                Ok((
                    path,
                    title,
                    artist,
                    album,
                    duration_ms.max(0) as u64,
                    sample_rate.map(|v| v.max(0) as u32),
                    bit_depth.map(|v| v.max(0) as u8),
                    format_spec,
                    cover_data_url,
                ))
            })?;

            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })?;

        let mut valid_tracks = Vec::new();
        let mut stale_paths = Vec::new();

        for (
            path,
            title,
            artist,
            album,
            duration_ms,
            sample_rate,
            bit_depth,
            format_spec,
            cover_data_url,
        ) in rows
        {
            if verify_disk_exists && !Path::new(&path).is_file() {
                stale_paths.push(path);
                continue;
            }
            valid_tracks.push(rebuild_local_track_summary(
                path,
                title,
                artist,
                album,
                duration_ms,
                sample_rate,
                bit_depth,
                format_spec,
                cover_data_url,
            ));
        }

        if !stale_paths.is_empty() {
            let _ = self.with_conn(|conn| {
                let mut stmt = conn.prepare("DELETE FROM local_tracks WHERE path = ?1")?;
                for p in &stale_paths {
                    stmt.execute(params![p])?;
                }
                Ok(())
            });
        }

        Ok(valid_tracks)
    }

    pub fn remove_local_track(&self, path: &str) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM local_tracks WHERE path = ?1", params![path])?;
            Ok(())
        })
    }

    /* ==================== 最近播放持久化（本地 + 在线统一记录） ==================== */

    pub fn record_recent_play(&self, track: &TrackSummary) -> Result<(), String> {
        let now = unix_timestamp_secs();
        let source = match track.source_kind {
            TrackSourceKind::Online => "online",
            TrackSourceKind::Local => "local",
            TrackSourceKind::Builtin => "builtin",
        };
        let payload = serde_json::to_string(track).map_err(|e| e.to_string())?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO recent_plays (track_id, source, payload_json, played_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(track_id) DO UPDATE SET
                   source = excluded.source,
                   payload_json = excluded.payload_json,
                   played_at = excluded.played_at",
                params![track.id, source, payload, now],
            )?;
            // 仅保留最近 200 条记录，保持数据库精简
            conn.execute(
                "DELETE FROM recent_plays WHERE track_id NOT IN (
                    SELECT track_id FROM recent_plays ORDER BY played_at DESC LIMIT 200
                 )",
                [],
            )?;
            Ok(())
        })
    }

    pub fn load_recent_plays(&self, limit: usize) -> Result<Vec<TrackSummary>, String> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT payload_json FROM recent_plays ORDER BY played_at DESC LIMIT ?1",
            )?;
            let mapped = stmt.query_map(params![limit as i64], |row| row.get::<_, String>(0))?;
            let mut out = Vec::new();
            for item in mapped {
                let json = item?;
                if let Ok(track) = serde_json::from_str::<TrackSummary>(&json) {
                    if track.is_local {
                        if let Some(ref p) = track.file_path {
                            if !Path::new(p).is_file() {
                                continue;
                            }
                        }
                    }
                    out.push(track);
                }
            }
            Ok(out)
        })
    }

    /* ==================== 搜索历史持久化 ==================== */

    pub fn load_search_history(&self) -> Result<Vec<String>, String> {
        Ok(self
            .get_setting(KEY_SEARCH_HISTORY)?
            .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
            .unwrap_or_default())
    }

    pub fn push_search_history(&self, query: &str) -> Result<Vec<String>, String> {
        let trimmed = query.trim();
        let mut list = self.load_search_history()?;
        if trimmed.is_empty() {
            return Ok(list);
        }
        list.retain(|item| !item.eq_ignore_ascii_case(trimmed));
        list.insert(0, trimmed.to_string());
        list.truncate(16);
        let json = serde_json::to_string(&list).map_err(|e| e.to_string())?;
        self.set_setting(KEY_SEARCH_HISTORY, &json)?;
        Ok(list)
    }

    pub fn clear_search_history(&self) -> Result<(), String> {
        self.set_setting(KEY_SEARCH_HISTORY, "[]")
    }

    /* ==================== 边听边存音频/封面缓存与 LRU 淘汰 ==================== */

    pub fn get_cache_limit_mb(&self) -> Result<u64, String> {
        Ok(self
            .get_setting(KEY_CACHE_LIMIT_MB)?
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v >= 128)
            .unwrap_or(DEFAULT_MAX_CACHE_MB))
    }

    pub fn set_cache_limit_mb(&self, limit_mb: u64) -> Result<u64, String> {
        let clamped = limit_mb.clamp(256, 32_768);
        self.set_setting(KEY_CACHE_LIMIT_MB, &clamped.to_string())?;
        let _ = self.enforce_audio_lru_limit(clamped * 1024 * 1024, None);
        Ok(clamped)
    }

    pub fn upsert_cache_entry(
        &self,
        cache_key: &str,
        kind: &str,
        file_path: &str,
        size_bytes: u64,
        quality: Option<&str>,
    ) -> Result<(), String> {
        let now = unix_timestamp_secs();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO cache_entries (cache_key, kind, file_path, size_bytes, quality, last_accessed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(cache_key) DO UPDATE SET
                   file_path = excluded.file_path,
                   size_bytes = excluded.size_bytes,
                   quality = excluded.quality,
                   last_accessed_at = excluded.last_accessed_at",
                params![cache_key, kind, file_path, size_bytes as i64, quality, now],
            )?;
            Ok(())
        })
    }

    pub fn touch_cache_entry(&self, cache_key: &str) -> Result<(), String> {
        let now = unix_timestamp_secs();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE cache_entries SET last_accessed_at = ?2 WHERE cache_key = ?1",
                params![cache_key, now],
            )?;
            Ok(())
        })
    }

    /// 查找完整音频缓存文件（校验磁盘存在且非空，并刷新 LRU 访问时间）
    pub fn get_valid_audio_cache_path(&self, cache_key: &str) -> Result<Option<String>, String> {
        let found: Option<String> = self.with_conn(|conn| {
            conn.query_row(
                "SELECT file_path FROM cache_entries WHERE cache_key = ?1 AND kind = 'audio'",
                params![cache_key],
                |row| row.get(0),
            )
            .optional()
        })?;

        if let Some(path) = found {
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.is_file() && meta.len() > 0 {
                    let _ = self.touch_cache_entry(cache_key);
                    return Ok(Some(path));
                }
            }
            // 磁盘文件已丢失，清理脏索引
            let _ = self.with_conn(|conn| {
                conn.execute(
                    "DELETE FROM cache_entries WHERE cache_key = ?1",
                    params![cache_key],
                )?;
                Ok(())
            });
        }
        Ok(None)
    }

    pub fn is_song_mid_cached(&self, song_mid: &str) -> bool {
        let prefix = format!("{song_mid}_%");
        self.with_conn(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(1) FROM cache_entries WHERE kind = 'audio' AND cache_key LIKE ?1",
                params![prefix],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
        .unwrap_or(false)
    }

    pub fn save_cached_track_meta(&self, cache_key: &str, track: &TrackSummary) -> Result<(), String> {
        let mut copy = track.clone();
        copy.is_cached = true;
        let json = serde_json::to_string(&copy).map_err(|e| e.to_string())?;
        self.set_setting(&format!("{KEY_CACHED_TRACK_META_PREFIX}{cache_key}"), &json)
    }

    pub fn list_known_cache_paths(&self, kind: &str) -> Result<Vec<String>, String> {
        self.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT file_path FROM cache_entries WHERE kind = ?1")?;
            let mapped = stmt.query_map(params![kind], |row| row.get::<_, String>(0))?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })
    }

    pub fn list_cached_audio_entries(&self) -> Result<Vec<CachedAudioEntryView>, String> {
        let rows = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT cache_key, file_path, size_bytes, quality, last_accessed_at
                 FROM cache_entries
                 WHERE kind = 'audio'
                 ORDER BY last_accessed_at DESC",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            Ok(out)
        })?;

        let mut list = Vec::new();
        for (cache_key, file_path, size_bytes, quality, last_accessed_at) in rows {
            if !Path::new(&file_path).is_file() {
                continue;
            }
            let song_mid = cache_key
                .rsplit_once('_')
                .map(|(m, _)| m.to_string())
                .unwrap_or_else(|| cache_key.clone());
            let track = self
                .get_setting(&format!("{KEY_CACHED_TRACK_META_PREFIX}{cache_key}"))
                .ok()
                .flatten()
                .and_then(|j| serde_json::from_str::<TrackSummary>(&j).ok());
            list.push(CachedAudioEntryView {
                cache_key,
                song_mid,
                quality: quality.unwrap_or_else(|| "standard".to_string()),
                file_path,
                size_bytes: size_bytes.max(0) as u64,
                last_accessed_at,
                track,
            });
        }
        Ok(list)
    }

    pub fn get_cache_stats(&self) -> Result<CacheStats, String> {
        let max_cache_mb = self.get_cache_limit_mb()?;
        let (audio_count, audio_bytes, cover_count, cover_bytes) = self.with_conn(|conn| {
            let (ac, ab): (i64, i64) = conn.query_row(
                "SELECT COUNT(1), COALESCE(SUM(size_bytes), 0) FROM cache_entries WHERE kind = 'audio'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let (cc, cb): (i64, i64) = conn.query_row(
                "SELECT COUNT(1), COALESCE(SUM(size_bytes), 0) FROM cache_entries WHERE kind = 'cover'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((
                ac.max(0) as usize,
                ab.max(0) as u64,
                cc.max(0) as usize,
                cb.max(0) as u64,
            ))
        })?;

        Ok(CacheStats {
            audio_count,
            audio_bytes,
            cover_count,
            cover_bytes,
            max_cache_mb,
        })
    }

    /// 按最近最少使用（LRU）淘汰超出上限的音频缓存文件
    pub fn enforce_audio_lru_limit(
        &self,
        max_bytes: u64,
        protected_key: Option<&str>,
    ) -> Result<usize, String> {
        let rows = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT cache_key, file_path, size_bytes
                 FROM cache_entries
                 WHERE kind = 'audio'
                 ORDER BY last_accessed_at ASC",
            )?;
            let mapped = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?.max(0) as u64,
                ))
            })?;
            let mut out = Vec::new();
            for r in mapped {
                out.push(r?);
            }
            Ok(out)
        })?;

        let mut total: u64 = rows.iter().map(|(_, _, sz)| *sz).sum();
        if total <= max_bytes {
            return Ok(0);
        }

        let mut evicted = 0usize;
        for (key, path, sz) in rows {
            if total <= max_bytes {
                break;
            }
            if protected_key == Some(key.as_str()) {
                continue;
            }
            let _ = std::fs::remove_file(&path);
            let _ = self.with_conn(|conn| {
                conn.execute("DELETE FROM cache_entries WHERE cache_key = ?1", params![key])?;
                conn.execute(
                    "DELETE FROM app_settings WHERE key = ?1",
                    params![format!("{KEY_CACHED_TRACK_META_PREFIX}{key}")],
                )?;
                Ok(())
            });
            total = total.saturating_sub(sz);
            evicted += 1;
        }
        Ok(evicted)
    }

    pub fn clear_cache(&self, kind: Option<&str>) -> Result<CacheStats, String> {
        let paths = match kind {
            Some(k) => self.list_known_cache_paths(k)?,
            None => {
                let mut all = self.list_known_cache_paths("audio")?;
                all.extend(self.list_known_cache_paths("cover")?);
                all
            }
        };

        for p in paths {
            let _ = std::fs::remove_file(&p);
        }

        self.with_conn(|conn| {
            match kind {
                Some(k) => {
                    conn.execute("DELETE FROM cache_entries WHERE kind = ?1", params![k])?;
                    if k == "audio" {
                        conn.execute(
                            "DELETE FROM app_settings WHERE key LIKE ?1",
                            params![format!("{KEY_CACHED_TRACK_META_PREFIX}%")],
                        )?;
                    }
                }
                None => {
                    conn.execute("DELETE FROM cache_entries", [])?;
                    conn.execute(
                        "DELETE FROM app_settings WHERE key LIKE ?1",
                        params![format!("{KEY_CACHED_TRACK_META_PREFIX}%")],
                    )?;
                }
            }
            Ok(())
        })?;

        // 顺手清理目录内遗留的未索引文件
        if kind.is_none() || kind == Some("audio") {
            crate::storage::cache::cleanup_orphan_audio_files(self);
        }
        if kind.is_none() || kind == Some("cover") {
            if let Ok(entries) = std::fs::read_dir(self.covers_cache_dir()) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    // 保留已登录用户的头像缓存，清理其余专辑/歌单封面缓存
                    if p.is_file()
                        && !p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.starts_with("user-avatar."))
                    {
                        let _ = std::fs::remove_file(p);
                    }
                }
            }
        }

        self.get_cache_stats()
    }

    /// 持久化一条合规下载到本地的音频记录
    pub fn upsert_downloaded_track(
        &self,
        song_mid: &str,
        track: &TrackSummary,
        quality: &str,
        file_path: &str,
        file_size: u64,
    ) -> Result<DownloadedTrackRecord, String> {
        let now = unix_timestamp_secs();
        let payload_json = serde_json::to_string(track).map_err(|e| e.to_string())?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO downloaded_tracks (
                    song_mid, track_id, title, artist, album, duration_ms,
                    quality, file_path, file_size, cover_url, payload_json, downloaded_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(song_mid) DO UPDATE SET
                    track_id = excluded.track_id,
                    title = excluded.title,
                    artist = excluded.artist,
                    album = excluded.album,
                    duration_ms = excluded.duration_ms,
                    quality = excluded.quality,
                    file_path = excluded.file_path,
                    file_size = excluded.file_size,
                    cover_url = excluded.cover_url,
                    payload_json = excluded.payload_json,
                    downloaded_at = excluded.downloaded_at",
                params![
                    song_mid,
                    track.id,
                    track.title,
                    track.artist,
                    track.album,
                    track.duration_ms as i64,
                    quality,
                    file_path,
                    file_size as i64,
                    track.cover_url,
                    payload_json,
                    now
                ],
            )?;
            Ok(())
        })?;

        Ok(DownloadedTrackRecord {
            song_mid: song_mid.to_string(),
            track_id: track.id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            duration_ms: track.duration_ms,
            quality: quality.to_string(),
            file_path: file_path.to_string(),
            file_size,
            cover_url: track.cover_url.clone(),
            downloaded_at: now,
            track: track.clone(),
        })
    }

    /// 列出已下载到本地的歌曲（可选自动剔除磁盘上已被手动删除的文件记录）
    pub fn list_downloaded_tracks(
        &self,
        prune_missing: bool,
    ) -> Result<Vec<DownloadedTrackRecord>, String> {
        let rows: Vec<DownloadedTrackRecord> = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT song_mid, track_id, title, artist, album, duration_ms,
                        quality, file_path, file_size, cover_url, payload_json, downloaded_at
                 FROM downloaded_tracks
                 ORDER BY downloaded_at DESC",
            )?;
            let mapped = stmt.query_map([], |row| {
                let song_mid: String = row.get(0)?;
                let track_id: String = row.get(1)?;
                let title: String = row.get(2)?;
                let artist: String = row.get(3)?;
                let album: String = row.get(4)?;
                let duration_ms = row.get::<_, i64>(5)?.max(0) as u64;
                let quality: String = row.get(6)?;
                let file_path: String = row.get(7)?;
                let file_size = row.get::<_, i64>(8)?.max(0) as u64;
                let cover_url: Option<String> = row.get(9)?;
                let payload_json: String = row.get(10)?;
                let downloaded_at: i64 = row.get(11)?;

                let track = serde_json::from_str::<TrackSummary>(&payload_json).unwrap_or_else(|_| {
                    TrackSummary {
                        id: track_id.clone(),
                        title: title.clone(),
                        artist: artist.clone(),
                        album: album.clone(),
                        duration_ms,
                        quality_tag: QualityLevel::Sq,
                        cover_accent: "#28b779".to_string(),
                        cover_accent_secondary: "#0f766e".to_string(),
                        cover_data_url: None,
                        cover_url: cover_url.clone(),
                        liked: false,
                        is_local: true,
                        source_kind: TrackSourceKind::Local,
                        song_id: None,
                        song_mid: Some(song_mid.clone()),
                        media_mid: None,
                        album_mid: None,
                        singer_mid: None,
                        actual_quality: None,
                        is_cached: true,
                        file_path: Some(file_path.clone()),
                        format_spec: None,
                        sample_rate: None,
                        bit_depth: None,
                        size_hires: None,
                        size_flac: None,
                        size_320: None,
                        size_128: None,
                        chorus_start_ms: None,
                        volume_gain: None,
                        volume_peak: None,
                        volume_lra: None,
                    }
                });

                Ok(DownloadedTrackRecord {
                    song_mid,
                    track_id,
                    title,
                    artist,
                    album,
                    duration_ms,
                    quality,
                    file_path,
                    file_size,
                    cover_url,
                    downloaded_at,
                    track,
                })
            })?;

            let mut out = Vec::new();
            for item in mapped.flatten() {
                out.push(item);
            }
            Ok(out)
        })?;

        if !prune_missing {
            return Ok(rows);
        }

        let mut valid = Vec::with_capacity(rows.len());
        let mut stale_mids = Vec::new();
        for rec in rows {
            if Path::new(&rec.file_path).is_file() {
                valid.push(rec);
            } else {
                stale_mids.push(rec.song_mid);
            }
        }

        if !stale_mids.is_empty() {
            let _ = self.with_conn(|conn| {
                for mid in &stale_mids {
                    conn.execute(
                        "DELETE FROM downloaded_tracks WHERE song_mid = ?1",
                        params![mid],
                    )?;
                }
                Ok(())
            });
        }

        Ok(valid)
    }

    pub fn list_downloaded_song_mids(&self) -> Vec<String> {
        self.list_downloaded_tracks(true)
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.song_mid)
            .collect()
    }

    pub fn delete_downloaded_track(
        &self,
        song_mid: &str,
        delete_file: bool,
    ) -> Result<(), String> {
        let existing_path: Option<String> = self.with_conn(|conn| {
            conn.query_row(
                "SELECT file_path FROM downloaded_tracks WHERE song_mid = ?1",
                params![song_mid],
                |row| row.get(0),
            )
            .optional()
        })?;

        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM downloaded_tracks WHERE song_mid = ?1",
                params![song_mid],
            )?;
            Ok(())
        })?;

        if delete_file {
            if let Some(p) = existing_path {
                let _ = std::fs::remove_file(p);
            }
        }
        Ok(())
    }

    /* ==================== Step 5：歌词缓存、封面调色板与自建歌单曲目归属索引 ==================== */

    pub fn load_lyric_cache(&self, song_mid: &str) -> Result<Option<LyricDocument>, String> {
        let raw: Option<String> = self.with_conn(|conn| {
            conn.query_row(
                "SELECT payload_json FROM lyric_cache WHERE song_mid = ?1",
                params![song_mid],
                |row| row.get(0),
            )
            .optional()
        })?;
        Ok(raw.and_then(|s| serde_json::from_str::<LyricDocument>(&s).ok()))
    }

    pub fn save_lyric_cache(&self, song_mid: &str, doc: &LyricDocument) -> Result<(), String> {
        let now = unix_timestamp_secs();
        let json = serde_json::to_string(doc).map_err(|e| e.to_string())?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO lyric_cache (song_mid, payload_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(song_mid) DO UPDATE SET
                   payload_json = excluded.payload_json,
                   updated_at = excluded.updated_at",
                params![song_mid, json, now],
            )?;
            Ok(())
        })
    }

    pub fn load_cover_palette(&self, palette_key: &str) -> Result<Option<CoverPalette>, String> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT primary_hex, secondary_hex, accent_hex
                 FROM cover_palettes WHERE palette_key = ?1",
                params![palette_key],
                |row| {
                    Ok(CoverPalette {
                        primary: row.get(0)?,
                        secondary: row.get(1)?,
                        accent: row.get(2)?,
                    })
                },
            )
            .optional()
        })
    }

    pub fn save_cover_palette(
        &self,
        palette_key: &str,
        palette: &CoverPalette,
    ) -> Result<(), String> {
        let now = unix_timestamp_secs();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO cover_palettes (palette_key, primary_hex, secondary_hex, accent_hex, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(palette_key) DO UPDATE SET
                   primary_hex = excluded.primary_hex,
                   secondary_hex = excluded.secondary_hex,
                   accent_hex = excluded.accent_hex,
                   updated_at = excluded.updated_at",
                params![
                    palette_key,
                    palette.primary,
                    palette.secondary,
                    palette.accent,
                    now
                ],
            )?;
            Ok(())
        })
    }

    pub fn load_all_playlist_memberships(&self) -> Result<HashMap<i64, HashSet<String>>, String> {
        self.with_conn(|conn| {
            let mut stmt =
                conn.prepare("SELECT dir_id, song_mid FROM user_playlist_tracks")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut map: HashMap<i64, HashSet<String>> = HashMap::new();
            for pair in rows.flatten() {
                map.entry(pair.0).or_default().insert(pair.1);
            }
            Ok(map)
        })
    }

    pub fn replace_playlist_membership(
        &self,
        dir_id: i64,
        song_mids: &HashSet<String>,
    ) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM user_playlist_tracks WHERE dir_id = ?1",
                params![dir_id],
            )?;
            let mut stmt = conn.prepare(
                "INSERT OR IGNORE INTO user_playlist_tracks (dir_id, song_mid) VALUES (?1, ?2)",
            )?;
            for mid in song_mids {
                stmt.execute(params![dir_id, mid])?;
            }
            Ok(())
        })
    }

    pub fn add_playlist_membership(&self, dir_id: i64, song_mid: &str) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO user_playlist_tracks (dir_id, song_mid) VALUES (?1, ?2)",
                params![dir_id, song_mid],
            )?;
            Ok(())
        })
    }

    pub fn remove_playlist_membership(&self, dir_id: i64, song_mid: &str) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM user_playlist_tracks WHERE dir_id = ?1 AND song_mid = ?2",
                params![dir_id, song_mid],
            )?;
            Ok(())
        })
    }

    pub fn clear_all_playlist_memberships(&self) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM user_playlist_tracks", [])?;
            Ok(())
        })
    }

    /* ==================== 私人漫游/电台实时行为反馈与屏蔽清单 ==================== */

    #[allow(clippy::too_many_arguments)]
    pub fn record_radio_feedback_event(
        &self,
        song_mid: &str,
        song_id: Option<u64>,
        title: &str,
        artist: &str,
        singer_mid: Option<&str>,
        action: RadioFeedbackAction,
        listened_ms: u64,
        duration_ms: u64,
    ) -> Result<(), String> {
        let trimmed = song_mid.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let now = unix_timestamp_secs();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO radio_feedback_events
                    (song_mid, song_id, title, artist, singer_mid, action, listened_ms, duration_ms, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    trimmed,
                    song_id.map(|v| v as i64),
                    title,
                    artist,
                    singer_mid,
                    action.as_str(),
                    listened_ms as i64,
                    duration_ms as i64,
                    now,
                ],
            )?;
            // 保留最近 5000 条行为事件，控制数据库轻量化
            conn.execute(
                "DELETE FROM radio_feedback_events
                 WHERE id NOT IN (
                     SELECT id FROM radio_feedback_events ORDER BY created_at DESC, id DESC LIMIT 5000
                 )",
                [],
            )?;
            Ok(())
        })
    }

    pub fn add_disliked_track(
        &self,
        song_mid: &str,
        song_id: Option<u64>,
        title: &str,
        artist: &str,
        singer_mid: Option<&str>,
    ) -> Result<(), String> {
        let trimmed = song_mid.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let now = unix_timestamp_secs();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO radio_disliked_tracks
                    (song_mid, song_id, title, artist, singer_mid, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(song_mid) DO UPDATE SET
                    song_id = COALESCE(excluded.song_id, radio_disliked_tracks.song_id),
                    title = excluded.title,
                    artist = excluded.artist,
                    singer_mid = COALESCE(excluded.singer_mid, radio_disliked_tracks.singer_mid),
                    created_at = excluded.created_at",
                params![
                    trimmed,
                    song_id.map(|v| v as i64),
                    title,
                    artist,
                    singer_mid,
                    now,
                ],
            )?;
            Ok(())
        })
    }

    /// 撤销/解除某首曲目的永久屏蔽（同时移除对应 `dislike` 负反馈事件，恢复歌手权重）
    pub fn remove_disliked_track(&self, song_mid: &str) -> Result<bool, String> {
        let trimmed = song_mid.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        self.with_conn(|conn| {
            let removed = conn.execute(
                "DELETE FROM radio_disliked_tracks WHERE song_mid = ?1",
                params![trimmed],
            )?;
            conn.execute(
                "DELETE FROM radio_feedback_events WHERE song_mid = ?1 AND action = 'dislike'",
                params![trimmed],
            )?;
            Ok(removed > 0)
        })
    }

    pub fn list_disliked_tracks(&self) -> Result<Vec<DislikedTrackRecord>, String> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT song_mid, song_id, title, artist, singer_mid, created_at
                 FROM radio_disliked_tracks
                 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                let song_id: Option<i64> = row.get(1)?;
                Ok(DislikedTrackRecord {
                    song_mid: row.get(0)?,
                    song_id: song_id.and_then(|v| (v > 0).then_some(v as u64)),
                    title: row.get(2)?,
                    artist: row.get(3)?,
                    singer_mid: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    pub fn clear_all_radio_feedback(&self) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM radio_feedback_events", [])?;
            conn.execute("DELETE FROM radio_disliked_tracks", [])?;
            conn.execute("DELETE FROM radio_seen_history", [])?;
            Ok(())
        })
    }

    /// 持久化已推送/已切过的漫游曲目 `song_mid`（自动保留近 7 天且最多 1000 首，杜绝跨会话重复推送）
    pub fn record_radio_seen_mids(&self, mids: &[String]) -> Result<(), String> {
        if mids.is_empty() {
            return Ok(());
        }
        let now = unix_timestamp_secs();
        let cutoff = now - RADIO_SEEN_RETENTION_SECS;
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO radio_seen_history (song_mid, seen_at)
                     VALUES (?1, ?2)
                     ON CONFLICT(song_mid) DO UPDATE SET seen_at = excluded.seen_at",
                )?;
                for mid in mids {
                    let trimmed = mid.trim();
                    if !trimmed.is_empty() {
                        stmt.execute(params![trimmed, now])?;
                    }
                }
            }
            tx.execute(
                "DELETE FROM radio_seen_history WHERE seen_at < ?1",
                params![cutoff],
            )?;
            tx.execute(
                "DELETE FROM radio_seen_history
                 WHERE song_mid NOT IN (
                     SELECT song_mid FROM radio_seen_history
                     ORDER BY seen_at DESC
                     LIMIT ?1
                 )",
                params![RADIO_SEEN_MAX_ENTRIES as i64],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// 加载近 7 天内（最多 1000 首）已推送漫游曲目去重集合
    pub fn load_radio_seen_mids(&self) -> Result<HashSet<String>, String> {
        let cutoff = unix_timestamp_secs() - RADIO_SEEN_RETENTION_SECS;
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT song_mid FROM radio_seen_history
                 WHERE seen_at >= ?1
                 ORDER BY seen_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(
                params![cutoff, RADIO_SEEN_MAX_ENTRIES as i64],
                |row| row.get::<_, String>(0),
            )?;
            let mut set = HashSet::new();
            for mid in rows {
                set.insert(mid?);
            }
            Ok(set)
        })
    }

    pub fn load_radio_feedback_stats(&self) -> Result<RadioFeedbackStats, String> {
        self.with_conn(|conn| {
            let complete_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM radio_feedback_events WHERE action = 'complete'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let like_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM radio_feedback_events WHERE action = 'like'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let quick_skip_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM radio_feedback_events WHERE action = 'quick_skip'",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let disliked_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM radio_disliked_tracks", [], |r| r.get(0))
                .unwrap_or(0);

            Ok(RadioFeedbackStats {
                complete_count: complete_count.max(0) as usize,
                like_count: like_count.max(0) as usize,
                quick_skip_count: quick_skip_count.max(0) as usize,
                disliked_count: disliked_count.max(0) as usize,
            })
        })
    }

    /// 一次性聚合查询：永久屏蔽集、30 天秒切冷却集、带时间衰减的歌手实时偏好分与高分正向种子列表
    pub fn load_radio_feedback_profile(&self) -> Result<RadioFeedbackProfile, String> {
        let now = unix_timestamp_secs();
        self.load_radio_feedback_profile_at(now)
    }

    pub fn load_radio_feedback_profile_at(&self, now_secs: i64) -> Result<RadioFeedbackProfile, String> {
        self.with_conn(|conn| {
            let mut disliked_mids = HashSet::new();
            let mut disliked_stmt =
                conn.prepare("SELECT song_mid FROM radio_disliked_tracks")?;
            let disliked_rows = disliked_stmt.query_map([], |row| row.get::<_, String>(0))?;
            for mid in disliked_rows {
                disliked_mids.insert(mid?);
            }

            let mut quick_skip_cooldown_mids = HashSet::new();
            let mut artist_scores: HashMap<String, f64> = HashMap::new();
            let mut positive_seed_scores: HashMap<u64, f64> = HashMap::new();
            let mut stats = RadioFeedbackStats {
                disliked_count: disliked_mids.len(),
                ..RadioFeedbackStats::default()
            };

            let mut ev_stmt = conn.prepare(
                "SELECT song_mid, song_id, artist, singer_mid, action, created_at
                 FROM radio_feedback_events
                 ORDER BY created_at DESC, id DESC
                 LIMIT 2000",
            )?;

            let ev_rows = ev_stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            })?;

            for row in ev_rows {
                let (song_mid, song_id_opt, artist, singer_mid_opt, action_str, created_at) = row?;
                let Some(action) = RadioFeedbackAction::from_str_opt(&action_str) else {
                    continue;
                };

                match action {
                    RadioFeedbackAction::Complete => stats.complete_count += 1,
                    RadioFeedbackAction::Like => stats.like_count += 1,
                    RadioFeedbackAction::QuickSkip => stats.quick_skip_count += 1,
                    RadioFeedbackAction::Dislike => {}
                }

                let age_secs = (now_secs - created_at).max(0);
                if action == RadioFeedbackAction::QuickSkip && age_secs <= QUICK_SKIP_COOLDOWN_SECS {
                    quick_skip_cooldown_mids.insert(song_mid.clone());
                }

                // 指数时间衰减（半衰期 14 天）：近期听歌行为主导实时口味
                let age_days = age_secs as f64 / 86_400.0;
                let decay = 0.5_f64.powf(age_days / FEEDBACK_DECAY_HALF_LIFE_DAYS);
                let decayed_weight = action.base_weight() * decay;

                if let Some(ref smid) = singer_mid_opt {
                    let trimmed = smid.trim();
                    if !trimmed.is_empty() {
                        *artist_scores.entry(format!("mid:{trimmed}")).or_insert(0.0) +=
                            decayed_weight;
                    }
                }
                let norm_artist = normalize_artist_key(&artist);
                if !norm_artist.is_empty() {
                    *artist_scores
                        .entry(format!("name:{norm_artist}"))
                        .or_insert(0.0) += decayed_weight;
                }

                if matches!(action, RadioFeedbackAction::Like | RadioFeedbackAction::Complete)
                    && !disliked_mids.contains(&song_mid)
                {
                    if let Some(sid) = song_id_opt.and_then(|v| (v > 0).then_some(v as u64)) {
                        *positive_seed_scores.entry(sid).or_insert(0.0) += decayed_weight;
                    }
                }
            }

            let mut ranked_seeds: Vec<(u64, f64)> = positive_seed_scores.into_iter().collect();
            ranked_seeds.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.0.cmp(&a.0))
            });
            let positive_seed_song_ids: Vec<u64> =
                ranked_seeds.into_iter().take(12).map(|(id, _)| id).collect();

            Ok(RadioFeedbackProfile {
                disliked_mids,
                quick_skip_cooldown_mids,
                artist_scores,
                positive_seed_song_ids,
                stats,
            })
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn rebuild_local_track_summary(
    path: String,
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
    format_spec: Option<String>,
    cover_data_url: Option<String>,
) -> TrackSummary {
    const ACCENT_PALETTE: &[(&str, &str)] = &[
        ("#28b779", "#0f766e"),
        ("#3b76a8", "#224669"),
        ("#0d9488", "#115e59"),
        ("#6d5cae", "#3d336b"),
        ("#2b82a6", "#1b5570"),
        ("#b57c47", "#6f4926"),
    ];

    let track_id = format!("local-{:016x}", fnv1a_64(path.as_bytes()));
    let (accent_a, accent_b) =
        ACCENT_PALETTE[(fnv1a_64(title.as_bytes()) as usize) % ACCENT_PALETTE.len()];

    let upper_fmt = format_spec.as_deref().unwrap_or("").to_ascii_uppercase();
    let is_lossless =
        upper_fmt.contains("FLAC") || upper_fmt.contains("WAV") || upper_fmt.contains("ALAC");
    let quality_tag = if is_lossless {
        if sample_rate.unwrap_or(44_100) > 48_000 || bit_depth.unwrap_or(16) >= 24 {
            QualityLevel::HiRes
        } else {
            QualityLevel::Sq
        }
    } else if upper_fmt.contains("M4A") || upper_fmt.contains("AAC") || upper_fmt.contains("320") {
        QualityLevel::Hq
    } else {
        QualityLevel::Standard
    };

    TrackSummary {
        id: track_id,
        title,
        artist,
        album,
        duration_ms,
        quality_tag,
        cover_accent: accent_a.to_string(),
        cover_accent_secondary: accent_b.to_string(),
        cover_data_url,
        cover_url: None,
        liked: false,
        is_local: true,
        source_kind: TrackSourceKind::Local,
        song_id: None,
        song_mid: None,
        media_mid: None,
        album_mid: None,
        singer_mid: None,
        actual_quality: None,
        is_cached: false,
        file_path: Some(path),
        format_spec,
        sample_rate,
        bit_depth,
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
    fn settings_and_device_identity_roundtrip() {
        let db = StorageDb::open_in_memory().expect("open in-memory db");

        db.save_theme(ThemeMode::Dark).unwrap();
        db.save_volume(0.64).unwrap();
        db.save_play_mode(PlayMode::Shuffle).unwrap();
        db.save_quality(QualityLevel::HiRes).unwrap();
        db.save_audio_output_config(&AudioOutputConfig {
            device_name: Some("USB DAC".into()),
            exclusive_mode: true,
        })
        .unwrap();
        db.save_window_geometry(WindowGeometry {
            x: 120,
            y: 80,
            width: 1200,
            height: 780,
            maximized: false,
        })
        .unwrap();
        db.save_network_proxy(&NetworkProxyConfig {
            mode: crate::api::client::NetworkProxyMode::Custom,
            custom_url: "socks5://127.0.0.1:7891".into(),
        })
        .unwrap();
        db.save_global_hotkeys_enabled(false).unwrap();
        db.save_global_hotkeys_bindings(&GlobalHotkeyBindings {
            toggle_play: "Ctrl+Alt+P".into(),
            next_track: "Ctrl+Alt+ArrowRight".into(),
            prev_track: "Ctrl+Alt+ArrowLeft".into(),
            ctrl_alt_migrated: true,
        })
        .unwrap();

        let prefs = db.load_preferences().unwrap();
        assert_eq!(prefs.theme, Some(ThemeMode::Dark));
        assert!((prefs.volume.unwrap() - 0.64).abs() < 0.001);
        assert_eq!(prefs.play_mode, Some(PlayMode::Shuffle));
        assert_eq!(prefs.quality, Some(QualityLevel::HiRes));
        assert_eq!(
            prefs.audio_output.as_ref().and_then(|c| c.device_name.as_deref()),
            Some("USB DAC")
        );
        assert!(prefs.audio_output.unwrap().exclusive_mode);
        assert_eq!(prefs.window_geometry.unwrap().width, 1200);
        assert_eq!(
            prefs.network_proxy,
            Some(NetworkProxyConfig {
                mode: crate::api::client::NetworkProxyMode::Custom,
                custom_url: "socks5://127.0.0.1:7891".into(),
            })
        );
        assert_eq!(prefs.global_hotkeys_enabled, Some(false));
        assert_eq!(
            prefs.global_hotkeys_bindings.as_ref().map(|b| b.toggle_play.as_str()),
            Some("Ctrl+Alt+P")
        );

        let (q1, g1) = db.get_or_create_device_identity().unwrap();
        let (q2, g2) = db.get_or_create_device_identity().unwrap();
        assert_eq!(q1.len(), 36);
        assert_eq!(q1, q2);
        assert_eq!(g1, g2);
    }

    #[test]
    fn auth_credentials_upsert_and_clear() {
        let db = StorageDb::open_in_memory().unwrap();
        assert!(db.load_credential().unwrap().is_none());

        let record = StoredCredentialRecord {
            credential: Credential {
                login_type: LoginType::Wechat,
                musicid: 123_456_789,
                str_musicid: "123456789".into(),
                musickey: "test_key_redacted".into(),
                refresh_key: "test_refresh_redacted".into(),
                refresh_idx: "1".into(),
                openid: "wx_open_1".into(),
                unionid: "wx_union_1".into(),
                encrypt_uin: "oW6z7e".into(),
                expires_at: 1_900_000_000,
            },
            nick: "测试用户".into(),
            avatar_url: Some("https://example.com/a.jpg".into()),
            avatar_data_url: Some("data:image/png;base64,AAAA".into()),
            vip_level: 6,
            is_green_vip: true,
            vip_label: Some("豪华绿钻".into()),
        };

        db.save_credential(&record).unwrap();
        let loaded = db.load_credential().unwrap().expect("credential exists");
        assert_eq!(loaded.credential.login_type, LoginType::Wechat);
        assert_eq!(loaded.credential.musicid, 123_456_789);
        assert_eq!(loaded.credential.str_musicid, "123456789");
        assert_eq!(loaded.nick, "测试用户");
        assert!(loaded.is_green_vip);
        assert_eq!(loaded.vip_level, 6);
        assert_eq!(loaded.vip_label.as_deref(), Some("豪华绿钻"));

        db.clear_credential().unwrap();
        assert!(db.load_credential().unwrap().is_none());
    }

    #[test]
    fn local_tracks_persist_and_filter_missing_files() {
        let db = StorageDb::open_in_memory().unwrap();
        let track = TrackSummary {
            id: "local-1".into(),
            title: "晴天".into(),
            artist: "林澈".into(),
            album: "微风".into(),
            duration_ms: 210_000,
            quality_tag: QualityLevel::HiRes,
            cover_accent: "#28b779".into(),
            cover_accent_secondary: "#0f766e".into(),
            cover_data_url: None,
            cover_url: None,
            liked: false,
            is_local: true,
            source_kind: TrackSourceKind::Local,
            song_id: None,
            song_mid: None,
            media_mid: None,
            album_mid: None,
            singer_mid: None,
            actual_quality: None,
            is_cached: false,
            file_path: Some("Z:\\nonexistent_dir\\ghost_track.flac".into()),
            format_spec: Some("FLAC · 96kHz / 24bit".into()),
            sample_rate: Some(96_000),
            bit_depth: Some(24),
            size_hires: None,
            size_flac: None,
            size_320: None,
            size_128: None,
            chorus_start_ms: None,
            volume_gain: None,
            volume_peak: None,
            volume_lra: None,
        };

        db.upsert_local_tracks(&[track]).unwrap();
        let all = db.load_valid_local_tracks(false).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title, "晴天");
        assert_eq!(all[0].quality_tag, QualityLevel::HiRes);

        // 开启磁盘存在性过滤时，自动过滤并清理已删除的失效路径
        let valid = db.load_valid_local_tracks(true).unwrap();
        assert!(valid.is_empty());
    }

    #[test]
    fn search_history_and_lru_cache_eviction_work() {
        let db = StorageDb::open_in_memory().unwrap();

        let h1 = db.push_search_history("周杰伦").unwrap();
        assert_eq!(h1, vec!["周杰伦"]);
        let h2 = db.push_search_history("林俊杰").unwrap();
        assert_eq!(h2, vec!["林俊杰", "周杰伦"]);
        let h3 = db.push_search_history("周杰伦").unwrap();
        assert_eq!(h3, vec!["周杰伦", "林俊杰"]);
        db.clear_search_history().unwrap();
        assert!(db.load_search_history().unwrap().is_empty());

        db.upsert_cache_entry("songA_sq", "audio", "Z:\\a.flac", 600, Some("sq"))
            .unwrap();
        db.upsert_cache_entry("songB_sq", "audio", "Z:\\b.flac", 600, Some("sq"))
            .unwrap();
        // 保护 songB_sq，限制 800 字节 -> 应淘汰最旧的 songA_sq
        let evicted = db.enforce_audio_lru_limit(800, Some("songB_sq")).unwrap();
        assert_eq!(evicted, 1);
        let stats = db.get_cache_stats().unwrap();
        assert_eq!(stats.audio_count, 1);
        assert_eq!(stats.audio_bytes, 600);
    }

    #[test]
    fn downloaded_tracks_crud_and_prune_work() {
        let db = StorageDb::open_in_memory().unwrap();
        let track = TrackSummary {
            id: "qq-0039MnYb0qxYhV".into(),
            title: "晴天".into(),
            artist: "周杰伦".into(),
            album: "叶惠美".into(),
            duration_ms: 269_000,
            quality_tag: QualityLevel::Sq,
            cover_accent: "#28b779".into(),
            cover_accent_secondary: "#0f766e".into(),
            cover_data_url: None,
            cover_url: None,
            liked: true,
            is_local: false,
            source_kind: TrackSourceKind::Online,
            song_id: Some(97773),
            song_mid: Some("0039MnYb0qxYhV".into()),
            media_mid: Some("0039MnYb0qxYhV".into()),
            album_mid: Some("000MkMni19ClKG".into()),
            singer_mid: Some("0025NhlN2yWrP4".into()),
            actual_quality: Some(QualityLevel::Sq),
            is_cached: true,
            file_path: Some("Z:\\nonexistent\\周杰伦 - 晴天.flac".into()),
            format_spec: None,
            sample_rate: None,
            bit_depth: None,
            size_hires: None,
            size_flac: None,
            size_320: None,
            size_128: None,
            chorus_start_ms: None,
            volume_gain: None,
            volume_peak: None,
            volume_lra: None,
        };

        db.upsert_downloaded_track(
            "0039MnYb0qxYhV",
            &track,
            "sq",
            "Z:\\nonexistent\\周杰伦 - 晴天.flac",
            28_000_000,
        )
        .unwrap();

        let all = db.list_downloaded_tracks(false).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].title, "晴天");
        assert_eq!(all[0].quality, "sq");

        // 磁盘文件不存在时 prune_missing 自动过滤并清理记录
        assert!(db.list_downloaded_tracks(true).unwrap().is_empty());
    }

    #[test]
    fn lyric_palette_and_playlist_membership_persistence_work() {
        let db = StorageDb::open_in_memory().unwrap();

        let doc = LyricDocument {
            track_id: "qq-m1".into(),
            song_mid: Some("m1".into()),
            kind: crate::lyric::parser::LyricKind::Qrc,
            lines: Vec::new(),
            has_trans: false,
            has_roma: false,
            source_label: "QRC".into(),
        };
        db.save_lyric_cache("m1", &doc).unwrap();
        let loaded_doc = db.load_lyric_cache("m1").unwrap().expect("lyric cached");
        assert_eq!(loaded_doc.source_label, "QRC");

        let pal = CoverPalette {
            primary: "#224433".into(),
            secondary: "#112233".into(),
            accent: "#335544".into(),
        };
        db.save_cover_palette("album_abc", &pal).unwrap();
        assert_eq!(db.load_cover_palette("album_abc").unwrap(), Some(pal));

        db.add_playlist_membership(7, "mid_001").unwrap();
        db.add_playlist_membership(9, "mid_001").unwrap();
        let all = db.load_all_playlist_memberships().unwrap();
        assert!(all.get(&7).unwrap().contains("mid_001"));
        assert!(all.get(&9).unwrap().contains("mid_001"));

        db.remove_playlist_membership(7, "mid_001").unwrap();
        let after = db.load_all_playlist_memberships().unwrap();
        assert!(!after.get(&7).is_some_and(|s| s.contains("mid_001")));
        assert!(after.get(&9).unwrap().contains("mid_001"));
    }

    #[test]
    fn radio_feedback_weights_cooldown_and_undo_dislike_work() {
        let db = StorageDb::open_in_memory().unwrap();

        // 1. 记录红心(+6.0)、完整聆听(+3.0)、秒切(-2.5)与不喜欢(-10.0)
        db.record_radio_feedback_event(
            "mid_like",
            Some(101),
            "红心好歌",
            "方大同",
            Some("s_khalil"),
            RadioFeedbackAction::Like,
            95_000,
            240_000,
        )
        .unwrap();
        db.record_radio_feedback_event(
            "mid_comp",
            Some(102),
            "完整听完",
            "方大同",
            Some("s_khalil"),
            RadioFeedbackAction::Complete,
            210_000,
            240_000,
        )
        .unwrap();
        db.record_radio_feedback_event(
            "mid_skip",
            Some(103),
            "秒切歌曲",
            "路人甲",
            Some("s_skip"),
            RadioFeedbackAction::QuickSkip,
            6_000,
            220_000,
        )
        .unwrap();
        db.record_radio_feedback_event(
            "mid_bad",
            Some(104),
            "不喜欢歌",
            "路人乙",
            Some("s_bad"),
            RadioFeedbackAction::Dislike,
            4_000,
            200_000,
        )
        .unwrap();
        db.add_disliked_track("mid_bad", Some(104), "不喜欢歌", "路人乙", Some("s_bad"))
            .unwrap();

        let profile = db.load_radio_feedback_profile().unwrap();
        assert!(profile.disliked_mids.contains("mid_bad"));
        assert!(profile.quick_skip_cooldown_mids.contains("mid_skip"));
        assert_eq!(profile.stats.like_count, 1);
        assert_eq!(profile.stats.complete_count, 1);
        assert_eq!(profile.stats.quick_skip_count, 1);
        assert_eq!(profile.stats.disliked_count, 1);

        // 歌手权重：方大同应明显大于 8.0，路人乙应约 -10.0
        assert!(*profile.artist_scores.get("mid:s_khalil").unwrap() > 8.0);
        assert!(*profile.artist_scores.get("mid:s_bad").unwrap() < -9.0);
        assert!(*profile.artist_scores.get("mid:s_skip").unwrap() < -2.0);
        // 正向种子排序：红心(+6.0) 优先于完整听完(+3.0)
        assert_eq!(profile.positive_seed_song_ids, vec![101, 102]);

        // 31 天后秒切冷却过期，但永久屏蔽仍然有效
        let future_secs = unix_timestamp_secs() + 31 * 86_400;
        let future_profile = db.load_radio_feedback_profile_at(future_secs).unwrap();
        assert!(!future_profile.quick_skip_cooldown_mids.contains("mid_skip"));
        assert!(future_profile.disliked_mids.contains("mid_bad"));

        // 撤销不喜欢：从屏蔽清单与 dislike 负反馈中干净移除
        assert!(db.remove_disliked_track("mid_bad").unwrap());
        let after_undo = db.load_radio_feedback_profile().unwrap();
        assert!(!after_undo.disliked_mids.contains("mid_bad"));
        assert_eq!(after_undo.stats.disliked_count, 0);
        assert!(!after_undo.artist_scores.contains_key("mid:s_bad"));

        // 重置全部反馈
        db.clear_all_radio_feedback().unwrap();
        let after_reset = db.load_radio_feedback_profile().unwrap();
        assert_eq!(after_reset.stats, RadioFeedbackStats::default());
        assert!(after_reset.positive_seed_song_ids.is_empty());

        // 已推送漫游曲目持久化去重池（保留近 7 天 / 最多 1000 首）
        db.record_radio_seen_mids(&["mid_seen_1".into(), "mid_seen_2".into()])
            .unwrap();
        let seen = db.load_radio_seen_mids().unwrap();
        assert!(seen.contains("mid_seen_1"));
        assert!(seen.contains("mid_seen_2"));
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn loudness_config_and_track_loudness_cache_roundtrip() {
        let db = StorageDb::open_in_memory().unwrap();

        // 默认关闭响度均衡，目标响度 -14.0 LUFS
        let initial_prefs = db.load_preferences().unwrap();
        assert!(initial_prefs.loudness_norm.is_none());

        let cfg = LoudnessNormConfig {
            enabled: true,
            target_lufs: -16.0,
        };
        db.save_loudness_norm_config(cfg).unwrap();
        let loaded = db
            .load_preferences()
            .unwrap()
            .loudness_norm
            .expect("loudness config saved");
        assert!(loaded.enabled);
        assert!((loaded.target_lufs - (-16.0)).abs() < 0.001);

        // 曲目响度缓存读写与更新
        assert!(db.get_track_loudness("qq-mid001").unwrap().is_none());
        db.upsert_track_loudness("qq-mid001", -11.4, 0.96, "cached")
            .unwrap();
        let rec = db
            .get_track_loudness("qq-mid001")
            .unwrap()
            .expect("track loudness cached");
        assert!((rec.integrated_lufs - (-11.4)).abs() < 0.001);
        assert!((rec.sample_peak - 0.96).abs() < 0.001);
        assert_eq!(rec.source, "cached");
    }
}
