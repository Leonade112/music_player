//! 官方播放链接鉴权解析（`UrlGetVkey` / `CgiGetVkey` / `CgiGetEVkey` 标准未加密回退）与通用 QQ 音乐曲目模型解析器。
//!
//! 合规边界与高可靠降级链路：
//! - 已登录优先调用 `music.vkey.GetVkey.UrlGetVkey`（`ctx: 0`），失败依次回退 `vkey.GetVkeyServer.CgiGetVkey`、
//!   `music.vkey.GetEVkey.CgiGetEVkey`（`songtype: [0]` 仅标准未加密流）与无 `filename` 默认直链；
//! - 若初次取流返回 `104003` 且缺少真实 `media_mid`（或与 `song_mid` 相同），先通过
//!   `music.trackInfo.UniformRuleCtrl.CgiGetTrackInfo` 兜底获取真实 `media_mid` 与音质大小后再重试；
//! - 解析 `midurlinfo` 时严格要求 `result == 0`、`purl` 非空、`ekey` 为空且扩展名为标准未加密格式
//!   （`.flac` / `.mp3` / `.m4a` / `.ogg`），并保留多 `sip` CDN 列表供 404/403 自动顺延回退。

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::api::client::{is_auth_expired_code, QqMusicClient};
use crate::api::cover::album_cover_url;
use crate::api::credential::{Credential, LoginType};
use crate::core::state::{QualityLevel, TrackSourceKind, TrackSummary};

const STANDARD_STREAM_UNAVAILABLE_MSG: &str =
    "该曲目受当前地区网络限制、版权要求或需官方客户端加密播放，暂无法获取标准音频流";

static EVKEY_GUID_COUNTER: AtomicU64 = AtomicU64::new(1);

const ACCENT_PALETTE: &[(&str, &str)] = &[
    ("#28b779", "#0f766e"),
    ("#3b76a8", "#224669"),
    ("#0d9488", "#115e59"),
    ("#6d5cae", "#3d336b"),
    ("#2b82a6", "#1b5570"),
    ("#b57c47", "#6f4926"),
];

const FALLBACK_HTTPS_SIPS: &[&str] = &[
    "https://ws.stream.qqmusic.qq.com/",
    "https://isure.stream.qqmusic.qq.com/",
];

#[derive(Debug, Clone, Copy, Default)]
pub struct TrackQualityHints {
    pub size_hires: Option<u64>,
    pub size_flac: Option<u64>,
    pub size_320: Option<u64>,
    pub size_128: Option<u64>,
}

