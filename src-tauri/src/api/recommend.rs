//! 首页个性化推荐模块：真实个人“每日 30 首”、私人漫游（`radio_id = 99`）、精选推荐歌单与新歌首发。
//!
//! 优先级与真实性保障：
//! - 登录态下优先调用 `music.recommend.RecommendFeed.get_recommend_feed` 解析当前账号当日动态每日推荐卡片
//!   （`subtype == 510` 或标题匹配“每日30首/每日推荐”），并拉取其真实个人每日歌单；
//! - 若推荐流结构波动但已登录，回退至当前账号的个性化电台（`radio_id = 99`）获取 30 首口味推荐，绝不静默复用静态榜；
//! - 仅在未登录或所有个性化接口不可用时优雅降级到飙升榜，并始终输出清晰诊断日志 `[api/recommend] daily30 source=... count=...`。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api::client::QqMusicClient;
use crate::api::cover::proxied_cover_url;
use crate::api::credential::Credential;
use crate::api::library::fetch_playlist_detail;
use crate::api::media::parse_qq_song;
use crate::api::radio::{fetch_personal_roam_tracks, RoamFetchContext};
use crate::core::state::TrackSummary;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlinePlaylistCard {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub cover_url: Option<String>,
    pub listen_num: u64,
    pub song_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeRecommendData {
    pub daily_tracks: Vec<TrackSummary>,
    pub daily_source: String,
    pub daily_cover_url: Option<String>,
    pub roam_tracks: Vec<TrackSummary>,
    pub playlists: Vec<OnlinePlaylistCard>,
    pub new_songs: Vec<TrackSummary>,
    pub partial_notice: Option<String>,
}

/// 聚合拉取首页 4 个纯净模块：真实每日 30 首、私人漫游（`GetRadarSong` + 实时反馈过滤重排）、推荐歌单与新歌首发
pub async fn fetch_home_recommendations(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    roam_ctx: &RoamFetchContext<'_>,
) -> HomeRecommendData {
    let is_logged_in = credential.is_some_and(Credential::has_key);

    // 1. 并行请求个性化推荐流（每日30首 + 推荐歌单）、热门歌单、新歌首发，以及真实的私人漫游雷达
    let main_payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "feed": {
            "module": "music.recommend.RecommendFeed",
            "method": "get_recommend_feed",
            "param": {
                "direction": 0,
                "page": 1,
                "v_cache": [],
                "v_uniq": [],
                "s_num": 0
            }
        },
        "hotPlaylists": {
            "module": "playlist.HotRecommendServer",
            "method": "get_new_hot_recommend",
            "param": {
                "cmd": 0,
                "page": 0,
                "daily_page": 0,
                "size": 12
            }
        },
        "newSongs": {
            "module": "newsong.NewSongServer",
            "method": "get_new_song_info",
            "param": {
                "type": 5
            }
        }
    });

    let (main_res, roam_res) = tokio::join!(
        api_client.post_musicu(&main_payload, credential),
        fetch_personal_roam_tracks(api_client, credential, roam_ctx, false, 16)
    );

    let mut partial_notices: Vec<String> = Vec::new();
    let mut feed_cards: Vec<&Value> = Vec::new();
    let mut playlists: Vec<OnlinePlaylistCard> = Vec::new();
    let mut new_songs: Vec<TrackSummary> = Vec::new();

    match &main_res {
        Ok(resp) => {
            if let Some(feed_data) = resp.pointer("/feed/data") {
                collect_feed_cards(feed_data, &mut feed_cards);
                // 优先保留推荐流中的个性化歌单卡片（跳过每日 30 首卡片本身）
                playlists.extend(extract_playlists_from_feed(&feed_cards));
            }

            let hot = parse_hot_playlists(resp.pointer("/hotPlaylists/data"));
            for card in hot {
                if !playlists.iter().any(|existing| existing.id == card.id) {
                    playlists.push(card);
                }
            }
            playlists.truncate(12);

            new_songs =
                parse_song_array(resp.pointer("/newSongs/data/songlist"), roam_ctx.liked_mids, 18);
        }
        Err(err) => {
            eprintln!("[api/recommend] home feed request failed: {err}");
            partial_notices.push("部分推荐模块暂未响应，请稍后刷新".to_string());
        }
    }

    // 2. 解析当前账号真实的“每日 30 首”（若卡片本身无独立封面，自动兜底采用首曲真实专辑封面）
    let (daily_tracks, daily_source, daily_cover_url) = resolve_daily_30_tracks(
        api_client,
        credential,
        roam_ctx,
        &feed_cards,
        is_logged_in,
    )
    .await;

    eprintln!(
        "[api/recommend] daily30 source={} count={} has_cover={}",
        daily_source,
        daily_tracks.len(),
        daily_cover_url.is_some()
    );

    // 3. 解析真实的“私人漫游”推荐批次（严格尊重全局 `roam_seen_mids`，绝不丢弃去重池）
    let roam_tracks = match roam_res {
        Ok(res) if !res.tracks.is_empty() => res.tracks,
        _ => Vec::new(),
    };

    HomeRecommendData {
        daily_tracks,
        daily_source,
        daily_cover_url,
        roam_tracks,
        playlists,
        new_songs,
        partial_notice: if partial_notices.is_empty() {
            None
        } else {
            Some(partial_notices.join("；"))
        },
    }
}

