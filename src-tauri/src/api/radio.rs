//! QQ 音乐官方私人漫游（`GetRadarSong` / `GetSimilarSongs`）与电台频道（`pf.radiosvr.GetRadiosonglist`）模块。
//!
//! 实测核验的官方接口优先级：
//! 1. **私人漫游 / 专属雷达（`radio_id = 99`）**：
//!    - 主通道：`music.recommend.TrackRelationServer.GetRadarSong`（递增 `Page` + 注入 1~3 首“我喜欢”数字 `song_id` 到 `EntranceSongs`，解析 `data.VecSongs[].Track`）；
//!    - 备选通道：`pf.radiosvr.GetRadiosonglist`（`id = 99`）；
//!    - 兜底通道：`music.recommend.TrackRelationServer.GetSimilarSongs`（`songid`，解析 `data.vecSong[].track`）。
//! 2. **主题/场景电台（`radio_id != 99`）**：
//!    - 主通道：`pf.radiosvr.GetRadiosonglist`（`id = radio_id, firstplay, num = 12`）；
//!    - 兜底通道：按电台名称动态分页检索匹配曲目（`DoSearchForQQMusicDesktop`），保障任意电台稳定开播与无限续拉。

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::client::{is_auth_expired_code, QqMusicClient};
use crate::api::cover::proxied_cover_url;
use crate::api::credential::Credential;
use crate::api::media::parse_qq_song;
use crate::api::search::{search_desktop, SearchKind};
use crate::core::state::TrackSummary;
use crate::storage::repo::{normalize_artist_key, RadioFeedbackProfile, RoamDiscoveryMode};

/// 官方“猜你喜欢 / 私人漫游”个性化电台编号
pub const PERSONAL_ROAM_RADIO_ID: u64 = 99;
pub const PERSONAL_ROAM_RADIO_NAME: &str = "私人漫游 · 猜你喜欢";

/// 严格单调递增页码计数器：永不重置回 1，确保每次漫游翻页、换一批与续拉都持续向后探索
static RADAR_PAGE_COUNTER: AtomicU32 = AtomicU32::new(1);
static FALLBACK_SEARCH_STEP: AtomicU32 = AtomicU32::new(0);

const DISCOVERY_FALLBACK_KEYWORDS: &[&str] = &[
    "新歌推荐",
    "宝藏单曲",
    "独立流行",
    "温柔民谣",
    "城市R&B",
    "深夜情歌",
    "华语金曲",
    "氛围轻音",
    "欧美流行",
    "粤语精选",
];