impl TrackQualityHints {
    pub fn from_track(track: &TrackSummary) -> Self {
        Self {
            size_hires: track.size_hires,
            size_flac: track.size_flac,
            size_320: track.size_320,
            size_128: track.size_128,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedMediaCandidate {
    /// 主 HTTPS CDN 链接 + 备用 HTTPS CDN 链接（任一 404 自动顺延）
    pub urls: Vec<String>,
    pub actual_quality: QualityLevel,
    pub extension: String,
    pub downgraded: bool,
}

#[derive(Debug, Clone)]
pub struct MediaResolveError {
    pub message: String,
    pub auth_expired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct QualitySpec {
    level: QualityLevel,
    prefix: &'static str,
    ext: &'static str,
}

/// 按所选目标音质构建严格的官方降级序列
pub fn quality_fallback_chain(requested: QualityLevel) -> Vec<QualityLevel> {
    match requested {
        QualityLevel::HiRes => vec![
            QualityLevel::HiRes,
            QualityLevel::Sq,
            QualityLevel::Hq,
            QualityLevel::Standard,
        ],
        QualityLevel::Sq => vec![QualityLevel::Sq, QualityLevel::Hq, QualityLevel::Standard],
        QualityLevel::Hq => vec![QualityLevel::Hq, QualityLevel::Standard],
        QualityLevel::Standard => vec![QualityLevel::Standard],
    }
}

/// 结合曲目元数据文件大小提示构造候选规格：跳过明确不存在（`Some(0)`）的高音质，避免 CDN 404
fn quality_specs_for(requested: QualityLevel, hints: TrackQualityHints) -> Vec<QualitySpec> {
    let mut specs = Vec::new();
    for level in quality_fallback_chain(requested) {
        match level {
            QualityLevel::HiRes => {
                if hints.size_hires != Some(0) {
                    specs.push(QualitySpec {
                        level,
                        prefix: "RS01",
                        ext: "flac",
                    });
                }
            }
            QualityLevel::Sq => {
                if hints.size_flac != Some(0) {
                    specs.push(QualitySpec {
                        level,
                        prefix: "F000",
                        ext: "flac",
                    });
                }
            }
            QualityLevel::Hq => {
                if hints.size_320 != Some(0) {
                    specs.push(QualitySpec {
                        level,
                        prefix: "M800",
                        ext: "mp3",
                    });
                }
            }
            QualityLevel::Standard => {
                if hints.size_128 != Some(0) || specs.is_empty() {
                    specs.push(QualitySpec {
                        level,
                        prefix: "M500",
                        ext: "mp3",
                    });
                }
                specs.push(QualitySpec {
                    level,
                    prefix: "C400",
                    ext: "m4a",
                });
            }
        }
    }

    if specs.is_empty() {
        specs.push(QualitySpec {
            level: QualityLevel::Standard,
            prefix: "M500",
            ext: "mp3",
        });
        specs.push(QualitySpec {
            level: QualityLevel::Standard,
            prefix: "C400",
            ext: "m4a",
        });
    }
    specs
}

pub fn build_candidate_filename(prefix: &str, media_mid: &str, ext: &str) -> String {
    format!("{prefix}{media_mid}.{ext}")
}

/// 生成每次 `CgiGetEVkey` 请求使用的新鲜十进制数字字符串 `guid`
fn fresh_decimal_guid() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1_700_000_000_000);
    let seq = EVKEY_GUID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mixed = nanos
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(seq.wrapping_mul(1_442_695_040_888_963_407));
    let ten_digits = 1_000_000_000u64 + (mixed % 8_999_999_999u64);
    ten_digits.to_string()
}

/// 为 `CgiGetEVkey` 构造纯标准未加密候选列表（`F000` / `M800` / `M500` / `C400`）
fn evkey_standard_specs_for(requested: QualityLevel, hints: TrackQualityHints) -> Vec<QualitySpec> {
    let effective_req = match requested {
        QualityLevel::HiRes => QualityLevel::Sq,
        other => other,
    };
    quality_specs_for(effective_req, hints)
}

/// 由 `CgiGetTrackInfo` 返回的补全曲目元数据（含真实 `media_mid`、音质大小、高潮起始点与官方全曲响度）
#[derive(Debug, Clone, Default)]
pub struct TrackEnrichmentInfo {
    pub media_mid: String,
    pub hints: TrackQualityHints,
    pub chorus_start_ms: Option<u64>,
    pub volume_gain: Option<f32>,
    pub volume_peak: Option<f32>,
    pub volume_lra: Option<f32>,
}
#[derive(Default)]
struct VkeyPassOutcome {
    candidates: Vec<ResolvedMediaCandidate>,
    saw_auth_expired: bool,
    saw_104003: bool,
}

#[derive(Default)]
struct SingleVkeyOutcome {
    candidates: Vec<ResolvedMediaCandidate>,
    saw_104003: bool,
}

/// 解析官方所有可用非加密候选音质直链（按音质从高到低排序，供拉流/下载逐档顺延降级）
pub async fn resolve_official_media_candidates(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    song_mid: &str,
    media_mid: Option<&str>,
    requested: QualityLevel,
    hints: TrackQualityHints,
) -> Result<Vec<ResolvedMediaCandidate>, MediaResolveError> {
    let trimmed_mid = song_mid.trim();
    if trimmed_mid.is_empty() {
        return Err(MediaResolveError {
            message: "曲目标识无效".to_string(),
            auth_expired: false,
        });
    }
    let initial_media_mid = media_mid
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed_mid);

    let pass1 = resolve_vkey_pass(
        api_client,
        credential,
        trimmed_mid,
        initial_media_mid,
        requested,
        hints,
    )
    .await;

    if !pass1.candidates.is_empty() {
        return Ok(pass1.candidates);
    }

    let mut saw_auth_expired = pass1.saw_auth_expired;
    let mut saw_104003 = pass1.saw_104003;

    // 若初次取流返回 104003/空结果，且缺少独立 `media_mid`（或与 `song_mid` 相同），
    // 通过 `music.trackInfo.UniformRuleCtrl.CgiGetTrackInfo` 兜底拉取真实 `media_mid` 与文件大小后重试一次
    let missing_distinct_media_mid = media_mid
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none_or(|m| m == trimmed_mid);

    if !saw_auth_expired && missing_distinct_media_mid {
        if let Some(info) = fetch_track_enrichment_info(api_client, credential, trimmed_mid).await {
            let real_media_mid = info.media_mid;
            let resolved_hints = info.hints;
            let media_mid_changed = !real_media_mid.is_empty() && real_media_mid != initial_media_mid;
            let hints_newly_available = hints.size_flac.is_none()
                && hints.size_320.is_none()
                && (resolved_hints.size_flac.is_some() || resolved_hints.size_320.is_some());

            if media_mid_changed || hints_newly_available {
                let target_mid = if real_media_mid.is_empty() {
                    initial_media_mid
                } else {
                    real_media_mid.as_str()
                };
                let pass2 = resolve_vkey_pass(
                    api_client,
                    credential,
                    trimmed_mid,
                    target_mid,
                    requested,
                    resolved_hints,
                )
                .await;
                if !pass2.candidates.is_empty() {
                    return Ok(pass2.candidates);
                }
                saw_auth_expired = saw_auth_expired || pass2.saw_auth_expired;
                saw_104003 = saw_104003 || pass2.saw_104003;
            }
        }
    }

    if saw_auth_expired {
        return Err(MediaResolveError {
            message: "登录凭证已过期，请刷新登录态或重新扫码".to_string(),
            auth_expired: true,
        });
    }

    if credential.is_none() {
        Err(MediaResolveError {
            message: "该曲目需要登录个人 QQ 音乐账号后收听".to_string(),
            auth_expired: false,
        })
    } else if saw_104003 {
        Err(MediaResolveError {
            message: STANDARD_STREAM_UNAVAILABLE_MSG.to_string(),
            auth_expired: false,
        })
    } else {
        Err(MediaResolveError {
            message: "该曲目受限于版权或账号权益暂无法获取标准音频流".to_string(),
            auth_expired: false,
        })
    }
}

async fn resolve_vkey_pass(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    song_mid: &str,
    effective_media_mid: &str,
    requested: QualityLevel,
    hints: TrackQualityHints,
) -> VkeyPassOutcome {
    let specs = quality_specs_for(requested, hints);
    let filenames: Vec<String> = specs
        .iter()
        .map(|s| build_candidate_filename(s.prefix, effective_media_mid, s.ext))
        .collect();

    let mut outcome = VkeyPassOutcome::default();
    let mut seen_keys: HashSet<(QualityLevel, String)> = HashSet::new();

    // 1. 已登录时优先走官方现代通道 `music.vkey.GetVkey.UrlGetVkey`（携带 `ctx: 0`）
    if credential.is_some() {
        match request_vkey_once(
            api_client,
            credential,
            "music.vkey.GetVkey",
            "UrlGetVkey",
            song_mid,
            Some(&filenames),
            &specs,
            requested,
            true,
        )
        .await
        {
            Ok(res) => {
                outcome.saw_104003 |= res.saw_104003;
                merge_candidates(&mut outcome.candidates, &mut seen_keys, res.candidates);
            }
            Err(err) => {
                if err.auth_expired {
                    outcome.saw_auth_expired = true;
                }
            }
        }
    }

    // 2. 回退 `vkey.GetVkeyServer.CgiGetVkey`（显式候选文件名数组）
    if outcome.candidates.is_empty() && !outcome.saw_auth_expired {
        match request_vkey_once(
            api_client,
            credential,
            "vkey.GetVkeyServer",
            "CgiGetVkey",
            song_mid,
            Some(&filenames),
            &specs,
            requested,
            false,
        )
        .await
        {
            Ok(res) => {
                outcome.saw_104003 |= res.saw_104003;
                merge_candidates(&mut outcome.candidates, &mut seen_keys, res.candidates);
            }
            Err(err) => {
                if err.auth_expired {
                    outcome.saw_auth_expired = true;
                }
            }
        }
    }

    // 3. 标准未加密回退通道：`music.vkey.GetEVkey.CgiGetEVkey`（`songtype: [0]`，仅接收 `ekey == ""` 标准流）
    if outcome.candidates.is_empty() && !outcome.saw_auth_expired && credential.is_some() {
        let evkey_specs = evkey_standard_specs_for(requested, hints);
        let evkey_filenames: Vec<String> = evkey_specs
            .iter()
            .map(|s| build_candidate_filename(s.prefix, effective_media_mid, s.ext))
            .collect();

        match request_evkey_standard_once(
            api_client,
            credential,
            song_mid,
            &evkey_filenames,
            &evkey_specs,
            requested,
        )
        .await
        {
            Ok(res) => {
                outcome.saw_104003 |= res.saw_104003;
                merge_candidates(&mut outcome.candidates, &mut seen_keys, res.candidates);
            }
            Err(err) => {
                if err.auth_expired {
                    outcome.saw_auth_expired = true;
                }
            }
        }
    }

    // 4. 兜底追加无 `filename` 的默认官方直链（即使高档位全部 404 也有标准默认流可保底出声）
    if !outcome.saw_auth_expired {
        if let Ok(res) = request_vkey_once(
            api_client,
            credential,
            "vkey.GetVkeyServer",
            "CgiGetVkey",
            song_mid,
            None,
            &specs,
            requested,
            false,
        )
        .await
        {
            outcome.saw_104003 |= res.saw_104003;
            merge_candidates(&mut outcome.candidates, &mut seen_keys, res.candidates);
        }
    }

    outcome
}

/// 通过 `music.trackInfo.UniformRuleCtrl.CgiGetTrackInfo` 获取真实 `media_mid`、音质大小、
/// 高潮起始点（`file.b_30s` / `file.try_begin`）与官方全曲响度（`volume.gain` / `peak` / `lra`）
pub async fn fetch_track_enrichment_info(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    song_mid: &str,
) -> Option<TrackEnrichmentInfo> {
    let trimmed = song_mid.trim();
    if trimmed.is_empty() {
        return None;
    }
    let payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "req_0": {
            "module": "music.trackInfo.UniformRuleCtrl",
            "method": "CgiGetTrackInfo",
            "param": {
                "mids": [trimmed],
                "types": [0],
            }
        }
    });

    let raw = api_client.post_musicu_u6(&payload, credential).await.ok()?;
    let parsed = parse_track_enrichment_info(&raw.json);
    if let Some(ref info) = parsed {
        eprintln!(
            "[api/media] CgiGetTrackInfo media_mid_changed={} chorus_ms={:?} vol_gain={:?} vol_peak={:?}",
            !info.media_mid.is_empty() && info.media_mid != trimmed,
            info.chorus_start_ms,
            info.volume_gain,
            info.volume_peak
        );
    }
    parsed
}