/// 拉取全新一批私人漫游推荐曲目（主通道 `GetRadarSong` + 多源未使用种子扩排），供“换一批”与一键开启漫游调用
pub async fn fetch_roam_tracks(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    roam_ctx: &RoamFetchContext<'_>,
    first_play: bool,
) -> Result<(Vec<TrackSummary>, Vec<u64>), String> {
    let res = fetch_personal_roam_tracks(api_client, credential, roam_ctx, first_play, 16).await?;

    if res.tracks.is_empty() {
        return Err("未能获取新的漫游曲目，请稍后重试".to_string());
    }
    Ok((res.tracks, res.consumed_seed_ids))
}

fn resolve_daily_cover(
    explicit_cover: Option<String>,
    tracks: &[TrackSummary],
) -> Option<String> {
    explicit_cover.or_else(|| {
        tracks
            .iter()
            .find_map(|t| t.cover_url.clone().or_else(|| t.cover_data_url.clone()))
    })
}

fn extract_card_cover_url(card: &Value) -> Option<String> {
    card.get("cover")
        .or_else(|| card.get("picurl"))
        .or_else(|| card.get("imgurl"))
        .and_then(Value::as_str)
        .and_then(proxied_cover_url)
}

async fn resolve_daily_30_tracks(
    api_client: &QqMusicClient,
    credential: Option<&Credential>,
    roam_ctx: &RoamFetchContext<'_>,
    feed_cards: &[&Value],
    is_logged_in: bool,
) -> (Vec<TrackSummary>, String, Option<String>) {
    // 通道 1：从官方 `RecommendFeed` 命中当前账号当日真实的每日 30 首卡片（subtype=510 或标题命中）
    if let Some(daily_card) = find_daily_30_card(feed_cards) {
        let card_cover = extract_card_cover_url(daily_card);
        for key in ["v_song", "songlist", "tracks", "song_list"] {
            if let Some(arr) = daily_card.get(key) {
                let parsed = parse_song_array(Some(arr), roam_ctx.liked_mids, 30);
                if !parsed.is_empty() {
                    let cover = resolve_daily_cover(card_cover, &parsed);
                    return (parsed, "recommend_feed_inline".to_string(), cover);
                }
            }
        }

        if let Some(daily_tid) = extract_card_numeric_id(daily_card) {
            if let Ok(detail) =
                fetch_playlist_detail(api_client, credential, daily_tid, roam_ctx.liked_mids).await
            {
                if !detail.tracks.is_empty() {
                    let tracks: Vec<TrackSummary> = detail.tracks.into_iter().take(30).collect();
                    let cover = resolve_daily_cover(detail.cover_url.or(card_cover), &tracks);
                    return (tracks, format!("recommend_feed_daily30(tid={daily_tid})"), cover);
                }
            }
        }
    }

    // 通道 2：已登录但推荐流未返回 subtype=510 卡片时，向官方专属雷达拉取 30 首个人口味推荐
    if is_logged_in {
        let empty_exclude = HashSet::new();
        let daily_ctx = RoamFetchContext {
            exclude_mids: &empty_exclude,
            ..*roam_ctx
        };
        if let Ok(radio_res) =
            fetch_personal_roam_tracks(api_client, credential, &daily_ctx, true, 25).await
        {
            if !radio_res.tracks.is_empty() {
                let tracks: Vec<TrackSummary> = radio_res.tracks.into_iter().take(30).collect();
                let cover = resolve_daily_cover(None, &tracks);
                return (
                    tracks,
                    format!("personalized_radar({})", radio_res.source),
                    cover,
                );
            }
        }
    }

    // 通道 3：仅在未登录或个性化服务全部不可用时，优雅降级到飙升榜
    let fallback_payload = json!({
        "comm": api_client.build_auth_comm(credential),
        "dailyFallback": {
            "module": "musicToplist.ToplistInfoServer",
            "method": "GetDetail",
            "param": {
                "topId": 62,
                "offset": 0,
                "num": 30
            }
        }
    });

    if let Ok(resp) = api_client.post_musicu(&fallback_payload, credential).await {
        let fallback_tracks = parse_song_array(
            resp.pointer("/dailyFallback/data/songInfoList")
                .or_else(|| resp.pointer("/dailyFallback/data/data/song")),
            roam_ctx.liked_mids,
            30,
        );
        if !fallback_tracks.is_empty() {
            let label = if is_logged_in {
                "toplist_62_degraded"
            } else {
                "toplist_62_unauthenticated"
            };
            let cover = resolve_daily_cover(None, &fallback_tracks);
            return (fallback_tracks, label.to_string(), cover);
        }
    }

    (Vec::new(), "empty".to_string(), None)
}