fn next_radar_page() -> u32 {
    RADAR_PAGE_COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn next_fallback_search_page() -> u32 {
    let raw = FALLBACK_SEARCH_STEP.fetch_add(1, Ordering::Relaxed);
    (raw / DISCOVERY_FALLBACK_KEYWORDS.len() as u32) + 1
}

fn next_discovery_fallback_query() -> (&'static str, u32) {
    let raw = FALLBACK_SEARCH_STEP.fetch_add(1, Ordering::Relaxed) as usize;
    let kw = DISCOVERY_FALLBACK_KEYWORDS[raw % DISCOVERY_FALLBACK_KEYWORDS.len()];
    let page = (raw / DISCOVERY_FALLBACK_KEYWORDS.len()) as u32 + 1;
    (kw, page)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioStationCard {
    pub id: u64,
    pub title: String,
    pub subtitle: String,
    pub cover_url: Option<String>,
    pub listen_num: u64,
    pub category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioCategoryGroup {
    pub id: String,
    pub name: String,
    pub stations: Vec<RadioStationCard>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioDirectoryData {
    pub roam_station: RadioStationCard,
    pub roam_preview: Vec<TrackSummary>,
    pub groups: Vec<RadioCategoryGroup>,
    pub partial_notice: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RadioTrackFetchResult {
    pub tracks: Vec<TrackSummary>,
    pub source: &'static str,
    pub auth_expired: bool,
    /// 本次用于 `GetSimilarSongs` 扩池的种子 `song_id`（交由 `AppState` 记入 `used_seed_ids` 避免反复复用）
    pub consumed_seed_ids: Vec<u64>,
}

/// 私人漫游/电台拉流与实时重排上下文（由 Rust `AppState` 与 SQLite 反馈/已推历史表组装）
pub struct RoamFetchContext<'a> {
    pub liked_mids: &'a HashSet<String>,
    /// 全局已推送/已切过曲目去重集合 `roam_seen_mids`（严禁清空或绕过）
    pub exclude_mids: &'a HashSet<String>,
    pub feedback: &'a RadioFeedbackProfile,
    pub discovery_mode: RoamDiscoveryMode,
    pub avoid_artists: &'a HashSet<String>,
    pub familiar_pool: &'a [TrackSummary],
    pub fallback_seed_ids: &'a [u64],
    /// 来自 SQLite `recent_plays` 的候选种子 `song_id`
    pub recent_play_seed_ids: &'a [u64],
    /// 本次会话已用过的扩散种子 `song_id`，避免重复拿同一首调 `GetSimilarSongs`
    pub used_seed_ids: &'a HashSet<u64>,
}

/// 尽最大努力异步向官方上报负反馈（若服务端无公开接口或返回非 0 则静默忽略，绝不阻塞切歌）
pub async fn report_official_dislike_best_effort(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    song_id: Option<u64>,
    song_mid: &str,
) {
    let Some(cred) = credential.filter(|c| c.has_key()) else {
        return;
    };
    let payload = json!({
        "comm": api_client.build_auth_comm(Some(cred)),
        "feedback": {
            "module": "music.recommend.TrackRelationServer",
            "method": "ReportDislike",
            "param": {
                "songid": song_id.unwrap_or(0),
                "songmid": song_mid,
                "scene": 1
            }
        }
    });
    let _ = api_client.post_musicu(&payload, Some(cred)).await;
}

pub fn default_roam_station() -> RadioStationCard {
    RadioStationCard {
        id: PERSONAL_ROAM_RADIO_ID,
        title: "私人漫游".to_string(),
        subtitle: "猜你喜欢 · 专属雷达无限续播".to_string(),
        cover_url: None,
        listen_num: 0,
        category: "个性推荐".to_string(),
    }
}

/// 真实 QQ 音乐官方场景电台 ID 清单（接口波动时兜底，均兼容 `pf.radiosvr.GetRadiosonglist` 与主题兜底）
fn curated_scene_radio_groups() -> Vec<RadioCategoryGroup> {
    let make = |id: u64, title: &str, subtitle: &str, cat: &str| RadioStationCard {
        id,
        title: title.to_string(),
        subtitle: subtitle.to_string(),
        cover_url: None,
        listen_num: 0,
        category: cat.to_string(),
    };

    vec![
        RadioCategoryGroup {
            id: "scene-mood".to_string(),
            name: "场景与心境".to_string(),
            stations: vec![
                make(199, "随心听", "轻松好听 · 热门精选", "场景与心境"),
                make(101, "轻音乐", "纯粹器乐 · 放空思绪", "场景与心境"),
                make(147, "治愈", "温暖旋律 · 温柔陪伴", "场景与心境"),
                make(126, "深夜", "夜色微醺 · 独处时光", "场景与心境"),
                make(134, "工作学习", "专注律动 · 效率加倍", "场景与心境"),
                make(136, "安静", "低声细语 · 静谧片刻", "场景与心境"),
            ],
        },
        RadioCategoryGroup {
            id: "scene-style".to_string(),
            name: "语种与风格".to_string(),
            stations: vec![
                make(102, "流行", "华语流行 · 品质好歌", "语种与风格"),
                make(125, "粤语", "港乐经典 · 时代回响", "语种与风格"),
                make(128, "欧美", "欧美热单 · 律动先锋", "语种与风格"),
                make(132, "经典", "金色年代 · 经典重温", "语种与风格"),
                make(135, "爵士", "慵懒咖啡馆 · 轻爵士", "语种与风格"),
                make(138, "民谣", "吉他叙事 · 城市民谣", "语种与风格"),
            ],
        },
    ]
}

/// 拉取私人漫游 / 专属雷达新鲜探索曲目（严格全局去重 + 多源未使用种子并发扩池）：
/// - `radar_page` 严格单调递增，永不重置回 1；
/// - 100% 剔除 `roam_seen_mids`（含所有已入队/已切过曲目）、永久屏蔽清单、30 天秒切冷却与种子自身；
/// - 当 `GetRadarSong` 过滤后新增不足（< 8 首或不足目标数）时，自动从“尚未使用过的种子池”抽取 2~3 个不同 `song_id`，
///   并发调用官方 `GetSimilarSongs(songid)` 扩散全新相似风格新歌并按歌手偏好分重排。
pub async fn fetch_personal_roam_tracks(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    ctx: &RoamFetchContext<'_>,
    first_play: bool,
    target_count: usize,
) -> Result<RadioTrackFetchResult, String> {
    let desired = target_count.clamp(15, 25);
    let fresh_target = if ctx.discovery_mode == RoamDiscoveryMode::Balanced {
        ((desired * 4) / 5).max(12)
    } else {
        desired
    };

    let mut saw_auth_expired = false;
    let mut candidates: Vec<(TrackSummary, bool)> = Vec::new();
    let mut selected_keys: HashSet<String> = HashSet::new();
    let mut total_fetched: usize = 0;
    let mut filtered_seen_total: usize = 0;
    let mut filtered_liked_total: usize = 0;
    let mut filtered_blocked_total: usize = 0;
    let mut consumed_seed_ids: Vec<u64> = Vec::new();

    let mut seed_id_set: HashSet<u64> = ctx
        .feedback
        .positive_seed_song_ids
        .iter()
        .copied()
        .chain(ctx.fallback_seed_ids.iter().copied())
        .chain(ctx.recent_play_seed_ids.iter().copied())
        .filter(|&id| id > 0)
        .collect();

    // 通道 1（主通道）：`music.recommend.TrackRelationServer.GetRadarSong`（单调翻页，最多连续 2 页）
    for _ in 0..2 {
        if candidates.len() >= fresh_target + 4 {
            break;
        }
        let page = next_radar_page();
        match call_get_radar_song(api_client, credential, page, ctx.liked_mids).await {
            Ok((raw, auth_exp)) => {
                if auth_exp {
                    saw_auth_expired = true;
                    break;
                }
                if raw.is_empty() {
                    break;
                }
                total_fetched += raw.len();
                let stats =
                    filter_roam_candidates(&raw, ctx, &selected_keys, &seed_id_set, true);
                filtered_seen_total += stats.skipped_seen;
                filtered_liked_total += stats.skipped_liked;
                filtered_blocked_total += stats.skipped_blocked;
                for track in stats.tracks {
                    let key = track_dedup_key(&track);
                    if selected_keys.insert(key) {
                        candidates.push((track, false));
                    }
                }
                // 若首翻页重叠度极高（新增不足 8 首），直接切入多源未使用种子扩池，避免继续在重叠分页空转
                if candidates.len() < 8 {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    // 通道 2（自动多源未使用种子并发扩池）：当雷达新增不足 8 首或低于目标数量时，
    // 从“尚未使用过的种子池”抽取 2~3 个不同 song_id 并发调用 `GetSimilarSongs(songid)`
    if !saw_auth_expired && (candidates.len() < 8 || candidates.len() < fresh_target) {
        let desired_seeds = if candidates.len() < 8 { 3 } else { 2 };
        let unused_seeds = pick_unused_seed_ids(ctx, &candidates, desired_seeds);

        if !unused_seeds.is_empty() {
            for &sid in &unused_seeds {
                seed_id_set.insert(sid);
                consumed_seed_ids.push(sid);
            }

            let sim_results = fetch_similar_songs_concurrent(
                api_client,
                credential,
                &unused_seeds,
                ctx.liked_mids,
            )
            .await;

            for (raw, auth_exp) in sim_results {
                if auth_exp {
                    saw_auth_expired = true;
                    continue;
                }
                total_fetched += raw.len();
                let stats =
                    filter_roam_candidates(&raw, ctx, &selected_keys, &seed_id_set, true);
                filtered_seen_total += stats.skipped_seen;
                filtered_liked_total += stats.skipped_liked;
                filtered_blocked_total += stats.skipped_blocked;
                for track in stats.tracks {
                    let key = track_dedup_key(&track);
                    if selected_keys.insert(key) {
                        candidates.push((track, true));
                    }
                }
            }
        }
    }

    // 通道 3：若仍不足 8 首新面孔，先再补一轮不同未使用种子或 `pf.radiosvr.GetRadiosonglist(99)`（严格保留去重）
    if !saw_auth_expired && candidates.len() < 8 {
        if let Ok((raw, auth_exp)) = call_pf_radio_songlist(
            api_client,
            credential,
            PERSONAL_ROAM_RADIO_ID,
            first_play,
            20,
            ctx.liked_mids,
        )
        .await
        {
            if auth_exp {
                saw_auth_expired = true;
            } else {
                total_fetched += raw.len();
                let stats =
                    filter_roam_candidates(&raw, ctx, &selected_keys, &seed_id_set, true);
                filtered_seen_total += stats.skipped_seen;
                filtered_liked_total += stats.skipped_liked;
                filtered_blocked_total += stats.skipped_blocked;
                for track in stats.tracks {
                    let key = track_dedup_key(&track);
                    if selected_keys.insert(key) {
                        candidates.push((track, false));
                    }
                }
            }
        }
    }

    // 通道 4（深度探索扩池）：多关键词轮换分页探索全新曲目，仍 100% 严格与 `roam_seen_mids` 做差集，绝不放回旧歌
    if !saw_auth_expired && candidates.len() < 8 {
        for _ in 0..2 {
            if candidates.len() >= fresh_target {
                break;
            }
            let (kw, page) = next_discovery_fallback_query();
            if let Ok(res) = search_desktop(
                api_client,
                credential,
                kw,
                SearchKind::Song,
                page,
                24,
                ctx.liked_mids,
            )
            .await
            {
                total_fetched += res.songs.len();
                let stats =
                    filter_roam_candidates(&res.songs, ctx, &selected_keys, &seed_id_set, true);
                filtered_seen_total += stats.skipped_seen;
                filtered_liked_total += stats.skipped_liked;
                filtered_blocked_total += stats.skipped_blocked;
                for track in stats.tracks {
                    let key = track_dedup_key(&track);
                    if selected_keys.insert(key) {
                        candidates.push((track, false));
                    }
                }
            }
        }
    }

    if !candidates.is_empty() {
        let ranked_fresh = rerank_roam_candidates(
            candidates,
            ctx.feedback,
            ctx.avoid_artists,
            fresh_target,
        );
        let final_batch = assemble_discovery_batch(ranked_fresh, ctx, desired);
        let added_new = final_batch.len();
        eprintln!(
            "[radio/dedup] fetched={} filtered_seen={} filtered_liked={} filtered_blocked={} added_new={} total_seen={} seeds_used={}",
            total_fetched,
            filtered_seen_total,
            filtered_liked_total,
            filtered_blocked_total,
            added_new,
            ctx.exclude_mids.len() + added_new,
            consumed_seed_ids.len()
        );
        return Ok(RadioTrackFetchResult {
            tracks: final_batch,
            source: "music.recommend.TrackRelationServer.GetRadarSong",
            auth_expired: false,
            consumed_seed_ids,
        });
    }

    if saw_auth_expired {
        return Ok(RadioTrackFetchResult {
            tracks: Vec::new(),
            source: "auth_expired",
            auth_expired: true,
            consumed_seed_ids,
        });
    }

    Err("网络波动，未能拉取全新的漫游曲目，请稍后重试".to_string())
}

/// 并发调用最多 3 个不同未使用种子的 `GetSimilarSongs` 扩散相似风格曲目池
async fn fetch_similar_songs_concurrent(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    seeds: &[u64],
    liked_mids: &HashSet<String>,
) -> Vec<(Vec<TrackSummary>, bool)> {
    let mut results = Vec::new();
    match seeds {
        [s1] => {
            if let Ok(r1) = call_get_similar_songs(api_client, credential, *s1, liked_mids).await {
                results.push(r1);
            }
        }
        [s1, s2] => {
            let (r1, r2) = tokio::join!(
                call_get_similar_songs(api_client, credential, *s1, liked_mids),
                call_get_similar_songs(api_client, credential, *s2, liked_mids)
            );
            if let Ok(ok) = r1 {
                results.push(ok);
            }
            if let Ok(ok) = r2 {
                results.push(ok);
            }
        }
        [s1, s2, s3, ..] => {
            let (r1, r2, r3) = tokio::join!(
                call_get_similar_songs(api_client, credential, *s1, liked_mids),
                call_get_similar_songs(api_client, credential, *s2, liked_mids),
                call_get_similar_songs(api_client, credential, *s3, liked_mids)
            );
            if let Ok(ok) = r1 {
                results.push(ok);
            }
            if let Ok(ok) = r2 {
                results.push(ok);
            }
            if let Ok(ok) = r3 {
                results.push(ok);
            }
        }
        [] => {}
    }
    results
}

/// 从尚未使用过的种子池按优先级抽取 `max_count` 个不同 `song_id`：
/// 近期高分正反馈 > 刚发现的新鲜曲目 > “我喜欢”随机种子 > “最近播放”种子
fn pick_unused_seed_ids(
    ctx: &RoamFetchContext<'_>,
    discovered: &[(TrackSummary, bool)],
    max_count: usize,
) -> Vec<u64> {
    let mut chosen = Vec::with_capacity(max_count);
    let mut try_push = |id: u64| {
        if id > 0
            && !ctx.used_seed_ids.contains(&id)
            && !chosen.contains(&id)
            && chosen.len() < max_count
        {
            chosen.push(id);
        }
    };

    for &sid in &ctx.feedback.positive_seed_song_ids {
        try_push(sid);
    }
    for (t, _) in discovered {
        if let Some(sid) = t.song_id {
            try_push(sid);
        }
    }
    for &sid in ctx.fallback_seed_ids {
        try_push(sid);
    }
    for &sid in ctx.recent_play_seed_ids {
        try_push(sid);
    }
    chosen
}

/// 统一电台取歌入口：`radio_id == 99` 走私人漫游实时反馈链路，其余场景电台走 `pf.radiosvr.GetRadiosonglist` + 屏蔽/重排 + 主题动态兜底
pub async fn fetch_radio_tracks(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    radio_id: u64,
    radio_name: &str,
    ctx: &RoamFetchContext<'_>,
    first_play: bool,
    target_count: usize,
) -> Result<RadioTrackFetchResult, String> {
    if radio_id == PERSONAL_ROAM_RADIO_ID {
        return fetch_personal_roam_tracks(api_client, credential, ctx, first_play, target_count)
            .await;
    }

    let req_num = target_count.clamp(12, 20) as u64;
    let mut saw_auth_expired = false;
    let mut total_fetched = 0usize;
    let mut filtered_seen = 0usize;

    // 主通道：`pf.radiosvr.GetRadiosonglist`（同样严格与 `roam_seen_mids`、永久屏蔽与冷却集做差集）
    if let Ok((raw, auth_exp)) = call_pf_radio_songlist(
        api_client,
        credential,
        radio_id,
        first_play,
        req_num,
        ctx.liked_mids,
    )
    .await
    {
        if auth_exp {
            saw_auth_expired = true;
        }
        if !raw.is_empty() {
            total_fetched += raw.len();
            let first_stats =
                filter_roam_candidates(&raw, ctx, &HashSet::new(), &HashSet::new(), false);
            filtered_seen += first_stats.skipped_seen;
            let mut filtered = first_stats.tracks;

            if filtered.len() < 8 {
                if let Ok((more_raw, _)) = call_pf_radio_songlist(
                    api_client,
                    credential,
                    radio_id,
                    false,
                    req_num,
                    ctx.liked_mids,
                )
                .await
                {
                    total_fetched += more_raw.len();
                    let already: HashSet<String> = filtered.iter().map(track_dedup_key).collect();
                    let extra_stats =
                        filter_roam_candidates(&more_raw, ctx, &already, &HashSet::new(), false);
                    filtered_seen += extra_stats.skipped_seen;
                    filtered.extend(extra_stats.tracks);
                }
            }
            if !filtered.is_empty() {
                let ranked = rerank_roam_candidates(
                    filtered.into_iter().map(|t| (t, false)).collect(),
                    ctx.feedback,
                    ctx.avoid_artists,
                    target_count,
                );
                eprintln!(
                    "[radio/dedup] station={} fetched={} filtered_seen={} added_new={} total_seen={}",
                    radio_id,
                    total_fetched,
                    filtered_seen,
                    ranked.len(),
                    ctx.exclude_mids.len() + ranked.len()
                );
                return Ok(RadioTrackFetchResult {
                    tracks: ranked,
                    source: "pf.radiosvr.GetRadiosonglist",
                    auth_expired: false,
                    consumed_seed_ids: Vec::new(),
                });
            }
        }
    }

    if saw_auth_expired {
        return Ok(RadioTrackFetchResult {
            tracks: Vec::new(),
            source: "auth_expired",
            auth_expired: true,
            consumed_seed_ids: Vec::new(),
        });
    }

    // 主题电台智能兜底：按电台名称动态递增分页抽取真实匹配曲目，严格做差集去重并按偏好重排
    let keyword = theme_keyword_for_radio(radio_id, radio_name);
    let fallback_tracks = fetch_theme_fallback_tracks(
        api_client,
        credential,
        keyword,
        ctx.liked_mids,
        ctx.exclude_mids,
        target_count + 8,
    )
    .await;
    let fb_stats =
        filter_roam_candidates(&fallback_tracks, ctx, &HashSet::new(), &HashSet::new(), false);
    if !fb_stats.tracks.is_empty() {
        let ranked = rerank_roam_candidates(
            fb_stats.tracks.into_iter().map(|t| (t, false)).collect(),
            ctx.feedback,
            ctx.avoid_artists,
            target_count,
        );
        eprintln!(
            "[radio/dedup] theme={} fetched={} filtered_seen={} added_new={} total_seen={}",
            keyword,
            fallback_tracks.len(),
            fb_stats.skipped_seen,
            ranked.len(),
            ctx.exclude_mids.len() + ranked.len()
        );
        return Ok(RadioTrackFetchResult {
            tracks: ranked,
            source: "theme_search_fallback",
            auth_expired: false,
            consumed_seed_ids: Vec::new(),
        });
    }

    fetch_personal_roam_tracks(api_client, credential, ctx, false, target_count).await
}

/// 1. 专属雷达 / 私人漫游主接口：`music.recommend.TrackRelationServer.GetRadarSong`
///
/// 注意：`FavSongs` 与 `EntranceSongs` 固定传空数组，由服务端基于当前登录账号画像推送真正新鲜的探索曲目
async fn call_get_radar_song(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    page: u32,
    liked_mids: &HashSet<String>,
) -> Result<(Vec<TrackSummary>, bool), String> {
    let payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "radar": {
            "module": "music.recommend.TrackRelationServer",
            "method": "GetRadarSong",
            "param": {
                "Page": page,
                "ReqType": 0,
                "FavSongs": [],
                "EntranceSongs": [],
            }
        }
    });

    let resp = api_client.post_musicu(&payload, credential).await?;
    let top_code = resp.get("code").and_then(Value::as_i64).unwrap_or(0);
    let req_code = resp.pointer("/radar/code").and_then(Value::as_i64).unwrap_or(-1);
    let auth_expired = is_auth_expired_code(top_code) || is_auth_expired_code(req_code);

    let tracks = extract_radar_songs_from_response(&resp, liked_mids);
    eprintln!(
        "[api/radio] radar GetRadarSong page={page} code={req_code} count={}",
        tracks.len()
    );

    Ok((tracks, auth_expired))
}

/// 2. 官方电台取歌主接口：`pf.radiosvr.GetRadiosonglist`
async fn call_pf_radio_songlist(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    radio_id: u64,
    first_play: bool,
    num: u64,
    liked_mids: &HashSet<String>,
) -> Result<(Vec<TrackSummary>, bool), String> {
    let payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "radio": {
            "module": "pf.radiosvr",
            "method": "GetRadiosonglist",
            "param": {
                "id": radio_id,
                "firstplay": if first_play { 1 } else { 0 },
                "num": num,
            }
        }
    });

    let resp = api_client.post_musicu(&payload, credential).await?;
    let top_code = resp.get("code").and_then(Value::as_i64).unwrap_or(0);
    let req_code = resp.pointer("/radio/code").and_then(Value::as_i64).unwrap_or(-1);
    let auth_expired = is_auth_expired_code(top_code) || is_auth_expired_code(req_code);

    let tracks = extract_radio_tracks_from_response(&resp, liked_mids);
    eprintln!(
        "[api/radio] pf.radiosvr id={radio_id} code={req_code} count={}",
        tracks.len()
    );

    Ok((tracks, auth_expired))
}

/// 3. 相似歌曲个性化兜底接口：`music.recommend.TrackRelationServer.GetSimilarSongs`
async fn call_get_similar_songs(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    song_id: u64,
    liked_mids: &HashSet<String>,
) -> Result<(Vec<TrackSummary>, bool), String> {
    let payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "similar": {
            "module": "music.recommend.TrackRelationServer",
            "method": "GetSimilarSongs",
            "param": {
                "songid": song_id
            }
        }
    });

    let resp = api_client.post_musicu(&payload, credential).await?;
    let top_code = resp.get("code").and_then(Value::as_i64).unwrap_or(0);
    let req_code = resp.pointer("/similar/code").and_then(Value::as_i64).unwrap_or(-1);
    let auth_expired = is_auth_expired_code(top_code) || is_auth_expired_code(req_code);

    let tracks = extract_similar_songs_from_response(&resp, liked_mids);
    eprintln!(
        "[api/radio] similar GetSimilarSongs songid={song_id} code={req_code} count={}",
        tracks.len()
    );

    Ok((tracks, auth_expired))
}

async fn fetch_theme_fallback_tracks(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    keyword: &str,
    liked_mids: &HashSet<String>,
    exclude_mids: &HashSet<String>,
    target_count: usize,
) -> Vec<TrackSummary> {
    let page = next_fallback_search_page();
    let Ok(res) = search_desktop(
        api_client,
        credential,
        keyword,
        SearchKind::Song,
        page,
        24,
        liked_mids,
    )
    .await
    else {
        return Vec::new();
    };

    if res.songs.is_empty() {
        return Vec::new();
    }
    let fresh = filter_fresh_tracks(&res.songs, exclude_mids, &HashSet::new());
    let chosen = if fresh.is_empty() { res.songs } else { fresh };
    chosen.into_iter().take(target_count).collect()
}

fn theme_keyword_for_radio(radio_id: u64, radio_name: &str) -> &str {
    let trimmed = radio_name.trim();
    if !trimmed.is_empty() && trimmed != "随心听" && trimmed != "电台" {
        return trimmed;
    }
    match radio_id {
        101 => "轻音乐",
        102 => "华语流行",
        125 => "粤语经典",
        128 => "欧美热歌",
        132 => "经典老歌",
        147 => "治愈系",
        199 => "热门好歌",
        _ => "精选热歌",
    }
}

/// 拉取官方电台目录与私人漫游预览曲目（供「电台与漫游」页面渲染）
pub async fn fetch_radio_directory(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    ctx: &RoamFetchContext<'_>,
) -> RadioDirectoryData {
    let (groups_res, roam_res) = tokio::join!(
        fetch_official_radio_groups(api_client, credential),
        fetch_personal_roam_tracks(api_client, credential, ctx, false, 16)
    );

    let (mut roam_station, groups, list_source) = match groups_res {
        Ok((roam_opt, parsed_groups, src)) if !parsed_groups.is_empty() => {
            (roam_opt.unwrap_or_else(default_roam_station), parsed_groups, src)
        }
        _ => (
            default_roam_station(),
            curated_scene_radio_groups(),
            "curated_fallback",
        ),
    };

    let (roam_preview, partial_notice) = match roam_res {
        Ok(res) if !res.tracks.is_empty() => (res.tracks, None),
        Ok(res) if res.auth_expired => (
            Vec::new(),
            Some("账号登录态可能已过期，刷新登录态后可获取更精准的私人漫游".to_string()),
        ),
        _ => (Vec::new(), None),
    };

    if roam_station.cover_url.is_none() {
        roam_station.cover_url = roam_preview.first().and_then(|t| t.cover_url.clone());
    }

    let station_count: usize = groups.iter().map(|g| g.stations.len()).sum();
    eprintln!(
        "[api/radio] directory source={list_source} groups={} stations={} roam_preview={}",
        groups.len(),
        station_count,
        roam_preview.len()
    );

    RadioDirectoryData {
        roam_station,
        roam_preview,
        groups,
        partial_notice,
    }
}

async fn fetch_official_radio_groups(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
) -> Result<(Option<RadioStationCard>, Vec<RadioCategoryGroup>, &'static str), String> {
    // 通道 1：官方经典电台分类目录接口 `fcg_v8_radiolist.fcg`（实测最稳定）
    let legacy_url =
        "https://c.y.qq.com/v8/fcg-bin/fcg_v8_radiolist.fcg?channel=radio&format=json&page=index&tpl=wk&new=1";
    if let Ok(resp) = api_client.get_json_with_cred(legacy_url, credential).await {
        if let Some(data) = resp.pointer("/data/data").or_else(|| resp.get("data")) {
            let (roam_opt, groups) = parse_radio_groups_value(data);
            if !groups.is_empty() {
                return Ok((roam_opt, groups, "fcg_v8_radiolist"));
            }
        }
    }

    // 通道 2：`musicu.fcg` 电台目录接口备选
    let payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "pfList": {
            "module": "pf.radiosvr",
            "method": "GetRadioList",
            "param": {}
        },
        "musicList": {
            "module": "music.radiosvr",
            "method": "GetRadioList",
            "param": {}
        }
    });

    if let Ok(resp) = api_client.post_musicu(&payload, credential).await {
        for (ptr, label) in [
            ("/pfList/data", "pf.radiosvr.GetRadioList"),
            ("/musicList/data", "music.radiosvr.GetRadioList"),
        ] {
            if let Some(data) = resp.pointer(ptr) {
                let (roam_opt, groups) = parse_radio_groups_value(data);
                if !groups.is_empty() {
                    return Ok((roam_opt, groups, label));
                }
            }
        }
    }

    Err("官方电台目录暂不可用".to_string())
}