fn parse_track_enrichment_info(root: &Value) -> Option<TrackEnrichmentInfo> {
    let track = root
        .pointer("/req_0/data/tracks/0")
        .or_else(|| root.pointer("/req_0/data/track_info"))?;
    let file = track.get("file");
    let media_mid = first_str(&[
        file.and_then(|f| f.get("media_mid")),
        track.get("strMediaMid"),
    ])
    .unwrap_or_default();
    let hints = TrackQualityHints {
        size_hires: file.and_then(|f| f.get("size_hires")).and_then(Value::as_u64),
        size_flac: file.and_then(|f| f.get("size_flac")).and_then(Value::as_u64),
        size_320: file.and_then(|f| f.get("size_320mp3")).and_then(Value::as_u64),
        size_128: file.and_then(|f| f.get("size_128mp3")).and_then(Value::as_u64),
    };
    let duration_ms = track
        .get("interval")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(0)
        .saturating_mul(1_000);
    let chorus_start_ms = parse_chorus_start_ms(track, duration_ms);
    let (volume_gain, volume_peak, volume_lra) = parse_volume_meta(track);
    Some(TrackEnrichmentInfo {
        media_mid,
        hints,
        chorus_start_ms,
        volume_gain,
        volume_peak,
        volume_lra,
    })
}