/// 递归收集 `RecommendFeed.get_recommend_feed` 返回的所有卡片节点（兼容 `v_card` 与 `v_shelf -> v_niche -> v_card`）
fn collect_feed_cards<'a>(val: &'a Value, out: &mut Vec<&'a Value>) {
    match val {
        Value::Object(map) => {
            for key in ["v_card", "cards", "card_list"] {
                if let Some(Value::Array(arr)) = map.get(key) {
                    for item in arr {
                        if item.is_object() {
                            out.push(item);
                        }
                    }
                }
            }
            for key in ["v_shelf", "v_niche", "shelfs", "shelves", "data"] {
                if let Some(child) = map.get(key) {
                    collect_feed_cards(child, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_feed_cards(item, out);
            }
        }
        _ => {}
    }
}

fn is_daily_30_card(card: &Value) -> bool {
    let subtype = card
        .get("subtype")
        .or_else(|| card.get("sub_type"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        });
    if subtype == Some(510) {
        return true;
    }

    let title = card
        .get("title")
        .or_else(|| card.get("maintitle"))
        .or_else(|| card.get("card_title"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if title.contains("每日30首") || title.contains("每日 30 首") || title.contains("每日推荐") {
        return true;
    }

    let cfg_id = card
        .pointer("/miscellany/CfgID")
        .or_else(|| card.pointer("/miscellany/cfg_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    cfg_id.contains("daily30") || cfg_id.contains("daily_30")
}

fn find_daily_30_card<'a>(cards: &[&'a Value]) -> Option<&'a Value> {
    // 优先精准命中 subtype == 510，再回退标题/CfgID 匹配
    cards
        .iter()
        .copied()
        .find(|c| {
            c.get("subtype")
                .or_else(|| c.get("sub_type"))
                .and_then(Value::as_i64)
                == Some(510)
        })
        .or_else(|| cards.iter().copied().find(|c| is_daily_30_card(c)))
}

fn extract_card_numeric_id(card: &Value) -> Option<u64> {
    for key in ["id", "content_id", "tid", "dissid", "playlist_id"] {
        if let Some(val) = card.get(key) {
            if let Some(n) = val.as_u64().filter(|&n| n > 10_000) {
                return Some(n);
            }
            if let Some(s) = val.as_str() {
                if let Ok(n) = s.trim().parse::<u64>() {
                    if n > 10_000 {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

fn extract_playlists_from_feed(cards: &[&Value]) -> Vec<OnlinePlaylistCard> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for card in cards {
        if is_daily_30_card(card) {
            continue;
        }
        let Some(id_num) = extract_card_numeric_id(card) else {
            continue;
        };
        let id = id_num.to_string();
        if !seen.insert(id.clone()) {
            continue;
        }

        let title = card
            .get("title")
            .or_else(|| card.get("maintitle"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() || title.contains("私人漫游") || title.contains("猜你喜欢") {
            continue;
        }

        let cover_url = card
            .get("cover")
            .or_else(|| card.get("picurl"))
            .or_else(|| card.get("imgurl"))
            .and_then(Value::as_str)
            .and_then(proxied_cover_url);
        if cover_url.is_none() {
            continue;
        }

        let subtitle = card
            .get("sub_title")
            .or_else(|| card.get("username"))
            .or_else(|| card.get("rcmdcontent"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("为你推荐")
            .to_string();

        let listen_num = card
            .get("cnt")
            .or_else(|| card.get("listen_num"))
            .and_then(Value::as_u64)
            .unwrap_or(0);

        out.push(OnlinePlaylistCard {
            id,
            title,
            subtitle,
            cover_url,
            listen_num,
            song_count: card
                .get("song_count")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
        });

        if out.len() >= 8 {
            break;
        }
    }

    out
}

fn parse_song_array(
    val: Option<&Value>,
    liked_mids: &HashSet<String>,
    limit: usize,
) -> Vec<TrackSummary> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        if out.len() >= limit {
            break;
        }
        if let Some(track) = parse_qq_song(item, liked_mids) {
            if seen.insert(track.id.clone()) {
                out.push(track);
            }
        }
    }
    out
}

fn parse_hot_playlists(data: Option<&Value>) -> Vec<OnlinePlaylistCard> {
    let Some(list) = data
        .and_then(|d| d.get("v_hot").or_else(|| d.get("list")))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut cards = Vec::new();
    for item in list.iter().take(10) {
        let id = item
            .get("content_id")
            .or_else(|| item.get("tid"))
            .or_else(|| item.get("dissid"))
            .and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(ToString::to_string))
            });
        let Some(id) = id.filter(|s| !s.is_empty() && s != "0") else {
            continue;
        };

        let title = item
            .get("title")
            .or_else(|| item.get("dissname"))
            .and_then(Value::as_str)
            .unwrap_or("精选歌单")
            .trim()
            .to_string();

        let creator = item
            .get("username")
            .or_else(|| item.get("rcmdcontent"))
            .and_then(Value::as_str)
            .unwrap_or("官方精选")
            .trim()
            .to_string();

        let cover_url = item
            .get("cover")
            .or_else(|| item.get("imgurl"))
            .and_then(Value::as_str)
            .and_then(proxied_cover_url);

        let listen_num = item
            .get("listen_num")
            .and_then(Value::as_u64)
            .unwrap_or(0);

        cards.push(OnlinePlaylistCard {
            id,
            title,
            subtitle: creator,
            cover_url,
            listen_num,
            song_count: item
                .get("song_count")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
        });
    }

    cards
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_subtype_510_daily_30_card_and_extracts_playlist_tid() {
        let feed = json!({
            "v_shelf": [
                {
                    "v_niche": [
                        {
                            "v_card": [
                                {
                                    "id": "8765432109",
                                    "subtype": 510,
                                    "title": "每日30首",
                                    "cover": "https://y.gtimg.cn/music/photo_new/T002R300x300M000001.jpg"
                                },
                                {
                                    "id": "1234567890",
                                    "subtype": 100,
                                    "title": "夜晚轻电音",
                                    "cover": "https://y.gtimg.cn/music/photo_new/T002R300x300M000002.jpg",
                                    "cnt": 45000
                                }
                            ]
                        }
                    ]
                }
            ]
        });

        let mut cards = Vec::new();
        collect_feed_cards(&feed, &mut cards);
        assert_eq!(cards.len(), 2);

        let daily = find_daily_30_card(&cards).expect("should detect subtype=510 daily30 card");
        assert_eq!(extract_card_numeric_id(daily), Some(8_765_432_109));

        let playlists = extract_playlists_from_feed(&cards);
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].id, "1234567890");
    }

    #[test]
    fn daily_cover_falls_back_to_first_track_album_cover() {
        let liked = HashSet::new();
        let t1 = parse_qq_song(
            &json!({
                "mid": "001NoAlbum",
                "name": "无专辑封面曲目",
                "singer": [{ "name": "歌手A" }],
                "album": { "mid": "", "name": "单曲" }
            }),
            &liked,
        )
        .expect("t1");
        let t2 = parse_qq_song(
            &json!({
                "mid": "002HasAlbum",
                "name": "有专辑封面曲目",
                "singer": [{ "name": "歌手B" }],
                "album": { "mid": "003RealAlbumMid", "name": "专辑B" }
            }),
            &liked,
        )
        .expect("t2");

        let cover = resolve_daily_cover(None, &[t1, t2.clone()]);
        assert_eq!(cover, t2.cover_url);
        assert!(cover.is_some());
    }
}