/// 精确解析 `GetRadarSong` 响应：`data.VecSongs[].Track`（兼容 `vecSongs` / `track` 小写兜底）
pub fn extract_radar_songs_from_response(
    resp: &Value,
    liked_mids: &HashSet<String>,
) -> Vec<TrackSummary> {
    let candidate_paths = [
        "/radar/data/VecSongs",
        "/radar/data/vecSongs",
        "/radar/data/vecSong",
        "/radar/data/tracks",
        "/data/VecSongs",
        "/data/vecSongs",
    ];

    for ptr in candidate_paths {
        if let Some(arr) = resp.pointer(ptr).and_then(Value::as_array) {
            let parsed = parse_radio_song_items(arr, liked_mids);
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    Vec::new()
}

/// 精确解析 `GetSimilarSongs` 响应：`data.vecSong[].track`（兼容 `VecSong` / `Track`）
pub fn extract_similar_songs_from_response(
    resp: &Value,
    liked_mids: &HashSet<String>,
) -> Vec<TrackSummary> {
    let candidate_paths = [
        "/similar/data/vecSong",
        "/similar/data/VecSong",
        "/similar/data/vecSongs",
        "/similar/data/VecSongs",
        "/data/vecSong",
        "/data/VecSong",
    ];

    for ptr in candidate_paths {
        if let Some(arr) = resp.pointer(ptr).and_then(Value::as_array) {
            let parsed = parse_radio_song_items(arr, liked_mids);
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    Vec::new()
}

/// 兼容解析 `pf.radiosvr.GetRadiosonglist` 返回路径（`tracks` / `track_list` / `songlist` / `list`）
pub fn extract_radio_tracks_from_response(
    resp: &Value,
    liked_mids: &HashSet<String>,
) -> Vec<TrackSummary> {
    let candidate_paths = [
        "/radio/data/tracks",
        "/radio/data/track_list",
        "/radio/data/songlist",
        "/radio/data/list",
        "/radio/data/data/tracks",
        "/radio/data/data/track_list",
        "/radio/data/data/songlist",
        "/data/tracks",
        "/data/track_list",
        "/data/songlist",
    ];

    for ptr in candidate_paths {
        if let Some(arr) = resp.pointer(ptr).and_then(Value::as_array) {
            let parsed = parse_radio_song_items(arr, liked_mids);
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }

    Vec::new()
}

fn parse_radio_song_items(items: &[Value], liked_mids: &HashSet<String>) -> Vec<TrackSummary> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for item in items {
        let parsed = item
            .get("Track")
            .and_then(|v| parse_qq_song(v, liked_mids))
            .or_else(|| item.get("track").and_then(|v| parse_qq_song(v, liked_mids)))
            .or_else(|| {
                item.get("songInfo")
                    .and_then(|v| parse_qq_song(v, liked_mids))
            })
            .or_else(|| {
                item.get("song_info")
                    .and_then(|v| parse_qq_song(v, liked_mids))
            })
            .or_else(|| parse_qq_song(item, liked_mids));

        if let Some(track) = parsed {
            let dedup_key = track
                .song_mid
                .clone()
                .unwrap_or_else(|| track.id.clone());
            if seen.insert(dedup_key) {
                out.push(track);
            }
        }
    }

    out
}

fn track_dedup_key(track: &TrackSummary) -> String {
    track
        .song_mid
        .clone()
        .unwrap_or_else(|| track.id.clone())
}

struct FilteredRoamResult {
    tracks: Vec<TrackSummary>,
    skipped_seen: usize,
    skipped_liked: usize,
    skipped_blocked: usize,
}

fn track_artist_keys(track: &TrackSummary) -> (Option<String>, Option<String>) {
    let mid_key = track
        .singer_mid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("mid:{s}"));
    let norm = normalize_artist_key(&track.artist);
    let name_key = (!norm.is_empty()).then(|| format!("name:{norm}"));
    (mid_key, name_key)
}

fn artist_preference_score(track: &TrackSummary, feedback: &RadioFeedbackProfile) -> f64 {
    let (mid_key, name_key) = track_artist_keys(track);
    if let Some(ref mk) = mid_key {
        if let Some(&score) = feedback.artist_scores.get(mk) {
            return score;
        }
    }
    if let Some(ref nk) = name_key {
        if let Some(&score) = feedback.artist_scores.get(nk) {
            return score;
        }
    }
    0.0
}

fn is_artist_avoided(track: &TrackSummary, avoid_artists: &HashSet<String>) -> bool {
    if avoid_artists.is_empty() {
        return false;
    }
    let (mid_key, name_key) = track_artist_keys(track);
    mid_key.as_ref().is_some_and(|k| avoid_artists.contains(k))
        || name_key.as_ref().is_some_and(|k| avoid_artists.contains(k))
}

/// 实时硬过滤：100% 剔除永久屏蔽清单、近 30 天 `quick_skip` 冷却曲目、已播曲目与种子自身，按需剔除红心曲目
fn filter_roam_candidates(
    raw: &[TrackSummary],
    ctx: &RoamFetchContext<'_>,
    extra_seen: &HashSet<String>,
    exclude_song_ids: &HashSet<u64>,
    exclude_liked: bool,
) -> FilteredRoamResult {
    let mut tracks = Vec::new();
    let mut seen_local = HashSet::new();
    let mut skipped_seen = 0usize;
    let mut skipped_liked = 0usize;
    let mut skipped_blocked = 0usize;

    for track in raw {
        let key = track_dedup_key(track);
        let mid_ref = track.song_mid.as_deref();

        if mid_ref.is_some_and(|m| {
            ctx.feedback.disliked_mids.contains(m)
                || ctx.feedback.quick_skip_cooldown_mids.contains(m)
        }) {
            skipped_blocked += 1;
            continue;
        }

        if exclude_liked {
            let is_liked = track.liked || mid_ref.is_some_and(|m| ctx.liked_mids.contains(m));
            if is_liked {
                skipped_liked += 1;
                continue;
            }
        }

        if let Some(sid) = track.song_id {
            if exclude_song_ids.contains(&sid) {
                skipped_seen += 1;
                continue;
            }
        }

        if ctx.exclude_mids.contains(&key) || extra_seen.contains(&key) {
            skipped_seen += 1;
            continue;
        }

        if seen_local.insert(key) {
            tracks.push(track.clone());
        }
    }

    FilteredRoamResult {
        tracks,
        skipped_seen,
        skipped_liked,
        skipped_blocked,
    }
}

/// 按歌手实时偏好分与连跳避让集重排候选池，同时做轻量同歌手错峰打散（避免连续两首同一歌手）
fn rerank_roam_candidates(
    candidates: Vec<(TrackSummary, bool)>,
    feedback: &RadioFeedbackProfile,
    avoid_artists: &HashSet<String>,
    limit: usize,
) -> Vec<TrackSummary> {
    let mut scored: Vec<(usize, f64, TrackSummary)> = candidates
        .into_iter()
        .enumerate()
        .map(|(idx, (track, from_positive_seed))| {
            let mut score = if from_positive_seed { 1.2 } else { 0.0 };
            let artist_score = artist_preference_score(&track, feedback);
            if artist_score > 0.0 {
                // 温和提升近期正反馈风格簇，避免锁死在单一歌手
                score += artist_score.min(20.0) * 0.35;
            } else if artist_score < 0.0 {
                // 大幅压低高频秒切/不喜欢歌手权重
                score += artist_score * 1.4;
            }
            if is_artist_avoided(&track, avoid_artists) {
                score -= 25.0;
            }
            (idx, score, track)
        })
        .collect();

    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    // 轻量歌手错峰打散：尽量避免相邻两首来自同一歌手
    let mut pool: Vec<TrackSummary> = scored.into_iter().map(|(_, _, t)| t).collect();
    let mut result = Vec::with_capacity(limit.min(pool.len()));
    let mut last_artist: Option<String> = None;

    while result.len() < limit && !pool.is_empty() {
        let pick_idx = if let Some(ref prev_art) = last_artist {
            pool.iter()
                .position(|t| normalize_artist_key(&t.artist) != *prev_art)
                .unwrap_or(0)
        } else {
            0
        };
        let picked = pool.remove(pick_idx);
        last_artist = Some(normalize_artist_key(&picked.artist));
        result.push(picked);
    }

    result
}

/// 按用户探索模式组装最终漫游队列：`PureDiscovery` 纯挖新歌；`Balanced` 约 80% 新歌 + 20% 未屏蔽红心熟歌柔和穿插
fn assemble_discovery_batch(
    fresh: Vec<TrackSummary>,
    ctx: &RoamFetchContext<'_>,
    desired: usize,
) -> Vec<TrackSummary> {
    if ctx.discovery_mode != RoamDiscoveryMode::Balanced || ctx.familiar_pool.is_empty() {
        return fresh.into_iter().take(desired).collect();
    }

    let familiar_quota = (desired / 5).clamp(2, 4);
    let fresh_keys: HashSet<String> = fresh.iter().map(track_dedup_key).collect();

    let mut familiar_picks: Vec<TrackSummary> = ctx
        .familiar_pool
        .iter()
        .filter(|t| {
            let key = track_dedup_key(t);
            let mid_ref = t.song_mid.as_deref();
            !fresh_keys.contains(&key)
                && !ctx.exclude_mids.contains(&key)
                && !mid_ref.is_some_and(|m| {
                    ctx.feedback.disliked_mids.contains(m)
                        || ctx.feedback.quick_skip_cooldown_mids.contains(m)
                })
                && !is_artist_avoided(t, ctx.avoid_artists)
        })
        .take(familiar_quota)
        .cloned()
        .collect();

    if familiar_picks.is_empty() {
        return fresh.into_iter().take(desired).collect();
    }

    let mut out = Vec::with_capacity(desired);
    let mut fresh_iter = fresh.into_iter();
    let mut fresh_since_familiar = 0usize;

    while out.len() < desired {
        if fresh_since_familiar >= 4 && !familiar_picks.is_empty() {
            out.push(familiar_picks.remove(0));
            fresh_since_familiar = 0;
        } else if let Some(t) = fresh_iter.next() {
            out.push(t);
            fresh_since_familiar += 1;
        } else if !familiar_picks.is_empty() {
            out.push(familiar_picks.remove(0));
        } else {
            break;
        }
    }

    out
}

fn filter_fresh_tracks(
    raw: &[TrackSummary],
    exclude_mids: &HashSet<String>,
    extra_seen: &HashSet<String>,
) -> Vec<TrackSummary> {
    let mut fresh = Vec::new();
    let mut seen_local = HashSet::new();
    for track in raw {
        let key = track_dedup_key(track);
        if exclude_mids.contains(&key) || extra_seen.contains(&key) {
            continue;
        }
        if seen_local.insert(key) {
            fresh.push(track.clone());
        }
    }
    fresh
}

pub fn parse_radio_groups_value(data: &Value) -> (Option<RadioStationCard>, Vec<RadioCategoryGroup>) {
    let raw_groups = data
        .get("groupList")
        .or_else(|| data.get("groups"))
        .or_else(|| data.get("list"))
        .or_else(|| data.pointer("/data/groupList"))
        .and_then(Value::as_array);

    let Some(raw_groups) = raw_groups else {
        return (None, Vec::new());
    };

    let mut roam_station: Option<RadioStationCard> = None;
    let mut groups: Vec<RadioCategoryGroup> = Vec::new();
    let mut seen_ids: HashSet<u64> = HashSet::new();

    for (idx, grp) in raw_groups.iter().enumerate() {
        let group_name = grp
            .get("name")
            .or_else(|| grp.get("typeName"))
            .or_else(|| grp.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("精选电台")
            .trim()
            .to_string();

        let group_id = grp
            .get("type")
            .or_else(|| grp.get("id"))
            .and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(ToString::to_string))
            })
            .unwrap_or_else(|| format!("grp-{idx}"));

        let Some(items) = grp
            .get("radioList")
            .or_else(|| grp.get("list"))
            .or_else(|| grp.get("items"))
            .and_then(Value::as_array)
        else {
            continue;
        };

        let mut stations = Vec::new();
        for item in items {
            let Some(radio_id) = item
                .get("radioId")
                .or_else(|| item.get("id"))
                .or_else(|| item.get("radio_id"))
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
                })
                .filter(|&id| id > 0)
            else {
                continue;
            };

            let title = item
                .get("radioName")
                .or_else(|| item.get("title"))
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("电台")
                .trim()
                .to_string();
            if title.is_empty() {
                continue;
            }

            let subtitle = item
                .get("subTitle")
                .or_else(|| item.get("desc"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| group_name.clone());

            let cover_url = item
                .get("radioImg")
                .or_else(|| item.get("pic_url"))
                .or_else(|| item.get("cover"))
                .or_else(|| item.get("imgurl"))
                .and_then(Value::as_str)
                .and_then(proxied_cover_url);

            let listen_num = item
                .get("listenNum")
                .or_else(|| item.get("listen_num"))
                .and_then(Value::as_u64)
                .unwrap_or(0);

            let card = RadioStationCard {
                id: radio_id,
                title,
                subtitle,
                cover_url,
                listen_num,
                category: group_name.clone(),
            };

            if radio_id == PERSONAL_ROAM_RADIO_ID {
                if roam_station.is_none() {
                    roam_station = Some(RadioStationCard {
                        title: "私人漫游".to_string(),
                        subtitle: "猜你喜欢 · 专属雷达无限续播".to_string(),
                        ..card
                    });
                }
                continue;
            }

            if seen_ids.insert(radio_id) {
                stations.push(card);
            }
        }

        if !stations.is_empty() {
            groups.push(RadioCategoryGroup {
                id: group_id,
                name: group_name,
                stations,
            });
        }
    }

    (roam_station, groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_get_radar_song_vec_songs_and_similar_songs_payloads() {
        let radar_payload = json!({
            "code": 0,
            "radar": {
                "code": 0,
                "data": {
                    "VecSongs": [
                        {
                            "Track": {
                                "id": 2001,
                                "mid": "001RADAR",
                                "name": "稻香",
                                "interval": 223,
                                "singer": [{ "name": "周杰伦", "mid": "s1" }],
                                "album": { "name": "魔杰座", "mid": "a1" },
                                "file": { "media_mid": "001RADAR", "size_flac": 25000000 }
                            }
                        }
                    ]
                }
            }
        });

        let liked = HashSet::new();
        let radar_tracks = extract_radar_songs_from_response(&radar_payload, &liked);
        assert_eq!(radar_tracks.len(), 1);
        assert_eq!(radar_tracks[0].title, "稻香");
        assert_eq!(radar_tracks[0].song_mid.as_deref(), Some("001RADAR"));

        let similar_payload = json!({
            "code": 0,
            "similar": {
                "code": 0,
                "data": {
                    "vecSong": [
                        {
                            "track": {
                                "id": 2002,
                                "mid": "002SIM",
                                "name": "爱爱爱",
                                "interval": 212,
                                "singer": [{ "name": "方大同", "mid": "s2" }],
                                "album": { "name": "爱爱爱", "mid": "a2" },
                                "file": { "media_mid": "002SIM", "size_320mp3": 8600000 }
                            }
                        }
                    ]
                }
            }
        });
        let sim_tracks = extract_similar_songs_from_response(&similar_payload, &liked);
        assert_eq!(sim_tracks.len(), 1);
        assert_eq!(sim_tracks[0].title, "爱爱爱");
    }

    #[test]
    fn parses_multi_variant_radio_track_payload_and_deduplicates() {
        let payload = json!({
            "code": 0,
            "radio": {
                "code": 0,
                "data": {
                    "tracks": [
                        {
                            "id": 1001,
                            "mid": "001AAA",
                            "name": "晴天",
                            "interval": 269,
                            "singer": [{ "name": "周杰伦", "mid": "s1" }],
                            "album": { "name": "叶惠美", "mid": "a1" },
                            "file": { "media_mid": "001AAA", "size_flac": 24000000 }
                        },
                        {
                            "track": {
                                "id": 1002,
                                "mid": "002BBB",
                                "name": "三人游",
                                "interval": 245,
                                "singer": [{ "name": "方大同", "mid": "s2" }],
                                "album": { "name": "橙月", "mid": "a2" },
                                "file": { "media_mid": "002BBB", "size_320mp3": 9800000 }
                            }
                        }
                    ]
                }
            }
        });

        let liked = HashSet::new();
        let parsed = extract_radio_tracks_from_response(&payload, &liked);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].title, "晴天");
        assert_eq!(parsed[1].title, "三人游");

        let mut exclude = HashSet::new();
        exclude.insert("001AAA".to_string());
        let fresh = filter_fresh_tracks(&parsed, &exclude, &HashSet::new());
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].song_mid.as_deref(), Some("002BBB"));

        // 私人漫游严格剔除“我喜欢”红心、永久屏蔽、30 天冷却与种子曲目自身
        let mut liked_set = HashSet::new();
        liked_set.insert("001AAA".to_string());
        let mut feedback = RadioFeedbackProfile::default();
        feedback.disliked_mids.insert("002BBB".to_string());
        let ctx = RoamFetchContext {
            liked_mids: &liked_set,
            exclude_mids: &HashSet::new(),
            feedback: &feedback,
            discovery_mode: RoamDiscoveryMode::PureDiscovery,
            avoid_artists: &HashSet::new(),
            familiar_pool: &[],
            fallback_seed_ids: &[],
            recent_play_seed_ids: &[],
            used_seed_ids: &HashSet::new(),
        };
        let filtered = filter_roam_candidates(&parsed, &ctx, &HashSet::new(), &HashSet::new(), true);
        assert_eq!(filtered.skipped_liked, 1);
        assert_eq!(filtered.skipped_blocked, 1);
        assert!(filtered.tracks.is_empty());

        // 未使用种子池自动跳过已用过的 seed_id
        let mut used_seeds = HashSet::new();
        used_seeds.insert(501u64);
        let fb_seeds = RadioFeedbackProfile {
            positive_seed_song_ids: vec![501, 502],
            ..Default::default()
        };
        let ctx_seeds = RoamFetchContext {
            liked_mids: &HashSet::new(),
            exclude_mids: &HashSet::new(),
            feedback: &fb_seeds,
            discovery_mode: RoamDiscoveryMode::PureDiscovery,
            avoid_artists: &HashSet::new(),
            familiar_pool: &[],
            fallback_seed_ids: &[503, 504],
            recent_play_seed_ids: &[505],
            used_seed_ids: &used_seeds,
        };
        let picked = pick_unused_seed_ids(&ctx_seeds, &[], 3);
        assert_eq!(picked, vec![502, 503, 504]);
    }

    #[test]
    fn reranks_roam_candidates_by_artist_feedback_and_pivot_avoidance() {
        let make_track = |mid: &str, artist: &str, smid: &str| TrackSummary {
            id: format!("qq-{mid}"),
            title: format!("Song-{mid}"),
            artist: artist.into(),
            album: "Album".into(),
            duration_ms: 210_000,
            quality_tag: crate::core::state::QualityLevel::Sq,
            cover_accent: "#28b779".into(),
            cover_accent_secondary: "#0f766e".into(),
            cover_data_url: None,
            cover_url: None,
            liked: false,
            is_local: false,
            source_kind: crate::core::state::TrackSourceKind::Online,
            song_id: None,
            song_mid: Some(mid.into()),
            media_mid: Some(mid.into()),
            album_mid: None,
            singer_mid: Some(smid.into()),
            actual_quality: None,
            is_cached: false,
            file_path: None,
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

        let mut feedback = RadioFeedbackProfile::default();
        feedback.artist_scores.insert("mid:s_bad".into(), -10.0);
        feedback.artist_scores.insert("mid:s_good".into(), 9.0);

        let mut avoid = HashSet::new();
        avoid.insert("mid:s_pivot".into());

        let candidates = vec![
            (make_track("m_bad", "BadArtist", "s_bad"), false),
            (make_track("m_pivot", "PivotArtist", "s_pivot"), false),
            (make_track("m_neutral", "NeutralArtist", "s_neu"), false),
            (make_track("m_good", "GoodArtist", "s_good"), true),
        ];

        let ranked = rerank_roam_candidates(candidates, &feedback, &avoid, 4);
        assert_eq!(ranked[0].song_mid.as_deref(), Some("m_good"));
        assert_eq!(ranked[1].song_mid.as_deref(), Some("m_neutral"));
        assert_eq!(ranked[2].song_mid.as_deref(), Some("m_bad"));
        assert_eq!(ranked[3].song_mid.as_deref(), Some("m_pivot"));
    }

    #[test]
    fn parses_radio_directory_and_separates_personal_roam_99() {
        let data = json!({
            "groupList": [
                {
                    "type": 1,
                    "name": "热门",
                    "radioList": [
                        {
                            "radioId": 99,
                            "radioName": "猜你喜欢",
                            "radioImg": "https://y.gtimg.cn/music/photo/radio/track_radio_99_10_4.jpg",
                            "listenNum": 980000
                        },
                        {
                            "radioId": 199,
                            "radioName": "随心听",
                            "radioImg": "https://y.gtimg.cn/music/photo/radio/track_radio_199_10_4.jpg",
                            "listenNum": 520000
                        }
                    ]
                }
            ]
        });

        let (roam, groups) = parse_radio_groups_value(&data);
        assert!(roam.is_some());
        assert_eq!(roam.unwrap().id, 99);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].stations.len(), 1);
        assert_eq!(groups[0].stations[0].id, 199);
        assert!(groups[0].stations[0]
            .cover_url
            .as_deref()
            .unwrap()
            .contains("qmcover"));
    }
}