/// 逐档尝试候选 URL（含主/备 HTTPS CDN），跳过任何 404 / 403 / 空流，返回首个真正 HTTP 200 可播放的音频流
pub async fn open_first_playable_candidate(
    api_client: &QqMusicClient,
    candidates: &[ResolvedMediaCandidate],
) -> Result<(ResolvedMediaCandidate, reqwest::Response), String> {
    if candidates.is_empty() {
        return Err("该曲目受限于版权或账号权益暂无法播放".to_string());
    }

    let mut last_err = String::new();
    for cand in candidates {
        for (url_idx, url) in cand.urls.iter().enumerate() {
            match api_client.open_media_stream(url).await {
                Ok(resp) => {
                    if resp.content_length() == Some(0) {
                        eprintln!(
                            "[api/stream] candidate {:?} ({}) cdn#{} returned 0 bytes, trying next",
                            cand.actual_quality, cand.extension, url_idx
                        );
                        last_err = "音频流返回空内容".to_string();
                        continue;
                    }
                    eprintln!(
                        "[api/stream] opened candidate {:?} ({}) cdn#{} bytes={:?}",
                        cand.actual_quality,
                        cand.extension,
                        url_idx,
                        resp.content_length()
                    );
                    return Ok((cand.clone(), resp));
                }
                Err(err) => {
                    eprintln!(
                        "[api/stream] candidate {:?} ({}) cdn#{} unavailable ({err}), trying next fallback",
                        cand.actual_quality, cand.extension, url_idx
                    );
                    last_err = err;
                }
            }
        }
    }

    Err(if last_err.contains("404") || last_err.contains("403") {
        STANDARD_STREAM_UNAVAILABLE_MSG.to_string()
    } else if !last_err.is_empty() {
        format!("音频流暂不可用（{last_err}）")
    } else {
        STANDARD_STREAM_UNAVAILABLE_MSG.to_string()
    })
}

fn merge_candidates(
    target: &mut Vec<ResolvedMediaCandidate>,
    seen: &mut HashSet<(QualityLevel, String)>,
    incoming: Vec<ResolvedMediaCandidate>,
) {
    for cand in incoming {
        if seen.insert((cand.actual_quality, cand.extension.clone())) {
            target.push(cand);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn request_vkey_once(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    module: &str,
    method: &str,
    song_mid: &str,
    filenames: Option<&[String]>,
    specs: &[QualitySpec],
    requested: QualityLevel,
    include_ctx: bool,
) -> Result<SingleVkeyOutcome, MediaResolveError> {
    let uin_str = credential
        .map(Credential::effective_uin_string)
        .unwrap_or_else(|| "0".to_string());

    let mut param = if let Some(names) = filenames {
        let count = names.len();
        json!({
            "filename": names,
            "guid": api_client.guid(),
            "songmid": vec![song_mid; count],
            "songtype": vec![0u8; count],
            "uin": uin_str,
            "loginflag": if credential.is_some() { 1 } else { 0 },
            "platform": "20",
        })
    } else {
        json!({
            "guid": api_client.guid(),
            "songmid": [song_mid],
            "songtype": [0u8],
            "uin": uin_str,
            "loginflag": if credential.is_some() { 1 } else { 0 },
            "platform": "20",
        })
    };

    if include_ctx {
        if let Some(obj) = param.as_object_mut() {
            obj.insert("ctx".to_string(), json!(0));
        }
    }

    let payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "req_0": {
            "module": module,
            "method": method,
            "param": param,
        }
    });

    execute_and_parse_vkey_request(
        api_client,
        credential,
        module,
        method,
        if filenames.is_some() { "explicit" } else { "default" },
        &payload,
        if filenames.is_some() { Some(specs) } else { None },
        requested,
    )
    .await
}

/// 标准未加密回退通道：`music.vkey.GetEVkey.CgiGetEVkey`
/// 仅请求 `songtype: [0]` 并严格过滤非空 `ekey` / 加密扩展名，保留响应中的多 `sip` 列表。
async fn request_evkey_standard_once(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    song_mid: &str,
    filenames: &[String],
    specs: &[QualitySpec],
    requested: QualityLevel,
) -> Result<SingleVkeyOutcome, MediaResolveError> {
    let uin_str = credential
        .map(Credential::effective_uin_string)
        .unwrap_or_else(|| "0".to_string());
    let authst = credential.map(|c| c.musickey.as_str()).unwrap_or("");
    let login_type_str = credential
        .map(|c| c.login_type.tme_login_type_str())
        .unwrap_or("2");
    let fresh_guid = fresh_decimal_guid();
    let count = filenames.len();

    let mut comm = json!({
        "ct": 24,
        "cv": 0,
        "format": "json",
        "uin": uin_str,
        "authst": authst,
        "tmeLoginType": login_type_str,
        "tmeAppID": "qqmusic",
        "QIMEI36": api_client.qimei(),
    });
    if let Some(cred) = credential {
        if cred.login_type == LoginType::Wechat {
            if let Some(obj) = comm.as_object_mut() {
                obj.insert("wid".to_string(), json!(uin_str));
                if !cred.openid.is_empty() {
                    obj.insert("openid".to_string(), json!(cred.openid));
                }
            }
        }
    }

    let payload = json!({
        "comm": comm,
        "req_0": {
            "module": "music.vkey.GetEVkey",
            "method": "CgiGetEVkey",
            "param": {
                "filename": filenames,
                "guid": fresh_guid,
                "songmid": vec![song_mid; count],
                "songtype": vec![0u8; count],
                "uin": uin_str,
                "loginflag": 1,
                "platform": "20",
                "xcdn": 1,
            }
        }
    });

    execute_and_parse_vkey_request(
        api_client,
        credential,
        "music.vkey.GetEVkey",
        "CgiGetEVkey",
        "standard-unencrypted",
        &payload,
        Some(specs),
        requested,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_and_parse_vkey_request(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    module: &str,
    method: &str,
    mode_label: &str,
    payload: &Value,
    specs: Option<&[QualitySpec]>,
    requested: QualityLevel,
) -> Result<SingleVkeyOutcome, MediaResolveError> {
    let raw = api_client
        .post_musicu_u6(payload, credential)
        .await
        .map_err(|e| MediaResolveError {
            message: e,
            auth_expired: false,
        })?;

    let top_code = raw.json.get("code").and_then(Value::as_i64).unwrap_or(-1);
    let req_code = raw
        .json
        .pointer("/req_0/code")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    let data = raw.json.pointer("/req_0/data");
    let midurlinfo = data
        .and_then(|d| d.get("midurlinfo"))
        .and_then(Value::as_array);
    let info_len = midurlinfo.map(Vec::len).unwrap_or(0);
    let results: Vec<i64> = midurlinfo
        .map(|arr| {
            arr.iter()
                .map(|entry| entry.get("result").and_then(Value::as_i64).unwrap_or(-1))
                .collect()
        })
        .unwrap_or_default();
    let saw_104003 = results.contains(&104003);

    let candidates = if let (Some(d), Some(arr)) = (data, midurlinfo) {
        let sips = collect_https_sips(d);
        collect_unencrypted_candidates(arr, specs, &sips, requested)
    } else {
        Vec::new()
    };

    // 严格脱敏诊断日志：仅输出模块/方法/HTTP/字节数/错误码/result 数组与合规候选数，绝不打印凭据与 URL
    eprintln!(
        "[api/media] vkey {module}.{method} mode={mode_label} http={} bytes={} top_code={top_code} req_code={req_code} midurlinfo_len={info_len} results={results:?} valid_candidates={}",
        raw.http_status,
        raw.body_len,
        candidates.len()
    );

    if is_auth_expired_code(top_code) || is_auth_expired_code(req_code) {
        return Err(MediaResolveError {
            message: format!("登录态校验未通过 (top_code={top_code}, req_code={req_code})"),
            auth_expired: true,
        });
    }

    Ok(SingleVkeyOutcome {
        candidates,
        saw_104003,
    })
}

fn collect_unencrypted_candidates(
    midurlinfo: &[Value],
    specs: Option<&[QualitySpec]>,
    sips: &[String],
    requested: QualityLevel,
) -> Vec<ResolvedMediaCandidate> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for (idx, entry) in midurlinfo.iter().enumerate() {
        // 仅接受官方返回 result == 0（或旧结构未返回 result 字段）的条目
        if let Some(res_code) = entry.get("result").and_then(Value::as_i64) {
            if res_code != 0 {
                continue;
            }
        }

        let purl = entry
            .get("purl")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if purl.is_empty() {
            continue;
        }

        // 合规红线：如官方返回加密流（存在非空 ekey 或专有加密扩展名），直接跳过并继续降级
        let ekey = entry
            .get("ekey")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let filename_hint = entry
            .get("filename")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !ekey.is_empty()
            || is_encrypted_media_hint(purl)
            || is_encrypted_media_hint(filename_hint)
        {
            continue;
        }

        let (actual_quality, extension) = if let Some(spec) = specs.and_then(|arr| arr.get(idx)) {
            (spec.level, spec.ext.to_string())
        } else {
            infer_quality_and_ext(filename_hint, purl)
        };

        if !is_standard_unencrypted_ext(&extension) {
            continue;
        }

        let urls = if purl.starts_with("http://") || purl.starts_with("https://") {
            vec![purl.to_string()]
        } else {
            let trimmed_purl = purl.trim_start_matches('/');
            sips.iter()
                .map(|sip| format!("{sip}{trimmed_purl}"))
                .collect()
        };

        if !urls.is_empty() && seen.insert((actual_quality, extension.clone())) {
            out.push(ResolvedMediaCandidate {
                urls,
                actual_quality,
                extension,
                downgraded: actual_quality != requested,
            });
        }
    }

    out
}

fn is_standard_unencrypted_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "flac" | "mp3" | "m4a" | "ogg"
    )
}

fn is_encrypted_media_hint(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains(".mflac")
        || lower.contains(".mgg")
        || lower.contains(".qmc")
        || lower.contains(".mmp4")
        || lower.contains(".ekey")
}

fn infer_quality_and_ext(filename_hint: &str, purl: &str) -> (QualityLevel, String) {
    let combined = format!("{filename_hint} {purl}").to_ascii_uppercase();
    if combined.contains("RS01") {
        (QualityLevel::HiRes, "flac".to_string())
    } else if combined.contains("F000") || combined.contains(".FLAC") {
        (QualityLevel::Sq, "flac".to_string())
    } else if combined.contains("M800") {
        (QualityLevel::Hq, "mp3".to_string())
    } else if combined.contains("C400") || combined.contains(".M4A") {
        (QualityLevel::Standard, "m4a".to_string())
    } else if combined.contains("O600") || combined.contains("O400") || combined.contains(".OGG") {
        (QualityLevel::Hq, "ogg".to_string())
    } else {
        (QualityLevel::Standard, "mp3".to_string())
    }
}

/// 优先收集响应中的 HTTPS `sip` 列表（最多保留 3 个官方 CDN 节点 + 备用保底节点），避免单一节点 404 导致失败
fn collect_https_sips(data: &Value) -> Vec<String> {
    let mut sips = Vec::new();
    let mut seen = HashSet::new();

    if let Some(arr) = data.get("sip").and_then(Value::as_array) {
        for item in arr {
            if let Some(raw) = item.as_str() {
                let normalized = normalize_sip_https(raw);
                if let Some(url) = normalized {
                    if seen.insert(url.clone()) {
                        sips.push(url);
                    }
                }
            }
            if sips.len() >= 3 {
                break;
            }
        }
    }

    for fallback in FALLBACK_HTTPS_SIPS {
        if sips.len() >= 3 {
            break;
        }
        let s = (*fallback).to_string();
        if seen.insert(s.clone()) {
            sips.push(s);
        }
    }

    sips
}

fn normalize_sip_https(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let https = if trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        let rest = trimmed.strip_prefix("http://")?;
        format!("https://{rest}")
    };
    if https.ends_with('/') {
        Some(https)
    } else {
        Some(format!("{https}/"))
    }
}

/// 统一解析来自推荐、搜索、歌单、专辑、歌手接口的 QQ 音乐歌曲 JSON 对象
pub fn parse_qq_song(raw: &Value, liked_mids: &HashSet<String>) -> Option<TrackSummary> {
    let node = raw
        .get("songInfo")
        .or_else(|| raw.get("song_info"))
        .or_else(|| raw.get("data"))
        .unwrap_or(raw);

    let song_mid = first_str(&[node.get("mid"), node.get("songmid")])?;
    let title = first_str(&[node.get("name"), node.get("title"), node.get("songname")])?;

    let song_id = node
        .get("id")
        .or_else(|| node.get("songid"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        });

    let mut singer_names = Vec::new();
    let mut primary_singer_mid: Option<String> = None;
    if let Some(singers) = node.get("singer").and_then(Value::as_array) {
        for s in singers {
            if let Some(name) = first_str(&[s.get("name"), s.get("title")]) {
                singer_names.push(name);
            }
            if primary_singer_mid.is_none() {
                primary_singer_mid = first_str(&[s.get("mid")]);
            }
        }
    }
    let artist = if singer_names.is_empty() {
        "未知歌手".to_string()
    } else {
        singer_names.join(" / ")
    };

    let album_mid = first_str(&[
        node.pointer("/album/mid"),
        node.get("albummid"),
        node.get("album_mid"),
    ]);
    let album = first_str(&[
        node.pointer("/album/name"),
        node.pointer("/album/title"),
        node.get("albumname"),
    ])
    .unwrap_or_else(|| "单曲".to_string());

    let interval_secs = node
        .get("interval")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(0);

    let media_mid = first_str(&[
        node.pointer("/file/media_mid"),
        node.get("strMediaMid"),
        node.get("media_mid"),
    ])
    .or_else(|| Some(song_mid.clone()));

    let has_file_info = node.get("file").is_some()
        || node.get("sizeflac").is_some()
        || node.get("size320").is_some()
        || node.get("size128").is_some();

    let size_hires_val = read_u64(node, "/file/size_hires");
    let size_flac_val = read_u64(node, "/file/size_flac").max(read_u64(node, "/sizeflac"));
    let size_320_val = read_u64(node, "/file/size_320mp3").max(read_u64(node, "/size320"));
    let size_128_val = read_u64(node, "/file/size_128mp3").max(read_u64(node, "/size128"));

    let quality_tag = if size_hires_val > 0 {
        QualityLevel::HiRes
    } else if size_flac_val > 0 {
        QualityLevel::Sq
    } else if size_320_val > 0 {
        QualityLevel::Hq
    } else {
        QualityLevel::Standard
    };

    let duration_ms = interval_secs * 1_000;
    let chorus_start_ms = parse_chorus_start_ms(node, duration_ms);
    let (volume_gain, volume_peak, volume_lra) = parse_volume_meta(node);

    let cover_url = album_mid.as_deref().and_then(|m| album_cover_url(m, 300));
    let (accent_a, accent_b) =
        ACCENT_PALETTE[(fnv1a_64(song_mid.as_bytes()) as usize) % ACCENT_PALETTE.len()];

    Some(TrackSummary {
        id: format!("qq-{song_mid}"),
        title,
        artist,
        album,
        duration_ms,
        quality_tag,
        cover_accent: accent_a.to_string(),
        cover_accent_secondary: accent_b.to_string(),
        cover_data_url: None,
        cover_url,
        liked: liked_mids.contains(&song_mid),
        is_local: false,
        source_kind: TrackSourceKind::Online,
        song_id,
        song_mid: Some(song_mid),
        media_mid,
        album_mid,
        singer_mid: primary_singer_mid,
        actual_quality: None,
        is_cached: false,
        file_path: None,
        format_spec: None,
        sample_rate: None,
        bit_depth: None,
        size_hires: has_file_info.then_some(size_hires_val),
        size_flac: has_file_info.then_some(size_flac_val),
        size_320: has_file_info.then_some(size_320_val),
        size_128: has_file_info.then_some(size_128_val),
        chorus_start_ms,
        volume_gain,
        volume_peak,
        volume_lra,
    })
}

/// 解析官方副歌/高潮起始时间戳（毫秒）：优先 `file.b_30s`，次选 `file.try_begin`
pub fn parse_chorus_start_ms(node: &Value, duration_ms: u64) -> Option<u64> {
    let b_30s = read_u64(node, "/file/b_30s").max(read_u64(node, "/b_30s"));
    if b_30s > 0 && (duration_ms == 0 || b_30s < duration_ms) {
        return Some(b_30s);
    }
    let try_begin = read_u64(node, "/file/try_begin").max(read_u64(node, "/try_begin"));
    if try_begin > 0 && (duration_ms == 0 || try_begin < duration_ms) {
        return Some(try_begin);
    }
    None
}

/// 解析 QQ 音乐官方全曲响度元数据 `volume: { gain, peak, lra }`（`gain` 参考基准 -18.0 LUFS）
pub fn parse_volume_meta(node: &Value) -> (Option<f32>, Option<f32>, Option<f32>) {
    let Some(vol) = node.get("volume").and_then(Value::as_object) else {
        return (None, None, None);
    };
    let read_f32 = |key: &str| -> Option<f32> {
        vol.get(key).and_then(|v| {
            v.as_f64()
                .map(|f| f as f32)
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f32>().ok()))
        })
    };

    let gain = read_f32("gain").filter(|v| v.is_finite() && (-40.0..=30.0).contains(v));
    let peak = read_f32("peak").filter(|v| v.is_finite() && (0.001..=4.0).contains(v));
    let lra = read_f32("lra").filter(|v| v.is_finite() && (0.0..=60.0).contains(v));
    (gain, peak, lra)
}

fn first_str(candidates: &[Option<&Value>]) -> Option<String> {
    for c in candidates.iter().flatten() {
        if let Some(s) = c.as_str() {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn read_u64(node: &Value, ptr: &str) -> u64 {
    node.pointer(ptr).and_then(Value::as_u64).unwrap_or(0)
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
    fn quality_fallback_chain_is_strictly_descending() {
        assert_eq!(
            quality_fallback_chain(QualityLevel::HiRes),
            vec![
                QualityLevel::HiRes,
                QualityLevel::Sq,
                QualityLevel::Hq,
                QualityLevel::Standard,
            ]
        );
        assert_eq!(
            quality_fallback_chain(QualityLevel::Hq),
            vec![QualityLevel::Hq, QualityLevel::Standard]
        );
        assert_eq!(
            quality_fallback_chain(QualityLevel::Standard),
            vec![QualityLevel::Standard]
        );
    }

    #[test]
    fn skips_zero_size_high_qualities_to_prevent_cdn_404() {
        let hints = TrackQualityHints {
            size_hires: Some(0),
            size_flac: Some(0),
            size_320: Some(9_500_000),
            size_128: Some(3_800_000),
        };
        let specs = quality_specs_for(QualityLevel::HiRes, hints);
        let prefixes: Vec<&str> = specs.iter().map(|s| s.prefix).collect();
        assert_eq!(prefixes, vec!["M800", "M500", "C400"]);
    }

    #[test]
    fn candidate_filename_uses_single_media_mid() {
        assert_eq!(
            build_candidate_filename("RS01", "0039MnYb0qxYhV", "flac"),
            "RS010039MnYb0qxYhV.flac"
        );
        assert_eq!(
            build_candidate_filename("F000", "0039MnYb0qxYhV", "flac"),
            "F0000039MnYb0qxYhV.flac"
        );
        assert_eq!(
            build_candidate_filename("M800", "0039MnYb0qxYhV", "mp3"),
            "M8000039MnYb0qxYhV.mp3"
        );
        assert_eq!(
            build_candidate_filename("M500", "0039MnYb0qxYhV", "mp3"),
            "M5000039MnYb0qxYhV.mp3"
        );
    }

    #[test]
    fn collects_all_unencrypted_candidates_and_skips_encrypted_ekey() {
        let specs = quality_specs_for(QualityLevel::HiRes, TrackQualityHints::default());
        let midurlinfo = vec![
            json!({
                "filename": "RS010039MnYb0qxYhV.mflac",
                "purl": "RS010039MnYb0qxYhV.mflac?vkey=abc",
                "ekey": "SOME_DRM_KEY"
            }),
            json!({
                "filename": "F0000039MnYb0qxYhV.flac",
                "purl": "F0000039MnYb0qxYhV.flac?vkey=clean_flac",
                "ekey": ""
            }),
            json!({
                "filename": "M8000039MnYb0qxYhV.mp3",
                "purl": "M8000039MnYb0qxYhV.mp3?vkey=clean_320",
                "ekey": ""
            }),
        ];

        let sips = vec![
            "https://ws.stream.qqmusic.qq.com/".to_string(),
            "https://isure.stream.qqmusic.qq.com/".to_string(),
        ];

        let list = collect_unencrypted_candidates(
            &midurlinfo,
            Some(&specs),
            &sips,
            QualityLevel::HiRes,
        );
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].actual_quality, QualityLevel::Sq);
        assert_eq!(list[0].urls.len(), 2);
        assert_eq!(
            list[0].urls[0],
            "https://ws.stream.qqmusic.qq.com/F0000039MnYb0qxYhV.flac?vkey=clean_flac"
        );
        assert_eq!(list[1].actual_quality, QualityLevel::Hq);
        assert_eq!(list[1].extension, "mp3");
    }

    #[test]
    fn parses_qq_song_json_accurately() {
        let sample = json!({
            "id": 97773,
            "mid": "0039MnYb0qxYhV",
            "name": "晴天",
            "interval": 269,
            "singer": [{ "mid": "0025NhlN2yWrP4", "name": "周杰伦" }],
            "album": { "mid": "000MkMni19ClKG", "name": "叶惠美" },
            "file": {
                "media_mid": "0039MnYb0qxYhV",
                "size_hires": 0,
                "size_flac": 28450000,
                "size_320mp3": 10760000,
                "size_128mp3": 4300000
            }
        });
        let mut liked = HashSet::new();
        liked.insert("0039MnYb0qxYhV".to_string());

        let track = parse_qq_song(&sample, &liked).expect("parsed song");
        assert_eq!(track.id, "qq-0039MnYb0qxYhV");
        assert_eq!(track.title, "晴天");
        assert_eq!(track.artist, "周杰伦");
        assert_eq!(track.album, "叶惠美");
        assert_eq!(track.duration_ms, 269_000);
        assert_eq!(track.quality_tag, QualityLevel::Sq);
        assert_eq!(track.size_hires, Some(0));
        assert_eq!(track.size_flac, Some(28450000));
        assert_eq!(track.media_mid.as_deref(), Some("0039MnYb0qxYhV"));
        assert!(track.liked);
        assert!(track.cover_url.is_some());
    }

    #[test]
    fn evkey_filters_nonzero_result_and_encrypted_ekey_while_preserving_sips() {
        let specs = evkey_standard_specs_for(QualityLevel::HiRes, TrackQualityHints::default());
        let prefixes: Vec<&str> = specs.iter().map(|s| s.prefix).collect();
        assert_eq!(prefixes, vec!["F000", "M800", "M500", "C400"]);

        let midurlinfo = vec![
            json!({
                "result": 104003,
                "filename": "F000002DQgKE280pZ0.flac",
                "purl": "F000002DQgKE280pZ0.flac?vkey=should_skip",
                "ekey": ""
            }),
            json!({
                "result": 0,
                "filename": "M800002DQgKE280pZ0.mp3",
                "purl": "M800002DQgKE280pZ0.mp3?vkey=enc_skip",
                "ekey": "ENCRYPTED_KEY"
            }),
            json!({
                "result": 0,
                "filename": "M500002DQgKE280pZ0.mp3",
                "purl": "M500002DQgKE280pZ0.mp3?vkey=clean_ok",
                "ekey": ""
            }),
        ];

        let data = json!({
            "sip": [
                "http://aqqmusic.tc.qq.com/",
                "https://ws.stream.qqmusic.qq.com/"
            ]
        });
        let sips = collect_https_sips(&data);
        assert_eq!(sips[0], "https://aqqmusic.tc.qq.com/");
        assert_eq!(sips[1], "https://ws.stream.qqmusic.qq.com/");

        let list = collect_unencrypted_candidates(&midurlinfo, Some(&specs), &sips, QualityLevel::Sq);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].actual_quality, QualityLevel::Standard);
        assert_eq!(list[0].extension, "mp3");
        assert!(list[0].urls[0].starts_with("https://aqqmusic.tc.qq.com/M500002DQgKE280pZ0.mp3"));
        assert!(list[0].urls.len() >= 2);
    }

    #[test]
    fn parses_track_info_real_media_mid_and_hints() {
        let sample = json!({
            "req_0": {
                "code": 0,
                "data": {
                    "tracks": [{
                        "mid": "002DQgKE280pZ0",
                        "interval": 240,
                        "file": {
                            "media_mid": "001REALMEDIAMID",
                            "size_hires": 0,
                            "size_flac": 31000000,
                            "size_320mp3": 10200000,
                            "size_128mp3": 4100000,
                            "b_30s": 76000,
                            "try_begin": 62000
                        },
                        "volume": {
                            "gain": -6.2,
                            "peak": 0.98,
                            "lra": 7.5
                        }
                    }]
                }
            }
        });
        let info = parse_track_enrichment_info(&sample).expect("track info");
        assert_eq!(info.media_mid, "001REALMEDIAMID");
        assert_eq!(info.hints.size_hires, Some(0));
        assert_eq!(info.hints.size_flac, Some(31000000));
        assert_eq!(info.hints.size_320, Some(10200000));
        assert_eq!(info.hints.size_128, Some(4100000));
        assert_eq!(info.chorus_start_ms, Some(76_000));
        assert!((info.volume_gain.unwrap() - (-6.2)).abs() < 0.001);
        assert!((info.volume_peak.unwrap() - 0.98).abs() < 0.001);
        assert!((info.volume_lra.unwrap() - 7.5).abs() < 0.001);

        let guid = fresh_decimal_guid();
        assert_eq!(guid.len(), 10);
        assert!(guid.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn chorus_start_ms_respects_b30s_priority_try_begin_fallback_and_bounds() {
        let with_both = json!({
            "file": { "b_30s": 76000, "try_begin": 51000 }
        });
        assert_eq!(parse_chorus_start_ms(&with_both, 240_000), Some(76_000));

        let fallback_try = json!({
            "file": { "b_30s": 0, "try_begin": 51000 }
        });
        assert_eq!(parse_chorus_start_ms(&fallback_try, 240_000), Some(51_000));

        // 超过歌曲总时长时应视为无效并回退
        let out_of_range = json!({
            "file": { "b_30s": 300_000, "try_begin": 48_000 }
        });
        assert_eq!(parse_chorus_start_ms(&out_of_range, 240_000), Some(48_000));

        let none_valid = json!({
            "file": { "b_30s": 0, "try_begin": 0 }
        });
        assert_eq!(parse_chorus_start_ms(&none_valid, 240_000), None);
    }
}
